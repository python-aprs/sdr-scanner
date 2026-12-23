//! Several scanners as one.
//!
//! Each scanner, a site, runs by itself. One of them is also the hub: the
//! others connect to it (`serve --hub`, see [`site`] and [`link`]), and
//! whoever is logged in there can use them all. This module is the hub's
//! part.
//!
//! - A copy of each site's index is kept up to date in
//!   `<out>/sites/<name>/` (see [`scanner_store::sync`]), so what was heard
//!   can be searched here at no cost to the site's uplink, also while the
//!   site is away.
//! - Audio is fetched when someone first plays it, and kept.
//! - Anything else (what is on the air, live audio, node commands, stars,
//!   lockouts) is the site's own doing: the request is passed on, with what
//!   the caller may do.
//! - The hub's accounts are the sites' too (see
//!   [`crate::accounts::shared`]).
//!
//! | Route | Needs |
//! |---|---|
//! | `GET /api/v1/sites` | a tab to see: the hub itself (`here`) and its sites |
//! | `GET /api/v1/sites/recordings` | `recordings.view`: every site's together, newest first, with the filters of `GET /api/v1/recordings`; pages back with `until` |
//! | `/api/v1/sites/{site}/...` | what the same address without `sites/{site}` does there, for the routes about a scanner |
//! | `POST /api/v1/admin/sites` | `admin.sites` (+ CSRF): `{"name": .., "label": ..}` adds a site, or gives it a new key; the answer has the key |
//! | `DELETE /api/v1/admin/sites/{site}` | `admin.sites` (+ CSRF): forget it and its copy here |
//! | `GET /api/v1/link` | a site's key: where sites connect |

pub mod link;
pub mod registry;
pub mod site;

use crate::*;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::ws::{WebSocketUpgrade, rejection::WebSocketUpgradeRejection};
use axum::http::Method;
use link::Link;
use registry::SiteRow;
use scanner_store::sync::Changes;
use site::{ACTOR, AccountsHere, AccountsSent, CLIENT, PERMS};
use std::collections::HashMap;
use std::time::Duration;
use tower::ServiceExt;

/// Audio kept per site; past it, the audio fetched longest ago goes.
const KEEP_AUDIO: u64 = 1_000_000_000;
/// How often a site is asked which codes were used there.
const ACCOUNTS_EVERY: Duration = Duration::from_secs(300);
/// How soon a change of the accounts here goes out.
const ACCOUNTS_LOOK: Duration = Duration::from_secs(5);
/// Largest answer taken from a site into memory (a batch of changes, or a
/// recording).
const ANSWER_MAX: usize = 256 * 1024 * 1024;

pub type HubHandle = Arc<Hub>;

/// The sites that have connected since the start, and the rest once asked
/// for.
pub struct Hub {
    dir: PathBuf,
    /// What people call this scanner itself.
    pub label: String,
    sites: Mutex<HashMap<String, Arc<Site>>>,
}

/// One site, as the hub sees it.
struct Site {
    name: String,
    /// Holds the copy of its index and the audio fetched.
    dir: PathBuf,
    link: Mutex<Option<Link>>,
    /// Unix ms: up to when the copy is known to be complete.
    synced: Arc<std::sync::atomic::AtomicI64>,
    /// The routes that only read the index, over the copy.
    copy: Router,
    /// One recording fetched at a time.
    fetching: tokio::sync::Mutex<()>,
}

impl Hub {
    pub fn new(out: &Path, label: String) -> HubHandle {
        Arc::new(Hub {
            dir: out.join("sites"),
            label,
            sites: Default::default(),
        })
    }

    fn sites(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Site>>> {
        self.sites.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The site called `name`, which must be a known one.
    fn site(&self, s: &AppState, name: &str) -> Arc<Site> {
        self.sites()
            .entry(name.to_string())
            .or_insert_with(|| Arc::new(Site::new(s, self.dir.join(name), name)))
            .clone()
    }
}

fn unavailable(m: impl Into<Cow<'static, str>>) -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, m.into())
}

impl Site {
    fn new(s: &AppState, dir: PathBuf, name: &str) -> Site {
        let synced: Arc<std::sync::atomic::AtomicI64> = Default::default();
        // Only the accounts are shared with this scanner's own state. What
        // is sent is counted once, on the way out.
        let state = AppState {
            base: format!("/api/v1/sites/{name}").into(),
            dmr_ids: s.dmr_ids.clone(),
            limiter: s.limiter.clone(),
            time_zone: s.time_zone.clone(),
            synced: Some(synced.clone()),
            ..AppState::new(Default::default(), dir.clone(), s.public, s.auth.clone())
        };
        Site {
            name: name.into(),
            dir,
            link: Mutex::new(None),
            synced,
            copy: router(state),
            fetching: Default::default(),
        }
    }

    fn link(&self) -> Option<Link> {
        let l = self.link.lock().unwrap_or_else(|e| e.into_inner());
        l.clone().filter(Link::up)
    }

    fn set_link(&self, l: Link) {
        *self.link.lock().unwrap_or_else(|e| e.into_inner()) = Some(l);
    }

    fn linked(&self) -> Result<Link, ApiError> {
        self.link()
            .ok_or_else(|| unavailable(format!("{} isn't connected at the moment", self.name)))
    }

    /// Fetch a recording's audio unless it is here already.
    async fn fetch(&self, id: i64, format: Option<&str>) -> Result<(), ApiError> {
        let _turn = self.fetching.lock().await;
        let index = self.dir.join("index.sqlite");
        let row = blocking(move || {
            let ix = Index::open_reader(&index)
                .map_err(|_| unavailable("nothing copied from this site yet"))?;
            ix.get(id).map_err(db_err)
        })
        .await?;
        // What isn't there gets its answer from the copy.
        let Some(row) = row else { return Ok(()) };
        let Ok((path, _)) = audio_file(&row, format) else {
            return Ok(());
        };
        let to = self.dir.join(&path);
        if tokio::fs::try_exists(&to).await.unwrap_or(false) {
            return Ok(());
        }
        let link = self.link().ok_or_else(|| {
            unavailable(format!(
                "{} isn't connected, and nobody played this here before",
                self.name
            ))
        })?;
        let query = format.map(|f| format!("?format={f}")).unwrap_or_default();
        let audio = ask(
            &link,
            Method::GET,
            &format!("recordings/{id}/audio{query}"),
            Body::empty(),
        )
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e.into()))?;
        let dir = self.dir.clone();
        blocking(move || {
            keep(&dir, &to, &audio).map_err(|e| {
                eprintln!("hub: keeping {}: {e}", to.display());
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "can't store it here".into(),
                )
            })
        })
        .await
    }
}

/// Store a fetched file, and make room for it.
fn keep(dir: &Path, to: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(p) = to.parent() {
        std::fs::create_dir_all(p)?;
    }
    let part = to.with_extension("part");
    std::fs::write(&part, data)?;
    std::fs::rename(&part, to)?;
    let mut files = Vec::new();
    list_audio(dir, &mut files)?;
    let mut used: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, size, path) in files {
        if used <= KEEP_AUDIO {
            break;
        }
        if path != to {
            std::fs::remove_file(path)?;
            used -= size;
        }
    }
    Ok(())
}

/// The files below the date folders in `dir`: when written, size, path.
fn list_audio(
    dir: &Path,
    out: &mut Vec<(std::time::SystemTime, u64, PathBuf)>,
) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let m = e.metadata()?;
        if m.is_dir() {
            list_audio(&e.path(), out)?;
        } else if !e.file_name().to_string_lossy().starts_with("index.sqlite") {
            out.push((m.modified()?, m.len(), e.path()));
        }
    }
    Ok(())
}

/// Ask a site for something as the hub itself.
async fn ask(link: &Link, method: Method, path: &str, body: Body) -> Result<Vec<u8>, String> {
    let req = Request::builder()
        .method(method)
        .uri(format!("/api/v1/{path}"))
        .header(header::HOST, "site")
        .header(ACTOR, "hub")
        .header(PERMS, perm::ALL)
        .body(body)
        .map_err(|e| e.to_string())?;
    let r = link.request(req).await?;
    let status = r.status();
    let b = axum::body::to_bytes(r.into_body(), ANSWER_MAX)
        .await
        .map_err(|_| "the connection to the site was lost")?;
    if !status.is_success() {
        return Err(format!("the site answered {status}"));
    }
    Ok(b.into())
}

// ---------- a site connecting ----------

pub(crate) async fn connect(
    State(s): State<AppState>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let auth = s.auth()?;
    let hub = s.hub()?;
    let unknown = || ApiError(StatusCode::UNAUTHORIZED, "no site has that key".into());
    let key = bearer(&headers).ok_or_else(unknown)?;
    let row = blocking(move || auth.site_by_key(&key).map_err(auth_err))
        .await?
        .ok_or_else(unknown)?;
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return Ok(e.into_response()),
    };
    Ok(ws.on_upgrade(move |sock| async move {
        let site = hub.site(&s, &row.name);
        let (link, run) = Link::new(sock);
        eprintln!("hub: {} connected", row.name);
        seen(&s, &row.name).await;
        // A site that lost its connection comes back before the old one is
        // known to be dead: the newest is the one to use.
        site.set_link(link.clone());
        tokio::select! {
            () = run => {}
            () = follow(&site, &link) => {}
            () = share_accounts(&s, &site, &link) => {}
        }
        eprintln!("hub: {} disconnected", row.name);
        seen(&s, &row.name).await;
    }))
}

async fn seen(s: &AppState, name: &str) {
    let (auth, name) = (s.auth.clone(), name.to_string());
    let _ = blocking(move || {
        if let Some(a) = auth {
            a.site_seen(&name, now_ns()).map_err(auth_err)?;
        }
        Ok(())
    })
    .await;
}

/// Keep the copy of a site's index up to date. Ends when it can't.
async fn follow(site: &Site, link: &Link) {
    if let Err(e) = follow_until_lost(site, link).await
        && link.up()
    {
        eprintln!("hub: copying {}: {e}", site.name);
        // Something is wrong with the copy or the site's answers: trying
        // again at once would only repeat it. Requests still work.
        std::future::pending::<()>().await;
    }
}

async fn follow_until_lost(site: &Site, link: &Link) -> Result<(), String> {
    let dir = site.dir.clone();
    let mut copy = work(move || {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Index::open_copy(&dir.join("index.sqlite")).map_err(|e| e.to_string())
    })
    .await?;
    loop {
        let at = copy.copied().map_err(|e| e.to_string())?;
        let asked = now_ns() / 1_000_000;
        let path = format!("link/changes?epoch={}&seq={}", at.epoch, at.seq);
        let body = match ask(link, Method::GET, &path, Body::empty()).await {
            Ok(b) => b,
            Err(_) if !link.up() => return Ok(()),
            Err(e) => {
                eprintln!("hub: {}: {e}", site.name);
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        let dir = site.dir.clone();
        let (back, more) = work(move || {
            let c: Changes = unzip(&body)?;
            let done = copy.apply(&c).map_err(|e| e.to_string())?;
            for f in done.deleted.iter().filter(|f| inside(f)) {
                // Most were never fetched.
                let _ = std::fs::remove_file(dir.join(f));
            }
            Ok((copy, c.more))
        })
        .await?;
        copy = back;
        if !more {
            site.synced
                .store(asked, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

async fn work<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| "worker failed".to_string())?
}

fn unzip<T: serde::de::DeserializeOwned>(b: &[u8]) -> Result<T, String> {
    use std::io::Read;
    let z = flate2::read::GzDecoder::new(b).take(ANSWER_MAX as u64);
    serde_json::from_reader(std::io::BufReader::new(z)).map_err(|e| format!("its answer: {e}"))
}

/// Send the accounts whenever they change, and hear which codes were used.
async fn share_accounts(s: &AppState, site: &Site, link: &Link) {
    let Some(auth) = s.auth.clone() else {
        return std::future::pending().await;
    };
    let mut there: Option<String> = None;
    let mut asked: Option<tokio::time::Instant> = None;
    let mut said = String::new();
    loop {
        let a = auth.clone();
        let people = work(move || a.people().map_err(|e| e.to_string())).await;
        if let Ok(people) = people {
            let version = people.version();
            let news = there.as_ref().is_some_and(|t| *t != version);
            if news || asked.is_none_or(|t| t.elapsed() >= ACCOUNTS_EVERY) {
                asked = Some(tokio::time::Instant::now());
                let sent = AccountsSent {
                    version,
                    people: news.then_some(people),
                };
                let body = serde_json::to_vec(&sent).unwrap_or_default();
                match ask(link, Method::POST, "link/accounts", body.into())
                    .await
                    .and_then(|b| {
                        serde_json::from_slice::<AccountsHere>(&b).map_err(|e| e.to_string())
                    }) {
                    Ok(here) => {
                        // Not told yet what it has: then the next round
                        // sends them if they differ.
                        let first = there.is_none();
                        there = Some(here.version.unwrap_or_default());
                        let a = auth.clone();
                        let _ = work(move || a.use_up_codes(&here.used).map_err(|e| e.to_string()))
                            .await;
                        if first {
                            continue;
                        }
                    }
                    Err(e) if e != said => {
                        eprintln!("hub: accounts for {}: {e}", site.name);
                        said = e;
                    }
                    Err(_) => {}
                }
            }
        }
        tokio::time::sleep(ACCOUNTS_LOOK).await;
    }
}

// ---------- people using a site through the hub ----------

/// Routes answered from the copy of the index.
fn from_copy(method: &Method, path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    method == Method::GET
        && [
            "recordings",
            "qsos",
            "packets",
            "winlink",
            "ft8",
            "transcripts",
        ]
        .contains(&first)
}

/// Routes about people, not about a scanner: only at the hub itself.
fn hub_only(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    ["auth", "admin", "sites", "link"].contains(&first)
}

#[derive(Deserialize)]
struct FormatParam {
    format: Option<String>,
}

pub(crate) async fn at_site(
    State(s): State<AppState>,
    client: Client,
    UrlPath((name, path)): UrlPath<(String, String)>,
    mut req: Request,
) -> Result<Response, ApiError> {
    let hub = s.hub()?;
    let caller = s.caller(req.headers()).await?;
    let known = s.known_sites().await?;
    if hub_only(&path) || !known.iter().any(|x| x.name == name) {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such site".into()));
    }
    let site = hub.site(&s, &name);
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    // As the browser sent it: `path` above is decoded.
    let raw = req
        .uri()
        .path()
        .splitn(6, '/')
        .nth(5)
        .unwrap_or_default()
        .to_string();
    let to: axum::http::Uri = format!("/api/v1/{raw}{query}")
        .parse()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "not an address".into()))?;

    if from_copy(req.method(), &path) {
        if let Some(id) = path
            .strip_prefix("recordings/")
            .and_then(|p| p.strip_suffix("/audio"))
            .and_then(|id| id.parse().ok())
        {
            caller.require(perm::RECORDINGS_PLAY)?;
            if s.egress_level(caller.class) == egress::Level::Spent {
                return Err(budget_spent());
            }
            let format = UrlQuery::<FormatParam>::try_from_uri(req.uri())
                .ok()
                .and_then(|q| q.0.format);
            site.fetch(id, format.as_deref()).await?;
        }
        // A request of its own: this one has the outer route's parameters.
        let (parts, body) = req.into_parts();
        let mut req = Request::new(body);
        *req.uri_mut() = to;
        *req.headers_mut() = parts.headers;
        let r = site.copy.clone().oneshot(req).await;
        return r.map_err(|e| match e {});
    }

    let link = site.linked()?;
    if req.method() != Method::GET {
        caller.require_csrf(req.headers())?;
    }
    if !live::same_origin(req.headers()) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "cross-site request refused".into(),
        ));
    }
    let mut passed = Request::builder()
        .method(req.method())
        .uri(to)
        .body(Body::empty())
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "not a request".into()))?;
    // Named ones only: no cookie, token or header of ours gets through.
    for k in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::ACCEPT,
        header::CONNECTION,
        header::UPGRADE,
        header::SEC_WEBSOCKET_KEY,
        header::SEC_WEBSOCKET_VERSION,
        header::SEC_WEBSOCKET_PROTOCOL,
    ] {
        if let Some(v) = req.headers().get(&k) {
            passed.headers_mut().insert(k, v.clone());
        }
    }
    let actor: String = caller
        .actor()
        .chars()
        .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
        .collect();
    let perms: Vec<&str> = caller.perms.iter().collect();
    for (k, v) in [
        ("host", "site"),
        (ACTOR, &actor),
        (PERMS, &perms.join(" ")),
        (CLIENT, &client.0),
    ] {
        let v = HeaderValue::from_str(v)
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "not a request".into()))?;
        passed.headers_mut().insert(k, v);
    }
    let browser = req.headers().get(header::UPGRADE).is_some();
    let browser = browser.then(|| hyper::upgrade::on(&mut req));
    *passed.body_mut() = req.into_body();
    let mut r = link
        .request(passed)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e.into()))?;
    if r.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(browser) = browser
    {
        let there = hyper::upgrade::on(&mut r);
        let meter = s.meter(caller.class);
        tokio::spawn(async move {
            if let (Ok(b), Ok(t)) = tokio::join!(browser, there) {
                splice(b, t, meter).await;
            }
        });
    }
    Ok(r)
}

/// Pass a WebSocket's bytes both ways, counting those to the browser. When
/// its data allowance is spent, it ends.
async fn splice(
    browser: hyper::upgrade::Upgraded,
    site: hyper::upgrade::Upgraded,
    meter: egress::Meter,
) {
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut from_browser, mut to_browser) = tokio::io::split(TokioIo::new(browser));
    let (mut from_site, mut to_site) = tokio::io::split(TokioIo::new(site));
    let down = async {
        let mut buf = vec![0u8; 16 * 1024];
        while let Ok(n) = from_site.read(&mut buf).await {
            if n == 0
                || meter.level() == egress::Level::Spent
                || to_browser.write_all(&buf[..n]).await.is_err()
            {
                break;
            }
            meter.add(n);
        }
    };
    tokio::select! {
        () = down => {}
        _ = tokio::io::copy(&mut from_browser, &mut to_site) => {}
    }
}

impl AppState {
    fn hub(&self) -> Result<HubHandle, ApiError> {
        self.hub.clone().ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "this scanner has no sites".into(),
        ))
    }

    async fn known_sites(&self) -> Result<Vec<SiteRow>, ApiError> {
        let auth = self.auth()?;
        blocking(move || auth.sites().map_err(auth_err)).await
    }
}

pub(crate) async fn list_sites(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_any(&[
        perm::LIVE_VIEW,
        perm::RECORDINGS_VIEW,
        perm::PACKETS_VIEW,
        perm::FT8_VIEW,
        perm::NODE_VIEW,
        perm::ADMIN_SITES,
    ])?;
    let Ok(hub) = s.hub() else {
        return Ok(Json(serde_json::json!([])));
    };
    let mut out = vec![serde_json::json!({
        "name": null, "label": hub.label, "connected": true, "last_seen_ns": null,
    })];
    for row in s.known_sites().await? {
        let connected = hub.site(&s, &row.name).link().is_some();
        out.push(serde_json::json!({
            "name": row.name,
            "label": row.label,
            "connected": connected,
            "last_seen_ns": row.last_seen_ns,
        }));
    }
    Ok(Json(out.into()))
}

/// Every site's recordings in one list. Ids are each site's own, so it is
/// paged by time.
pub(crate) async fn all_recordings(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(mut p): UrlQuery<ListParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let hub = s.hub()?;
    let c = s.caller(&headers).await?;
    c.require(perm::RECORDINGS_VIEW)?;
    let sees = Sees::of(&c);
    sees.check_filters(&p)?;
    (p.before_id, p.after_id) = (None, None);
    let mut q = list_query(p, 50);
    q.limit = q.limit.clamp(1, 500);
    let sites = s.known_sites().await?;
    let (items, next) = blocking(move || {
        let ids = s.dmr_ids();
        add_callsign_ids(&mut q, ids.as_ref());
        let mut all: Vec<(Option<&str>, Row)> = Vec::new();
        let here = s.index()?.search(&q).map_err(db_err)?;
        all.extend(here.into_iter().map(|r| (None, r)));
        for site in &sites {
            // One that never connected has no copy.
            let file = hub.dir.join(&site.name).join("index.sqlite");
            if let Ok(ix) = Index::open_reader(&file) {
                let rows = ix.search(&q).map_err(db_err)?;
                all.extend(rows.into_iter().map(|r| (Some(site.name.as_str()), r)));
            }
        }
        all.sort_by_key(|(_, r)| std::cmp::Reverse(r.start_ns));
        all.truncate(q.limit);
        let next = (all.len() == q.limit)
            .then(|| all.last().map(|(_, r)| r.start_ns as f64 / 1e9))
            .flatten();
        let items: Vec<serde_json::Value> = all
            .into_iter()
            .map(|(site, r)| {
                let base = match site {
                    Some(n) => format!("/api/v1/sites/{n}"),
                    None => s.base.to_string(),
                };
                let mut v = serde_json::to_value(recording(&base, r, ids.as_ref(), sees))
                    .unwrap_or_default();
                v["site"] = site.into();
                v
            })
            .collect();
        Ok((items, next))
    })
    .await?;
    Ok(Json(
        serde_json::json!({ "items": items, "next_until": next }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewSite {
    name: String,
    #[serde(default)]
    label: String,
}

pub(crate) async fn add_site(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<NewSite>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.hub()?;
    let c = s.caller(&headers).await?;
    c.require_write(perm::ADMIN_SITES, &headers)?;
    // Its key gets a site everyone's password hashes and code secrets.
    if !c.perms.is_all() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "only someone in the admins group can add a site".into(),
        ));
    }
    let auth = s.auth()?;
    let name = req.name.clone();
    let key = blocking(move || {
        auth.add_site(&req.name, &req.label, now_ns())
            .map_err(auth_err)
    })
    .await?;
    s.audit(&c, "site_added", &name, &client);
    Ok(Json(serde_json::json!({ "name": name, "key": key })))
}

pub(crate) async fn remove_site(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(name): UrlPath<String>,
) -> Result<StatusCode, ApiError> {
    let hub = s.hub()?;
    let c = s.caller(&headers).await?;
    c.require_write(perm::ADMIN_SITES, &headers)?;
    let auth = s.auth()?;
    let n = name.clone();
    // Its name is only used as a folder once it is known to be a site's.
    if !blocking(move || auth.delete_site(&n).map_err(auth_err)).await? {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such site".into()));
    }
    let site = hub.sites().remove(&name);
    if let Some(site) = site {
        site.link.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    let dir = hub.dir.join(&name);
    blocking(move || {
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| {
                eprintln!("hub: deleting {}: {e}", dir.display());
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the site is gone, but its copy here couldn't be deleted".into(),
                )
            })?;
        }
        Ok(())
    })
    .await?;
    s.audit(&c, "site_removed", &name, &client);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;
