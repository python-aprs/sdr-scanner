//! The site's end: connecting to the hub, and what the hub asks for that no
//! browser does.

use super::link;
use super::registry::SiteCommand;
use crate::accounts::shared::{People, UsedCodes};
use crate::*;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Extension};
use scanner_store::sync::{Changes, Cursor};
use std::time::Duration;

/// How long to hold the hub's question for news when there is none.
pub const WAIT: Duration = Duration::from_secs(55);
/// Changes nobody announces (a star, a transcript) are found this soon.
const LOOK: Duration = Duration::from_secs(2);
/// Longest wait between tries to reach the hub.
const RETRY_MAX: Duration = Duration::from_secs(120);

/// Who a request passed on by the hub is from: their name in the activity
/// log, permissions (space separated) and address. Read only on the link.
pub const ACTOR: &str = "x-scanner-actor";
pub const PERMS: &str = "x-scanner-perms";
pub const CLIENT: &str = "x-scanner-client";

/// Where a site finds its hub.
#[derive(Debug, Clone)]
pub struct HubAddress {
    /// `wss://...`
    url: String,
    key: String,
    /// As given, for messages.
    pub shown: String,
}

impl HubAddress {
    /// `url` is the hub's address in a browser. Accounts cross this
    /// connection, so anything but this machine itself needs https.
    pub fn new(url: &str, key: String) -> Result<Self, String> {
        let shown = url.trim_end_matches('/').to_string();
        let uri: axum::http::Uri = shown
            .parse()
            .map_err(|_| format!("{url:?} is not an address"))?;
        let host = uri.host().unwrap_or_default();
        let here = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|a| a.is_loopback());
        let base = match uri.scheme_str() {
            Some("https") => shown.replacen("https", "wss", 1),
            Some("http") if here => shown.replacen("http", "ws", 1),
            Some("http") => return Err("the hub's address must be https".into()),
            _ => return Err("the hub's address starts with https://".into()),
        };
        Ok(HubAddress {
            url: format!("{base}/api/v1/link"),
            key,
            shown,
        })
    }
}

/// Stay connected to the hub, for as long as the program runs.
pub(crate) async fn stay_connected(state: AppState, hub: HubAddress) {
    let mut wait = Duration::from_secs(1);
    // The log starts with everything there is, once.
    loop {
        let index = state.recordings.join("index.sqlite");
        let tracked = tokio::task::spawn_blocking(move || {
            Index::open_reader(&index).and_then(|ix| ix.track())
        });
        let e = match tracked.await {
            Ok(Ok(_)) => break,
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        // Busy, or the disk is full: both pass.
        eprintln!("hub: can't keep a log of changes in index.sqlite, trying again: {e}");
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
    }
    let app = app(state);
    wait = Duration::from_secs(1);
    let mut said = String::new();
    loop {
        let started = tokio::time::Instant::now();
        match connect(&hub).await {
            Ok(ws) => {
                eprintln!("hub: connected to {}", hub.shown);
                said.clear();
                link::serve(ws, app.clone()).await;
                eprintln!("hub: connection to {} lost", hub.shown);
            }
            // Once, not every two minutes through an outage.
            Err(e) if e != said => {
                eprintln!("hub: {}: {e}", hub.shown);
                said = e;
            }
            Err(_) => {}
        }
        wait = if started.elapsed() > Duration::from_secs(60) {
            Duration::from_secs(1)
        } else {
            (wait * 2).min(RETRY_MAX)
        };
        tokio::time::sleep(wait).await;
    }
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(hub: &HubAddress) -> Result<Ws, String> {
    use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest};
    let mut req = hub
        .url
        .as_str()
        .into_client_request()
        .map_err(|e| e.to_string())?;
    let auth = format!("Bearer {}", hub.key);
    let auth = HeaderValue::from_str(&auth).map_err(|_| "the key has odd characters in it")?;
    req.headers_mut().insert(header::AUTHORIZATION, auth);
    let ws = tokio::time::timeout(
        Duration::from_secs(30),
        tokio_tungstenite::connect_async(req),
    );
    match ws.await {
        Err(_) => Err("no answer".into()),
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(Error::Http(r))) if r.status() == StatusCode::UNAUTHORIZED => {
            Err("it doesn't know this site's key (SCANNER_HUB_KEY)".into())
        }
        Ok(Err(e)) => Err(e.to_string()),
    }
}

/// This site's web interface as the hub gets it: callers are who the hub
/// says they are.
pub(crate) fn app(state: AppState) -> Router {
    let state = AppState {
        linked: true,
        client_ip_header: Some(header::HeaderName::from_static(CLIENT)),
        ..state
    };
    let here = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    Router::new()
        .route("/api/v1/link/changes", get(changes))
        .route(
            "/api/v1/link/accounts",
            post(accounts).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .with_state(state.clone())
        .merge(router(state))
        .layer(Extension(ConnectInfo(here)))
}

/// What is new in the index after a cursor; waits up to [`WAIT`] for
/// something. Compressed, as most sites are on a phone's data plan.
async fn changes(
    State(s): State<AppState>,
    UrlQuery(after): UrlQuery<Cursor>,
) -> Result<Response, ApiError> {
    let until = tokio::time::Instant::now() + WAIT;
    let mut stored = s.stored.subscribe();
    let mut ix = s.index()?;
    loop {
        let (back, c): (Index, Changes) = blocking({
            let after = after.clone();
            move || {
                let c = ix.changes(&after, 1000).map_err(db_err)?;
                Ok((ix, c))
            }
        })
        .await?;
        ix = back;
        let now = tokio::time::Instant::now();
        if c.from_start || !c.tables.is_empty() || now >= until {
            return gzip(&c);
        }
        let look = (now + LOOK).min(until);
        tokio::select! {
            _ = tokio::time::sleep_until(look) => {}
            // An error (missed some) is news too, but not one to spin on.
            Ok(_) = stored.recv() => {}
        }
    }
}

fn gzip(v: &impl Serialize) -> Result<Response, ApiError> {
    use std::io::Write;
    let odd = |_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "compressing".into());
    let json = serde_json::to_vec(v).unwrap_or_default();
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&json).map_err(odd)?;
    Ok(z.finish().map_err(odd)?.into_response())
}

/// The hub's accounts, or just their version to see if they are here.
#[derive(Serialize, Deserialize)]
pub struct AccountsSent {
    pub version: String,
    pub people: Option<People>,
}

#[derive(Serialize, Deserialize)]
pub struct AccountsHere {
    /// The version this site has now.
    pub version: Option<String>,
    pub used: Vec<UsedCodes>,
    /// What the nodes here can be told to do.
    #[serde(default)]
    pub commands: Vec<SiteCommand>,
}

async fn accounts(State(s): State<AppState>, body: Bytes) -> Result<Json<AccountsHere>, ApiError> {
    let auth = s.auth()?;
    let sent: AccountsSent = serde_json::from_slice(&body)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "not accounts".into()))?;
    let commands = s.nodes.iter().flat_map(|n| n.file.catalog());
    let commands = commands.map(SiteCommand::from).collect();
    blocking(move || {
        if let Some(p) = sent.people {
            if let Some(b) = auth.take_people(&p).map_err(auth_err)? {
                eprintln!("hub: the accounts are the hub's now; the ones from before are in {b}");
            }
            auth.audit(now_ns(), "hub", "accounts_synced", "", "-");
        }
        Ok(Json(AccountsHere {
            version: auth.people_from_hub().map_err(auth_err)?,
            used: auth.used_codes().map_err(auth_err)?,
            commands,
        }))
    })
    .await
}

/// Who the hub says is calling.
pub(crate) fn caller(headers: &HeaderMap) -> Caller {
    let text = |k| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    let perms: Perms = text(PERMS).split_whitespace().collect();
    Caller {
        class: if perms.has(perm::BUDGET_EXEMPT) {
            egress::Class::Exempt
        } else {
            egress::Class::Limited
        },
        perms,
        via: Via::Hub(text(ACTOR).to_string()),
    }
}

/// While the accounts are the hub's, they aren't changed here.
pub(crate) async fn accounts_are_the_hubs(
    State(s): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path();
    let accounts = path.starts_with("/api/v1/admin/")
        || path.starts_with("/api/v1/auth/codes")
        || ["/api/v1/auth/register", "/api/v1/auth/password"].contains(&path);
    if let Some(hub) = &s.hub_address
        && accounts
        && req.method() != axum::http::Method::GET
    {
        return ApiError(
            StatusCode::CONFLICT,
            format!("accounts here are the ones at {hub}; change them there").into(),
        )
        .into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hub_is_reached_over_https() {
        let to = |u| HubAddress::new(u, "k".into()).map(|h| h.url);
        assert_eq!(
            to("https://scanner.example/").unwrap(),
            "wss://scanner.example/api/v1/link"
        );
        assert_eq!(
            to("http://127.0.0.1:8080").unwrap(),
            "ws://127.0.0.1:8080/api/v1/link"
        );
        for bad in ["http://scanner.example", "scanner.example", "ftp://x", ""] {
            assert!(to(bad).is_err(), "{bad}");
        }
    }
}
