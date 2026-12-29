//! A hub and a site talking over a real connection on this machine.

use super::*;
use crate::accounts::GroupEdit;
use futures_util::StreamExt;
use scanner_store::Recorder;
use scanner_store::index::NewRow;
use site::HubAddress;

const PASSWORD: &str = "correct horse battery";

struct Scanner {
    dir: tempfile::TempDir,
    state: AppState,
}

fn scanner(source: &str) -> Scanner {
    let dir = tempfile::tempdir().unwrap();
    drop(Recorder::new(dir.path()).unwrap());
    let auth = AuthStore::open(&dir.path().join("auth.sqlite")).unwrap();
    auth.create_admin("masen", PASSWORD, now_ns()).unwrap();
    let status = LiveStatus {
        source: source.into(),
        ..Default::default()
    };
    let mut state = AppState::new(
        Arc::new(RwLock::new(status)),
        dir.path().into(),
        Public::default(),
        Some(Arc::new(auth)),
    );
    state.egress = Some(Arc::new(egress::Egress::new(0, None)));
    Scanner { dir, state }
}

impl Scanner {
    /// Record something at `secs`, saying `audio`.
    fn hears(&self, secs: i64, freq_hz: f64, audio: &[u8]) -> i64 {
        let ix = Index::open(&self.dir.path().join("index.sqlite")).unwrap();
        let wav_path = &format!("2026/12/23/{secs}.wav");
        let row = NewRow {
            freq_hz,
            channel: None,
            origin: "listed",
            mode: "nbfm",
            start_ns: secs * 1_000_000_000,
            audio_rate: 8000,
            wav_path,
        };
        let id = ix.insert(&row).unwrap();
        std::fs::create_dir_all(self.dir.path().join("2026/12/23")).unwrap();
        std::fs::write(self.dir.path().join(wav_path), audio).unwrap();
        let end = (secs + 1) * 1_000_000_000;
        ix.complete(id, end, 1.0, 1.0, 20.0, 15.0, wav_path, audio.len() as u64)
            .unwrap();
        let _ = self.state.stored.send(scanner_store::Stored::Recording(id));
        id
    }
}

/// Serve `state` on this machine.
async fn listen(state: &AppState) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(l, app).await });
    addr
}

struct Asker {
    state: AppState,
    token: Option<String>,
}

impl Asker {
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: serde_json::Value,
    ) -> (StatusCode, Vec<u8>) {
        let mut r = Request::builder()
            .method(method)
            .uri(format!("/api/v1/{path}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(t) = &self.token {
            r = r.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let body = match body {
            serde_json::Value::Null => Body::empty(),
            b => b.to_string().into(),
        };
        let r = router(self.state.clone())
            .oneshot(r.body(body).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        (status, b.into())
    }

    async fn get(&self, path: &str) -> (StatusCode, serde_json::Value) {
        let (s, b) = self.send("GET", path, serde_json::Value::Null).await;
        (s, serde_json::from_slice(&b).unwrap_or_default())
    }

    /// Ask until `ok` likes the answer.
    async fn until(
        &self,
        path: &str,
        ok: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let mut last = Default::default();
        for _ in 0..150 {
            last = self.get(path).await.1;
            if ok(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{path}: {last}");
    }
}

fn count(n: usize) -> impl Fn(&serde_json::Value) -> bool {
    move |v| v["items"].as_array().is_some_and(|a| a.len() == n)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_site_used_through_the_hub() {
    let mut hub = scanner("hub radio");
    hub.state.hub = Some(Hub::new(hub.dir.path(), "Home".into()));
    let hill = scanner("hill radio");
    let auth = hub.state.auth.clone().unwrap();
    auth.create_group(
        "listeners",
        &GroupEdit {
            description: None,
            permissions: Some(vec![
                perm::RECORDINGS_VIEW.into(),
                perm::RECORDINGS_PLAY.into(),
            ]),
        },
    )
    .unwrap();
    let ann = auth
        .create_user("ann", PASSWORD, &["listeners".into()], now_ns())
        .unwrap();
    let token = |owner| {
        Some(
            auth.create_token_for(owner, None, "t", None, now_ns())
                .unwrap()
                .1,
        )
    };
    let at_hub = |token| Asker {
        state: hub.state.clone(),
        token,
    };
    let masen = auth.user_named("masen").unwrap().id;
    let (admin, ann, visitor) = (
        at_hub(token(Some(masen))),
        at_hub(token(Some(ann))),
        at_hub(None),
    );

    hub.hears(1000, 146.52e6, b"here");
    let first = hill.hears(1001, 441.7e6, b"first at the hill");
    let addr = listen(&hub.state).await;

    // A site needs a key.
    let site = serde_json::json!({ "name": "hill", "label": "The hill" });
    assert_eq!(ann.send("POST", "admin/sites", site.clone()).await.0, 403);
    let (status, b) = admin.send("POST", "admin/sites", site).await;
    assert_eq!(status, 200);
    let key = serde_json::from_slice::<serde_json::Value>(&b).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(visitor.get("link").await.0, 401);
    assert_eq!(admin.get("sites/nowhere/status").await.0, 404);
    assert_eq!(
        admin.get("sites/hill/status").await.0,
        503,
        "not connected yet"
    );

    let address = HubAddress::new(&format!("http://{addr}"), key).unwrap();
    let mut hill_state = hill.state.clone();
    hill_state.hub_address = Some(address.shown.as_str().into());
    let running = tokio::spawn(site::stay_connected(hill_state.clone(), address.clone()));

    // What it heard before, and what it hears now, is copied.
    let list = admin.until("sites/hill/recordings", count(1)).await;
    assert_eq!(list["items"][0]["freq_hz"], 441.7e6);
    let url = list["items"][0]["audio_url"].as_str().unwrap();
    assert_eq!(url, format!("/api/v1/sites/hill/recordings/{first}/audio"));
    let second = hill.hears(999, 441.7e6, b"second at the hill");
    admin.until("sites/hill/recordings", count(2)).await;
    let sites = admin.get("sites").await.1;
    assert_eq!(sites[0]["label"], "Home");
    assert_eq!(
        (&sites[1]["name"], &sites[1]["connected"]),
        (&"hill".into(), &true.into())
    );

    // A picture decoded there: listed from the copy, its file fetched.
    {
        let ix = Index::open(&hill.dir.path().join("index.sqlite")).unwrap();
        std::fs::write(hill.dir.path().join("2026/12/23/1001.png"), b"pixels").unwrap();
        let picture = scanner_store::data::NewData {
            kind: "picture",
            start_ns: 1_001_000_000_000,
            end_ns: 1_002_000_000_000,
            file: Some(("2026/12/23/1001.png", 6)),
            ..Default::default()
        };
        ix.finish_decode(first, 1, Ok(&[picture]), 2).unwrap();
        let _ = hill.state.stored.send(scanner_store::Stored::Data(1));
    }
    let list = admin.until("sites/hill/data", count(1)).await;
    let url = list["items"][0]["image_url"].as_str().unwrap();
    assert_eq!(url, "/api/v1/sites/hill/data/1/image");
    let image = url.strip_prefix("/api/v1/").unwrap();
    assert_eq!(ann.get(image).await.0, 403);
    let got = admin.send("GET", image, serde_json::Value::Null).await;
    assert_eq!(got, (StatusCode::OK, b"pixels".to_vec()));

    // Both together, newest first, in pages.
    let all = ann.get("sites/recordings?limit=2").await.1;
    let who: Vec<_> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["site"].clone())
        .collect();
    assert_eq!(who, ["hill".into(), serde_json::Value::Null]);
    let after = all["next"].as_str().unwrap();
    let rest = ann
        .get(&format!("sites/recordings?limit=2&after={after}"))
        .await
        .1;
    assert_eq!(rest["items"][0]["id"], second);

    // Audio comes once, and only for those who may play it.
    let audio = format!("sites/hill/recordings/{first}/audio");
    assert_eq!(visitor.get(&audio).await.0, 401);
    let null = serde_json::Value::Null;
    assert_eq!(
        ann.send("GET", &audio, null.clone()).await,
        (StatusCode::OK, b"first at the hill".to_vec())
    );
    assert!(
        hub.dir
            .path()
            .join("sites/hill/2026/12/23/1001.wav")
            .exists()
    );

    // Again also while another one is on its way.
    let site = hub.state.hub.clone().unwrap().site(&hub.state, "hill");
    let turn = site.fetching.lock().await;
    let again = ann.send("GET", &audio, null.clone());
    let again = tokio::time::timeout(Duration::from_secs(5), again).await;
    assert_eq!(again.expect("no waiting").0, 200);
    drop(turn);

    // The rest is asked of the site, which checks what the caller may do.
    assert_eq!(
        admin.get("sites/hill/status").await.1["source"],
        "hill radio"
    );
    assert_eq!(admin.get("status").await.1["source"], "hub radio");
    let star = serde_json::json!({ "starred": true });
    let one = format!("sites/hill/recordings/{first}");
    assert_eq!(ann.send("PATCH", &one, star.clone()).await.0, 403);
    assert_eq!(admin.send("PATCH", &one, star).await.0, 200);
    admin.until(&one, |r| r["starred"] == true).await;
    // Nothing about people, and nothing only the hub asks for.
    for p in [
        "auth/session",
        "admin/access",
        "link/changes?epoch=&seq=0",
        "sites",
    ] {
        assert_eq!(admin.get(&format!("sites/hill/{p}")).await.0, 404, "{p}");
    }

    // The hub's accounts work at the site, and are changed only at the hub.
    let hill_auth = hill.state.auth.clone().unwrap();
    for _ in 0..100 {
        if hill_auth.user_named("ann").is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(hill_auth.people().unwrap(), auth.people().unwrap());
    let log = hill_auth.recent_audit(10).unwrap();
    assert!(
        log.iter()
            .any(|e| e.action == "recording_starred" && e.actor == "token:t")
    );
    // Which can be read here, by those who may read this one's.
    let (status, log) = admin.get("sites/hill/admin/audit?limit=10").await;
    assert_eq!(status, 200);
    let log = log.as_array().unwrap();
    assert!(log.iter().any(|e| e["action"] == "recording_starred"));
    for who in [&ann, &visitor] {
        assert_eq!(who.get("sites/hill/admin/audit").await.0, 403);
    }
    let r = admin.send("POST", "sites/hill/admin/audit", serde_json::Value::Null);
    assert_eq!(r.await.0, 404);
    let there = Asker {
        token: Some(hill_auth.create_token("t", None, now_ns()).unwrap().1),
        state: hill_state,
    };
    let bob = serde_json::json!({ "username": "bob", "password": PASSWORD });
    assert_eq!(there.send("POST", "admin/users", bob).await.0, 409);
    // Who asks can't be made up in a request to the site itself.
    let r = Request::builder()
        .uri("/api/v1/recordings")
        .header(PERMS, "*")
        .header(ACTOR, "masen")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router(hill.state.clone())
            .oneshot(r)
            .await
            .unwrap()
            .status(),
        401
    );

    // Live data comes straight from the site.
    let ws = format!("ws://{addr}/api/v1/sites/hill/live");
    let (mut ws, _) = tokio_tungstenite::connect_async(ws).await.unwrap();
    let mut said = Vec::new();
    while said.len() < 2 {
        let m = ws.next().await.unwrap().unwrap();
        if let Ok(t) = m.to_text()
            && t.starts_with('{')
        {
            said.push(serde_json::from_str::<serde_json::Value>(t).unwrap());
        }
    }
    assert_eq!(said[0]["type"], "hello");
    assert_eq!(said[1]["source"], "hill radio");
    drop(ws);

    // The site goes away: what is here stays, the rest says so.
    running.abort();
    admin.until("sites", |v| v[1]["connected"] == false).await;
    assert!(count(2)(&admin.get("sites/hill/recordings").await.1));
    assert_eq!(ann.send("GET", &audio, null).await.0, 200);
    let other = format!("sites/hill/recordings/{second}/audio");
    assert_eq!(admin.get(&other).await.0, 503);
    assert_eq!(admin.get("sites/hill/status").await.0, 503);

    // And comes back: what it did meanwhile follows, deletions too.
    let ix = Index::open_reader(&hill.dir.path().join("index.sqlite")).unwrap();
    scanner_store::retention::delete_recording(hill.dir.path(), &ix, first).unwrap();
    let third = hill.hears(1003, 442e6, b"third");
    let running = tokio::spawn(site::stay_connected(hill.state.clone(), address));
    let list = admin
        .until("sites/hill/recordings", |v| {
            v["items"][0]["id"] == third && count(2)(v)
        })
        .await;
    assert_eq!(list["items"][1]["id"], second);
    assert!(
        !hub.dir
            .path()
            .join("sites/hill/2026/12/23/1001.wav")
            .exists()
    );

    // Removed, its key and copy are gone.
    assert_eq!(
        admin
            .send("DELETE", "admin/sites/hill", serde_json::Value::Null)
            .await
            .0,
        204
    );
    assert_eq!(admin.get("sites/hill/recordings").await.0, 404);
    assert!(!hub.dir.path().join("sites/hill").exists());
    running.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_key_ends_the_old_connection() {
    let mut hub = scanner("hub radio");
    hub.state.hub = Some(Hub::new(hub.dir.path(), "Home".into()));
    let auth = hub.state.auth.clone().unwrap();
    let masen = auth.user_named("masen").unwrap().id;
    let token = auth.create_token_for(Some(masen), None, "t", None, now_ns());
    let admin = Asker {
        state: hub.state.clone(),
        token: Some(token.unwrap().1),
    };
    let add = async || {
        let site = serde_json::json!({ "name": "hill" });
        let (_, b) = admin.send("POST", "admin/sites", site).await;
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        v["key"].as_str().unwrap().to_string()
    };
    let key = add().await;
    // No codes for anyone until there is a node somewhere to use them on.
    let status = codes_for_a_browser(&hub.state).await;
    assert_eq!(status, 200, "a site may have one");

    let mut hill = scanner("hill radio");
    let node = r#"
        number = "2000"
        [[command]]
        id = "lamp"
        label = "Lamp"
        run = ["/bin/true"]
    "#;
    let node = node::file::NodeFile::parse_alone(node).unwrap();
    hill.state.nodes = vec![Arc::new(node::Node::new(node, None))];
    hill.hears(1000, 441.7e6, b"x");
    // Neither end can start: no index at the site, no folder for the copy.
    let index = hill.dir.path().join("index.sqlite");
    std::fs::rename(&index, index.with_extension("away")).unwrap();
    let copy = hub.dir.path().join("sites/hill");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::write(&copy, b"in the way").unwrap();

    let addr = listen(&hub.state).await;
    let address = HubAddress::new(&format!("http://{addr}"), key).unwrap();
    let running = tokio::spawn(site::stay_connected(hill.state.clone(), address));
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::rename(index.with_extension("away"), &index).unwrap();
    admin.until("sites", |v| v[1]["connected"] == true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::remove_file(&copy).unwrap();
    admin.until("sites/hill/recordings", count(1)).await;

    // The hub can give people what the site's node does.
    let lamp = |v: &serde_json::Value| {
        let list = v["permissions"].as_array();
        list.is_some_and(|l| l.iter().any(|p| p["key"] == "node.run.lamp"))
    };
    admin.until("admin/access", lamp).await;

    // Whoever has the old key hears nothing more.
    let there = hill.state.auth.clone().unwrap();
    for _ in 0..100 {
        if there.people().unwrap() == auth.people().unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    add().await;
    let gone = admin.get("sites").await.1;
    assert_eq!(gone[1]["connected"], false);
    auth.set_password("masen", "another long password").unwrap();
    tokio::time::sleep(ACCOUNTS_LOOK + Duration::from_secs(1)).await;
    let old = there.verify_password("masen", PASSWORD).unwrap();
    assert!(old.is_some(), "the new password went to the old key");
    assert_eq!(admin.get("sites").await.1[1]["connected"], false);
    running.abort();
}

/// What someone logged in at `state` gets for `GET auth/codes`.
async fn codes_for_a_browser(state: &AppState) -> u16 {
    let auth = state.auth.clone().unwrap();
    let id = auth.user_named("masen").unwrap().id;
    let session = auth.create_session(id, now_ns()).unwrap();
    let r = Request::builder()
        .uri("/api/v1/auth/codes")
        .header(
            header::COOKIE,
            format!("scanner_session={}", session.secret),
        )
        .body(Body::empty())
        .unwrap();
    let r = router(state.clone()).oneshot(r).await.unwrap();
    r.status().as_u16()
}

#[tokio::test]
async fn pages_have_every_recording_once() {
    let mut hub = scanner("hub radio");
    hub.state.hub = Some(Hub::new(hub.dir.path(), "Home".into()));
    let auth = hub.state.auth.clone().unwrap();
    let mut want = Vec::new();
    // Starts that a float can't tell apart, and ones that are the same.
    let start = 1_787_000_000_123_456_789;
    let starts = [start, start + 1, start, start + 1, start + 700, start];
    for name in ["", "b", "a"] {
        let dir = match name {
            "" => hub.dir.path().to_path_buf(),
            n => {
                auth.add_site(n, n, 1).unwrap();
                hub.dir.path().join("sites").join(n)
            }
        };
        std::fs::create_dir_all(&dir).unwrap();
        let ix = Index::open(&dir.join("index.sqlite")).unwrap();
        for start_ns in starts {
            let row = NewRow {
                freq_hz: 146.52e6,
                channel: None,
                origin: "listed",
                mode: "nbfm",
                start_ns,
                audio_rate: 8000,
                wav_path: "x",
            };
            let id = ix.insert(&row).unwrap();
            ix.complete(id, start_ns, 1.0, 1.0, 20.0, 15.0, "x", 1)
                .unwrap();
            want.push((std::cmp::Reverse(start_ns), name, std::cmp::Reverse(id)));
        }
    }
    want.sort();
    let want: Vec<_> = want
        .iter()
        .map(|(_, n, id)| (n.to_string(), id.0))
        .collect();
    let admin = Asker {
        token: Some(auth.create_token("t", None, now_ns()).unwrap().1),
        state: hub.state.clone(),
    };
    for limit in [1, 4, 5, 18] {
        let (mut got, mut after) = (Vec::new(), String::new());
        loop {
            let page = format!("sites/recordings?limit={limit}{after}");
            let (status, v) = admin.get(&page).await;
            assert_eq!(status, 200);
            got.extend(v["items"].as_array().unwrap().iter().map(|r| {
                let site = r["site"].as_str().unwrap_or("").to_string();
                (site, r["id"].as_i64().unwrap())
            }));
            match v["next"].as_str() {
                Some(n) => after = format!("&after={n}"),
                None => break,
            }
        }
        assert_eq!(got, want, "{limit} at a time");
    }
    assert_eq!(admin.get("sites/recordings?after=x").await.0, 400);
}

#[test]
fn fetched_audio_makes_room() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.sqlite"), b"x").unwrap();
    let old = dir.path().join("2026/01/01/old.opus");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    let f = std::fs::File::create(&old).unwrap();
    // Takes no space on disk.
    f.set_len(KEEP_AUDIO).unwrap();
    let new = dir.path().join("2026/01/02/new.opus");
    keep(dir.path(), &new, b"sound").unwrap();
    assert!(new.exists() && !old.exists());
    assert!(dir.path().join("index.sqlite").exists());
}
