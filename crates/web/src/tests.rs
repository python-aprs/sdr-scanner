//! API tests, through the router.

use super::*;
use axum::body::Body;
use axum::http::Request;
use scanner_store::data::NewData;
use scanner_store::index::NewRow;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

/// State with one recording, an admin "masen" and an API token.
fn setup(public: Public) -> (tempfile::TempDir, AppState, i64, String) {
    let dir = tempfile::tempdir().unwrap();
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    let id = ix
        .insert(&NewRow {
            freq_hz: 146.52e6,
            channel: Some("Calling"),
            origin: "listed",
            mode: "nbfm",
            start_ns: 1_795_330_443_000_000_000,
            audio_rate: 8000,
            wav_path: "2026/11/22/a.wav",
        })
        .unwrap();
    std::fs::create_dir_all(dir.path().join("2026/11/22")).unwrap();
    std::fs::write(dir.path().join("2026/11/22/a.wav"), b"RIFF0123456789").unwrap();
    ix.complete(id, 0, 1.0, 1.0, 20.0, 15.0, "2026/11/22/a.wav", 14)
        .unwrap();
    let auth = AuthStore::in_memory().unwrap();
    auth.create_admin("masen", PASSWORD, now_ns()).unwrap();
    let (_, token) = auth.create_token("tests", None, now_ns()).unwrap();
    let state = AppState::new(
        Arc::new(RwLock::new(LiveStatus {
            source: "test".into(),
            ..Default::default()
        })),
        dir.path().to_owned(),
        public,
        Some(Arc::new(auth)),
    );
    let mut state = state;
    state.audio = Some(audio::AudioHub::new());
    (dir, state, id, token)
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn cookie(&self) -> Option<String> {
        self.headers
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .and_then(|kv| kv.split_once('='))
            .map(|(_, v)| v.to_string())
    }
}

async fn send(state: &AppState, req: Request<Body>) -> Reply {
    let resp = router(state.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

fn json_req(
    method: &str,
    uri: &str,
    body: serde_json::Value,
    cookie: Option<&str>,
    csrf: Option<&str>,
) -> Request<Body> {
    let mut r = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        r = r.header(header::COOKIE, format!("{SESSION_COOKIE}={c}"));
    }
    if let Some(t) = csrf {
        r = r.header(CSRF_HEADER, t);
    }
    r.body(Body::from(body.to_string())).unwrap()
}

async fn login(state: &AppState, user: &str, pw: &str) -> Reply {
    send(
        state,
        json_req(
            "POST",
            "/api/v1/auth/login",
            serde_json::json!({"username": user, "password": pw}),
            None,
            None,
        ),
    )
    .await
}

async fn get(
    state: &AppState,
    uri: &str,
    token: Option<&str>,
    range: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut req = Request::get(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(r) = range {
        req = req.header(header::RANGE, r);
    }
    let r = send(state, req.body(Body::empty()).unwrap()).await;
    (r.status, r.body)
}

async fn get_with_cookie(state: &AppState, uri: &str, cookie: &str) -> StatusCode {
    let req = Request::get(uri)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
        .body(Body::empty())
        .unwrap();
    send(state, req).await.status
}

/// Every read route × caller × public setting. A new route must be
/// added here (write routes are covered by `write_routes_need_admin_and_csrf`).
#[tokio::test]
async fn route_role_matrix() {
    use StatusCode as S;
    let defaults = Public::default();
    let open = Public {
        live: true,
        recordings: true,
        audio: true,
    };
    let closed = Public {
        live: false,
        recordings: false,
        audio: false,
    };
    // (route, which column of `expect` applies). Routes guarded like
    // status share its column.
    let routes = [
        ("/api/v1/status", 0),
        ("/api/v1/channels", 0),
        ("/api/v1/live", 0),
        ("/api/v1/recordings", 1),
        ("/api/v1/packets", 1),
        ("/api/v1/winlink", 1),
        ("/api/v1/qsos", 1),
        ("/api/v1/nets", 1),
        ("/api/v1/nets/sessions?start_min=1200&freqs=146520000", 1),
        ("/api/v1/transcripts?ids=1", 1),
        ("/api/v1/ft8", 1),
        ("/api/v1/recordings/{id}", 2),
        ("/api/v1/recordings/{id}/audio", 3),
        ("/api/v1/audio", 3),
        ("/api/v1/auth/tokens", 4),
        ("/api/v1/storage", 4),
        ("/api/v1/egress", 4),
    ];
    #[derive(Clone, Copy, Debug)]
    enum Who {
        Nobody,
        WrongToken,
        Token,
        Session,
        ExpiredCookie,
    }
    // (public, caller, expected per route)
    let cases: [(Public, Who, [S; 5]); 11] = [
        (
            defaults,
            Who::Nobody,
            [
                S::OK,
                S::UNAUTHORIZED,
                S::UNAUTHORIZED,
                S::UNAUTHORIZED,
                S::UNAUTHORIZED,
            ],
        ),
        (
            defaults,
            Who::WrongToken,
            [
                S::OK,
                S::FORBIDDEN,
                S::FORBIDDEN,
                S::FORBIDDEN,
                S::FORBIDDEN,
            ],
        ),
        (
            defaults,
            Who::ExpiredCookie,
            [
                S::OK,
                S::UNAUTHORIZED,
                S::UNAUTHORIZED,
                S::UNAUTHORIZED,
                S::UNAUTHORIZED,
            ],
        ),
        (defaults, Who::Token, [S::OK; 5]),
        (defaults, Who::Session, [S::OK; 5]),
        (
            open,
            Who::Nobody,
            [S::OK, S::OK, S::OK, S::OK, S::UNAUTHORIZED],
        ),
        (closed, Who::Nobody, [S::UNAUTHORIZED; 5]),
        (closed, Who::WrongToken, [S::FORBIDDEN; 5]),
        (closed, Who::ExpiredCookie, [S::UNAUTHORIZED; 5]),
        (closed, Who::Token, [S::OK; 5]),
        (closed, Who::Session, [S::OK; 5]),
    ];
    for (public, who, expect) in cases {
        let (_dir, state, id, token) = setup(public);
        let cookie = login(&state, "masen", PASSWORD).await.cookie().unwrap();
        for (route, col) in routes {
            let want = expect[col];
            let uri = route.replace("{id}", &id.to_string());
            let mut got = match who {
                Who::Nobody => get(&state, &uri, None, None).await.0,
                Who::WrongToken => get(&state, &uri, Some("scn_wrong"), None).await.0,
                Who::Token => get(&state, &uri, Some(&token), None).await.0,
                Who::Session => get_with_cookie(&state, &uri, &cookie).await,
                Who::ExpiredCookie => get_with_cookie(&state, &uri, "stale").await,
            };
            // A plain GET that passes the guard is then refused as a
            // bad WebSocket handshake; that is the "allowed" answer.
            if route.starts_with("/api/v1/live") && got == S::BAD_REQUEST
                || route == "/api/v1/audio" && got == S::BAD_REQUEST
            {
                got = S::OK;
            }
            assert_eq!(got, want, "{uri} public={public:?} who={who:?}");
        }
    }
}

#[tokio::test]
async fn login_sets_a_hardened_cookie_and_logout_ends_it() {
    let (_dir, state, _, _) = setup(Public::default());
    let r = login(&state, "masen", "wrong password!").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.cookie().is_none());
    let r = login(&state, "masen", PASSWORD).await;
    assert_eq!(r.status, StatusCode::OK);
    let set = r.headers[header::SET_COOKIE].to_str().unwrap().to_string();
    for attr in ["HttpOnly", "SameSite=Strict", "Secure", "Path=/"] {
        assert!(set.contains(attr), "{set}");
    }
    let cookie = r.cookie().unwrap();
    let csrf = r.json()["csrf_token"].as_str().unwrap().to_string();
    // Who am I.
    let req = Request::get("/api/v1/auth/session")
        .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
        .body(Body::empty())
        .unwrap();
    let me = send(&state, req).await.json();
    assert_eq!(me["role"], "admin");
    assert_eq!(me["username"], "masen");
    assert_eq!(me["csrf_token"], csrf);
    // Logout needs the CSRF token.
    let r = send(
        &state,
        json_req(
            "POST",
            "/api/v1/auth/logout",
            serde_json::json!({}),
            Some(&cookie),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &state,
        json_req(
            "POST",
            "/api/v1/auth/logout",
            serde_json::json!({}),
            Some(&cookie),
            Some(&csrf),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(
        r.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_eq!(
        get_with_cookie(&state, "/api/v1/recordings", &cookie).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn write_routes_need_admin_and_csrf() {
    let (_dir, state, _, token) = setup(Public::default());
    let r = login(&state, "masen", PASSWORD).await;
    let cookie = r.cookie().unwrap();
    let csrf = r.json()["csrf_token"].as_str().unwrap().to_string();
    let body = serde_json::json!({"name": "cron", "expires_days": 30});
    // Anonymous, cookie without CSRF, cookie with the wrong CSRF: refused.
    let r = send(
        &state,
        json_req("POST", "/api/v1/auth/tokens", body.clone(), None, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(
        &state,
        json_req(
            "POST",
            "/api/v1/auth/tokens",
            body.clone(),
            Some(&cookie),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &state,
        json_req(
            "POST",
            "/api/v1/auth/tokens",
            body.clone(),
            Some(&cookie),
            Some("nope"),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Cookie + CSRF works and returns the secret once.
    let r = send(
        &state,
        json_req(
            "POST",
            "/api/v1/auth/tokens",
            body.clone(),
            Some(&cookie),
            Some(&csrf),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let new = r.json();
    let secret = new["token"].as_str().unwrap().to_string();
    assert!(secret.starts_with("scn_"));
    assert_eq!(
        get(&state, "/api/v1/recordings", Some(&secret), None)
            .await
            .0,
        StatusCode::OK
    );
    // A bearer token needs no CSRF header, and can revoke.
    let mut req = Request::delete(format!("/api/v1/auth/tokens/{}", new["id"]))
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    req = req.header(header::CONTENT_TYPE, "application/json");
    let r = send(&state, req.body(Body::empty()).unwrap()).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        get(&state, "/api/v1/recordings", Some(&secret), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // The listing never includes secrets.
    let (_, body) = get(&state, "/api/v1/auth/tokens", Some(&token), None).await;
    let text = String::from_utf8(body).unwrap();
    assert!(
        !text.contains(&secret[4..]) && text.contains("cron"),
        "{text}"
    );
    // Audit trail.
    let log = state.auth.as_ref().unwrap().recent_audit(10).unwrap();
    let actions: Vec<&str> = log.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"token_created") && actions.contains(&"token_revoked"));
}

#[tokio::test]
async fn star_and_delete_recordings() {
    let (dir, state, id, token) = setup(Public {
        recordings: true,
        ..Public::default()
    });
    let uri = format!("/api/v1/recordings/{id}");
    let body = serde_json::json!({"starred": true});
    let bearer = |method: &str, uri: &str, body: Option<serde_json::Value>| {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let b = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        req.body(b).unwrap()
    };
    // Visitors may list recordings here but not change them.
    let r = send(&state, json_req("PATCH", &uri, body.clone(), None, None)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(&state, Request::delete(&uri).body(Body::empty()).unwrap()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // A session needs its CSRF token.
    let l = login(&state, "masen", PASSWORD).await;
    let cookie = l.cookie().unwrap();
    let csrf = l.json()["csrf_token"].as_str().unwrap().to_string();
    let r = send(
        &state,
        json_req("PATCH", &uri, body.clone(), Some(&cookie), None),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &state,
        json_req("PATCH", &uri, body.clone(), Some(&cookie), Some(&csrf)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["starred"], true);
    let count = |q: &'static str| {
        let state = state.clone();
        async move {
            let (_, body) = get(&state, q, None, None).await;
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["items"]
                .as_array()
                .unwrap()
                .len()
        }
    };
    assert_eq!(count("/api/v1/recordings?starred=true").await, 1);
    assert_eq!(count("/api/v1/recordings?starred=false").await, 0);
    let r = send(
        &state,
        bearer("PATCH", "/api/v1/recordings/999", Some(body.clone())),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Delete takes the file and the row.
    let r = send(&state, bearer("DELETE", &uri, None)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!dir.path().join("2026/11/22/a.wav").exists());
    assert_eq!(count("/api/v1/recordings").await, 0);
    let r = send(&state, bearer("DELETE", &uri, None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let log = state.auth.as_ref().unwrap().recent_audit(10).unwrap();
    let actions: Vec<&str> = log.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"recording_starred") && actions.contains(&"recording_deleted"));
}

#[tokio::test]
async fn password_change_ends_other_sessions() {
    let (_dir, state, _, _) = setup(Public::default());
    let a = login(&state, "masen", PASSWORD).await;
    let b = login(&state, "masen", PASSWORD).await;
    let (ca, csrf) = (
        a.cookie().unwrap(),
        a.json()["csrf_token"].as_str().unwrap().to_string(),
    );
    let cb = b.cookie().unwrap();
    let change =
        |current: &str| serde_json::json!({"current": current, "new": "an even better passphrase"});
    let r = send(
        &state,
        json_req(
            "POST",
            "/api/v1/auth/password",
            change("wrong one!!"),
            Some(&ca),
            Some(&csrf),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(
        &state,
        json_req(
            "POST",
            "/api/v1/auth/password",
            change(PASSWORD),
            Some(&ca),
            Some(&csrf),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let fresh = r.cookie().unwrap();
    assert_eq!(
        get_with_cookie(&state, "/api/v1/recordings", &fresh).await,
        StatusCode::OK
    );
    for old in [&ca, &cb] {
        assert_eq!(
            get_with_cookie(&state, "/api/v1/recordings", old).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        login(&state, "masen", PASSWORD).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login(&state, "masen", "an even better passphrase")
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn whats_new_is_public_and_by_release() {
    let (_dir, mut state, _, _) = setup(Public::default());
    let all: Vec<u32> = news::entries().iter().flat_map(|e| e.prs.clone()).collect();
    let newest = &news::entries()[0];
    let old = all
        .iter()
        .filter(|p| !newest.prs.contains(p))
        .copied()
        .collect();
    state.build = Arc::new(news::Build {
        version: "1.0.0+1.gabcdef0".into(),
        tags: vec![news::Tag {
            version: "1.0.0".into(),
            released_s: 1_798_113_600,
            prs: Some(old),
        }],
    });
    let (status, body) = get(&state, "/api/v1/news", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["version"], "1.0.0+1.gabcdef0");
    assert!(v["releases"][0]["version"].is_null());
    assert_eq!(v["releases"][0]["news"][0]["title"], *newest.title);
    assert_eq!(v["releases"][1]["version"], "1.0.0");
    assert_eq!(v["releases"][1]["released_s"], 1_798_113_600);
    let (_, body) = get(&state, "/api/v1/auth/session", None, None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["news_latest"], *newest.date);
}

#[tokio::test]
async fn whats_new_seen_follows_the_account() {
    let (_dir, state, _, _) = setup(Public::default());
    let a = login(&state, "masen", PASSWORD).await;
    assert_eq!(a.json()["news_seen"], "");
    let (ca, csrf) = (
        a.cookie().unwrap(),
        a.json()["csrf_token"].as_str().unwrap().to_string(),
    );
    let seen = |d: &str| serde_json::json!({ "date": d });
    let put = |body, cookie: Option<&str>, csrf: Option<&str>| {
        json_req("PUT", "/api/v1/auth/news-seen", body, cookie, csrf)
    };
    // Needs the session and its CSRF token.
    let r = send(&state, put(seen("2026-12-03"), None, None)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(&state, put(seen("2026-12-03"), Some(&ca), None)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(&state, put(seen("yesterday"), Some(&ca), Some(&csrf))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = send(&state, put(seen("2026-12-03"), Some(&ca), Some(&csrf))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["news_seen"], "2026-12-03");
    // Another browser logged in as the same account sees it.
    let b = login(&state, "masen", PASSWORD).await;
    assert_eq!(b.json()["news_seen"], "2026-12-03");
    let req = Request::get("/api/v1/auth/session")
        .header(
            header::COOKIE,
            format!("{SESSION_COOKIE}={}", b.cookie().unwrap()),
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&state, req).await.json()["news_seen"], "2026-12-03");
    // Visitors keep their own, in the browser.
    let (_, body) = get(&state, "/api/v1/auth/session", None, None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(v["news_seen"].is_null());
}

#[tokio::test]
async fn repeated_failed_logins_are_throttled() {
    let (_dir, state, _, _) = setup(Public::default());
    for _ in 0..LoginLimiter::FREE_FAILURES {
        assert_eq!(
            login(&state, "masen", "guess guess guess").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    // The next failure arms the lockout; after that even the right
    // password waits.
    assert_eq!(
        login(&state, "masen", "guess guess guess").await.status,
        StatusCode::UNAUTHORIZED
    );
    let r = login(&state, "masen", PASSWORD).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key(header::RETRY_AFTER));
    // Unknown usernames count as failures too (and leak nothing).
    let r = login(&state, "nobody", "guess guess guess").await;
    assert_eq!(
        r.status,
        StatusCode::TOO_MANY_REQUESTS,
        "same client address"
    );
}

#[tokio::test]
async fn without_accounts_nobody_is_admin() {
    let (_dir, mut state, _, token) = setup(Public::default());
    state.auth = None;
    assert_eq!(
        get(&state, "/api/v1/recordings", Some(&token), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        login(&state, "masen", PASSWORD).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn qsos_group_the_list_a_window_at_a_time() {
    let (_dir, state, first, token) = setup(Public::default());
    // `first` (146.52, 1 s) is answered 10 s later, and its input heard the
    // reply stronger; a lone call on 147.52 an hour on.
    let ix = Index::open(&state.recordings.join("index.sqlite")).unwrap();
    let t0 = 1_795_330_443_000_000_000_i64;
    let add = |freq_hz: f64, at_s: i64, snr: f64| {
        let id = ix
            .insert(&NewRow {
                freq_hz,
                channel: None,
                origin: "listed",
                mode: "nbfm",
                start_ns: t0 + at_s * 1_000_000_000,
                audio_rate: 8000,
                wav_path: "2026/11/22/a.wav",
            })
            .unwrap();
        ix.complete(
            id,
            0,
            5.0,
            5.0,
            snr as f32,
            snr as f32,
            "2026/11/22/a.wav",
            14,
        )
        .unwrap();
        id
    };
    let reply = add(146.52e6, 10, 10.0);
    let input = add(145.92e6, 10, 25.0);
    let lone = add(147.52e6, 3600, 10.0);
    state.channels.write().unwrap().push(ChannelInfo {
        freq_hz: 145.92e6,
        name: None,
        kind: "repeater_input",
        mode: "nbfm".into(),
        bandwidth_hz: 12_500.0,
        priority: false,
        locked_out: false,
        record: true,
        transcribe: false,
        wide_audio: false,
        no_decode: false,
        pair_hz: Some(146.52e6),
        overridden: false,
        spur: false,
        sites: Vec::new(),
    });
    let fetch = |q: String| {
        let state = state.clone();
        let token = token.clone();
        async move {
            let (st, body) = get(&state, &format!("/api/v1/qsos?{q}"), Some(&token), None).await;
            assert_eq!(st, StatusCode::OK, "{q}");
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        }
    };
    let before = (t0 / 1_000_000_000 + 7200) as f64;
    let v = fetch(format!("before={before}&hours=3")).await;
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{v}");
    let q = &items[0];
    assert_eq!(q["id"], first);
    assert_eq!(q["orphan"], false);
    assert_eq!(q["takes"][0]["rec"]["id"], first);
    assert_eq!(q["takes"][1]["rec"]["id"], input);
    assert_eq!(q["takes"][1]["alts"][0][0], reply);
    assert_eq!(
        q["freqs"],
        serde_json::json!([146_520_000.0, 145_920_000.0])
    );
    // With orphans, the lone call too, newest first.
    let v = fetch(format!("before={before}&hours=3&orphans=true")).await;
    assert_eq!(v["items"][0]["takes"][0]["rec"]["id"], lone);
    assert_eq!(v["items"][0]["orphan"], true);
    // The list's filters apply; nothing older is left to page to.
    let v = fetch(format!(
        "before={before}&hours=3&freq_min=147e6&orphans=true"
    ))
    .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["next_before"], serde_json::Value::Null);
    // A window after them all is empty but pages back.
    let v = fetch(format!("before={}&hours=1", before + 36000.0)).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
    assert!(v["next_before"].is_number());
    let (st, _) = get(&state, "/api/v1/qsos", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn timeline_takes_the_list_filters() {
    let (_dir, state, id, token) = setup(Public::default());
    let (st, body) = get(
        &state,
        "/api/v1/recordings/timeline?freq_min=146e6&freq_max=147e6",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"][0][0], id);
    assert_eq!(v["items"][0][1], 146_520_000);
    assert_eq!(v["truncated"], false);
    // Nothing open: ask again from a little before now.
    let now_ms = (now_ns() / 1_000_000) as i64;
    let cursor = v["cursor"].as_i64().unwrap();
    assert!(
        (now_ms - SETTLE_MS - cursor).abs() < 5_000,
        "{cursor} vs {now_ms}"
    );
    // A call still going: from a little before it began, since it
    // becomes a row only when it ends.
    let started = 1_795_330_500_000_000_000_i64;
    Index::open(&state.recordings.join("index.sqlite"))
        .unwrap()
        .insert(&NewRow {
            freq_hz: 146.52e6,
            channel: None,
            origin: "listed",
            mode: "nbfm",
            start_ns: started,
            audio_rate: 8000,
            wav_path: "2026/11/22/b.wav",
        })
        .unwrap();
    for path in ["/api/v1/recordings/timeline", "/api/v1/recordings"] {
        let (_, body) = get(&state, path, Some(&token), None).await;
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1, "{path}");
        assert_eq!(v["cursor"], started / 1_000_000 - SETTLE_MS, "{path}");
    }
    let (_, body) = get(
        &state,
        "/api/v1/recordings/timeline?freq_min=147e6",
        Some(&token),
        None,
    )
    .await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
    // Private like the list.
    let (st, _) = get(&state, "/api/v1/recordings/timeline", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn packets_filter_and_chart() {
    let (dir, state, _, token) = setup(Public::default());
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    let mut ids = Vec::new();
    for (t, f, text) in [
        (1_000.0, 144.39e6, "KF7HVM-9>APRS:>one"),
        (1_030.0, 144.39e6, "N7XYZ>APRS:>two"),
        (2_000.0, 144.92e6, "KF7HVM-1>APRS:>three"),
    ] {
        let p = scanner_store::index::PacketRow {
            id: 0,
            time_ns: (t * 1e9) as i64,
            freq_hz: f,
            channel: None,
            source: text.split('>').next().unwrap().into(),
            dest: "APRS".into(),
            path: String::new(),
            text: text.into(),
            frame: None,
            modem: None,
            raw: vec![0],
        };
        ids.push(ix.insert_packet(&p).unwrap());
    }
    let fetch = |path: &'static str| {
        let state = state.clone();
        let token = token.clone();
        async move {
            let (st, body) = get(&state, path, Some(&token), None).await;
            assert_eq!(st, StatusCode::OK, "{path}");
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        }
    };
    let v = fetch("/api/v1/packets?q=kf7hvm").await;
    let got: Vec<i64> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_i64().unwrap())
        .collect();
    assert_eq!(got, vec![ids[2], ids[0]]);
    let v = fetch("/api/v1/packets?freq_max=144.5e6&since=1010").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["id"], ids[1]);
    let v = fetch("/api/v1/packets/timeline?freq_max=144.5e6").await;
    assert_eq!(
        v["items"],
        serde_json::json!([
            [ids[1], 144_390_000, 1_030_000, 0.0, 1],
            [ids[0], 144_390_000, 1_000_000, 0.0, 1]
        ])
    );
    // Merged: the two 144.39 packets 30 s apart become one row.
    let v = fetch("/api/v1/packets/timeline?merge=60").await;
    assert_eq!(
        v["items"],
        serde_json::json!([
            [ids[2], 144_920_000, 2_000_000, 0.0, 1],
            [ids[1], 144_390_000, 1_000_000, 30.0, 2]
        ])
    );
    assert_eq!(v["truncated"], false);
    let (st, _) = get(&state, "/api/v1/packets/timeline", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

/// The Winlink session of `winlink.txt`, `after_ns` later, on 144.92.
fn insert_winlink(ix: &Index, after_ns: i64) {
    for line in include_str!("../../core/testdata/winlink.txt").lines() {
        let (t, hex) = line.split_once(' ').unwrap();
        let raw: Vec<u8> = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let f = scanner_core::afsk::Frame::parse(&raw).unwrap();
        ix.insert_packet(&scanner_store::index::PacketRow {
            id: 0,
            time_ns: t.parse::<i64>().unwrap() + after_ns,
            freq_hz: 144.92e6,
            channel: None,
            source: f.source.clone(),
            dest: f.dest.clone(),
            path: String::new(),
            text: f.tnc2(),
            frame: None,
            modem: None,
            raw,
        })
        .unwrap();
    }
}

#[tokio::test]
async fn everything_decoded_in_one_list() {
    let (dir, mut state, id, _) = setup(CLOSED);
    state.time_zone = jiff::tz::TimeZone::UTC;
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    const S: i64 = 1_000_000_000;
    const DAY: i64 = 86_400 * S;
    // 2026-11-22 12:00 UTC.
    let noon = 1_795_348_800 * S;
    let aprs = |t: i64, from: &str| {
        // Address field, then an unnumbered information frame.
        let call = |c: &str, last: u8| -> Vec<u8> {
            let mut b: Vec<u8> = format!("{c:<6}").bytes().map(|b| b << 1).collect();
            b.push(0x60 | last);
            b
        };
        let mut raw = [call("APRS", 0), call(from, 1)].concat();
        raw.extend(b"\x03\xf0>hello");
        ix.insert_packet(&scanner_store::index::PacketRow {
            id: 0,
            time_ns: t,
            freq_hz: 144.39e6,
            channel: None,
            source: from.into(),
            dest: "APRS".into(),
            path: String::new(),
            text: format!("{from}>APRS:>hello"),
            frame: None,
            modem: None,
            raw,
        })
        .unwrap();
    };
    // Three packets, a picture, then three more from two stations, and mail.
    for (t, from) in [
        (-300, "K7ABC"),
        (-200, "K7ABC"),
        (-100, "K7ABC"),
        (100, "K7ABC"),
        (200, "N7XYZ"),
        (300, "K7ABC"),
    ] {
        aprs(noon + t * S, from);
    }
    std::fs::write(dir.path().join("2026/11/22/a.png"), b"a picture").unwrap();
    let picture = NewData {
        kind: "picture",
        mode: Some("SSTV Robot 36"),
        start_ns: noon,
        end_ns: noon + 36 * S,
        file: Some(("2026/11/22/a.png", 9)),
        ..Default::default()
    };
    ix.queue_decode(id, 1).unwrap();
    ix.finish_decode(id, 1, Ok(&[picture]), 2).unwrap();
    insert_winlink(&ix, noon + 1000 * S);
    // And one the day before, and one long ago.
    aprs(noon - DAY, "K7ABC");
    aprs(noon - 30 * DAY, "K7ABC");

    let (_, admin, _) = account(
        &state,
        "all",
        &[
            perm::DATA_VIEW,
            perm::PACKETS_VIEW,
            perm::WINLINK_VIEW,
            perm::FT8_VIEW,
            perm::RECORDINGS_VIEW,
        ],
    );
    let (_, some, _) = account(&state, "some", &[perm::DATA_VIEW]);
    let (_, rec, _) = account(&state, "rec", &[perm::RECORDINGS_VIEW]);
    let fetch = async |who: &str, path: &str| {
        let req = Request::get(format!("/api/v1{path}"))
            .header(header::COOKIE, format!("{SESSION_COOKIE}={who}"))
            .body(Body::empty())
            .unwrap();
        send(&state, req).await
    };
    let kinds = |v: &serde_json::Value| -> Vec<(String, i64)> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| {
                (
                    x["type"].as_str().unwrap().into(),
                    x["count"].as_i64().unwrap_or(1),
                )
            })
            .collect()
    };
    let v = fetch(&admin, "/data").await.json();
    let want = |l: &[(&str, i64)]| -> Vec<(String, i64)> {
        l.iter().map(|x| (x.0.to_string(), x.1)).collect()
    };
    // The session's own packets aren't counted a second time.
    assert_eq!(
        kinds(&v),
        want(&[
            ("winlink", 1),
            ("aprs", 3),
            ("data", 1),
            ("aprs", 3),
            ("aprs", 1)
        ]),
        "{v:#}"
    );
    assert_eq!(v["items"][1]["stations"], 2);
    assert_eq!(v["items"][1]["freq_hz"], 144.39e6);
    assert_eq!(v["items"][2]["recording"], id);
    // The next page has what is older.
    let next = v["next_before"].as_str().unwrap();
    let v = fetch(&admin, &format!("/data?before={next}")).await.json();
    assert_eq!(kinds(&v), want(&[("aprs", 1)]));
    assert_eq!(v["next_before"], serde_json::Value::Null);
    // A short page ends at its last picture or session.
    let v = fetch(&admin, "/data?limit=1").await.json();
    assert_eq!(kinds(&v), want(&[("winlink", 1)]));
    let next = v["next_before"].as_str().unwrap();
    let v = fetch(&admin, &format!("/data?limit=1&before={next}"))
        .await
        .json();
    assert_eq!(kinds(&v)[..2], want(&[("aprs", 3), ("data", 1)]));
    // Search goes through all of it.
    let v = fetch(&admin, "/data?q=n7xyz").await.json();
    assert_eq!(kinds(&v), want(&[("aprs", 1)]));
    let v = fetch(&admin, "/data?q=robot").await.json();
    assert_eq!(kinds(&v), want(&[("data", 1)]));

    // Each sees their part.
    let v = fetch(&some, "/data").await.json();
    assert_eq!(kinds(&v), want(&[("data", 1)]));
    assert_eq!(
        kinds(&fetch(&some, "/data?kind=picture").await.json()).len(),
        1
    );
    let url = v["items"][0]["image_url"].as_str().unwrap();
    let r = fetch(&some, url.strip_prefix("/api/v1").unwrap()).await;
    assert_eq!((r.status, &r.body[..]), (StatusCode::OK, &b"a picture"[..]));
    assert_eq!(r.headers[header::CONTENT_TYPE], "image/png");
    let at = noon / S;
    let path = format!("/data/timeline?since={}&until={}", at - 3600, at + 3600);
    let v = fetch(&some, &path).await.json();
    assert_eq!(v["lanes"].as_array().unwrap().len(), 1);
    let v = fetch(&admin, &path).await.json();
    let lane = |k: &str| {
        v["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["kind"] == k)
            .unwrap()
    };
    let n: i64 = lane("aprs")["counts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c[1].as_i64().unwrap())
        .sum();
    assert_eq!(n, 6);
    assert_eq!(lane("picture")["spans"][0][0], noon / 1_000_000);
    assert_eq!(fetch(&some, "/data/queue").await.json()["waiting"], 0);

    // A recording says what it holds to those who may see that.
    let v = fetch(&admin, &format!("/recordings/{id}")).await.json();
    assert_eq!(v["data"]["mode"], "SSTV Robot 36");
    let v = fetch(&rec, &format!("/recordings/{id}")).await.json();
    assert!(v["data"].is_null());
}

#[tokio::test]
async fn sessions_of_data_modems() {
    let (dir, state, id, _) = setup(CLOSED);
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    const S: i64 = 1_000_000_000;
    let hex = |b: &[u8]| -> String { b.iter().map(|b| format!("{b:02x}")).collect() };
    let link = |start_ns: i64, winlink: bool, turns: serde_json::Value| NewData {
        kind: "session",
        mode: Some("VARA FM"),
        start_ns,
        end_ns: start_ns + 20 * S,
        text: Some("N0CALL W1AW"),
        detail: serde_json::json!({
            "type": "link", "from": "N0CALL", "to": "W1AW", "winlink": winlink, "turns": turns,
        }),
        ..Default::default()
    };
    let plain = serde_json::json!([
        { "at": 1.0, "from": 1, "hex": hex(b"Hi\r\n") }, { "at": 2.0, "from": 0 }
    ]);
    let mail = serde_json::json!([
        { "at": 1.0, "from": 1, "hex": hex(b"[WL2K-5.0-B2FWIHJM$]\rCMS >\r") },
        { "at": 2.0, "from": 0, "hex": hex(b"FC EM AAAABBBBCCCC 90 60 0\rF> 00\r") },
    ]);
    // A login without mail, which the list of mail leaves out.
    let login = serde_json::json!([
        { "at": 1.0, "from": 1, "hex": hex(b"[WL2K-5.0-B2FWIHJM$]\rCMS >\r") },
    ]);
    let parts = [scanner_store::data::Part {
        job: scanner_store::data::Job {
            recording: id,
            wav_path: String::new(),
            start_ns: 1000 * S,
            end_ns: 3020 * S,
            freq_hz: 144.96e6,
            audio_rate: 8000,
        },
        channel: None,
    }];
    let unknown = NewData {
        kind: "unidentified",
        start_ns: 10 * S,
        end_ns: 20 * S,
        detail: serde_json::json!({ "count": 1, "secs": 9.5, "low_hz": 500, "high_hz": 900 }),
        ..Default::default()
    };
    let found = [
        (id, unknown),
        (id, link(1000 * S, false, plain)),
        (id, link(2000 * S, true, mail)),
        (id, link(3000 * S, true, login)),
    ];
    ix.finish_session(&parts, 1, Ok((&found, &[])), 2).unwrap();

    let (_, all, _) = account(&state, "all", &[perm::DATA_VIEW, perm::WINLINK_VIEW]);
    let (_, some, _) = account(&state, "some", &[perm::DATA_VIEW]);
    let fetch = async |who: &str, path: &str| {
        let req = Request::get(format!("/api/v1{path}"))
            .header(header::COOKIE, format!("{SESSION_COOKIE}={who}"))
            .body(Body::empty())
            .unwrap();
        send(&state, req).await.json()
    };
    let types = |v: &serde_json::Value| -> Vec<String> {
        let all = v["items"].as_array().unwrap();
        all.iter()
            .map(|x| x["type"].as_str().unwrap().into())
            .collect()
    };
    let v = fetch(&all, "/data").await;
    assert_eq!(types(&v), ["data", "winlink", "data", "data"], "{v:#}");
    let u = fetch(&all, "/data?kind=unidentified").await;
    assert_eq!(u["items"][0], v["items"][3]);
    assert_eq!(u["items"][0]["detail"]["secs"], 9.5);
    assert_eq!(types(&u).len(), 1);
    assert_eq!(v["items"][1]["modem"], "VARA FM");
    assert_eq!(v["items"][1]["transfers"][0]["mid"], "AAAABBBBCCCC");
    assert!(
        v["items"][2]["detail"]["turns"].is_null(),
        "asked for apart"
    );
    let v = fetch(&all, "/winlink?modem=VARA%20FM").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    let v = fetch(&all, "/winlink?modem=packet").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 0);

    // Without the right to read mail, a session that passed some is one of
    // the others, and says nothing of what was sent.
    let v = fetch(&some, "/data?kind=session&modem=VARA").await;
    assert_eq!(types(&v).len(), 3);
    let ids: Vec<i64> = [2, 1]
        .map(|i| v["items"][i]["id"].as_i64().unwrap())
        .to_vec();
    let v = fetch(&some, &format!("/data/{}", ids[0])).await;
    assert_eq!(v["detail"]["turns"][0]["text"], "Hi\n");
    assert_eq!(v["detail"]["turns"][1]["hex"], serde_json::Value::Null);
    let v = fetch(&some, &format!("/data/{}", ids[1])).await;
    assert_eq!(v["private"], true);
    assert!(v["detail"]["turns"].is_null());
    let v = fetch(&all, &format!("/data/{}", ids[1])).await;
    assert_eq!(v["detail"]["turns"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn winlink_sessions_and_messages() {
    let (dir, state, _, token) = setup(Public::default());
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    insert_winlink(&ix, 0);
    let fetch = |path: &'static str| {
        let state = state.clone();
        let token = token.clone();
        async move {
            let (st, body) = get(&state, path, Some(&token), None).await;
            assert_eq!(st, StatusCode::OK, "{path}");
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        }
    };
    let v = fetch("/api/v1/winlink").await;
    assert_eq!(v["next_before_id"], serde_json::Value::Null);
    let s = &v["items"][0];
    assert_eq!(s["caller"], "W1AW");
    let m = &s["transfers"][0]["message"];
    assert_eq!(m["subject"], "Hello");
    assert_eq!(m["complete"], true);
    // The list has the start of the body; the message has the rest.
    assert_eq!(m["more"], true);
    assert_eq!(m["body"].as_str().unwrap().len(), 600);
    let whole = fetch("/api/v1/winlink/messages/AAAABBBBCCCC").await;
    assert!(whole["body"].as_str().unwrap().len() > 600);
    assert_eq!(whole["attachments"][0]["name"], "form.xml");
    let count = |v: serde_json::Value| v["items"].as_array().unwrap().len();
    assert_eq!(count(fetch("/api/v1/winlink?q=k1abc").await), 1);
    assert_eq!(count(fetch("/api/v1/winlink?q=nobody").await), 0);
    assert_eq!(count(fetch("/api/v1/winlink?freq_max=144.5e6").await), 0);
    assert_eq!(count(fetch("/api/v1/winlink?since=100000").await), 0);
    // Frames without text say what they are.
    let v = fetch("/api/v1/packets?limit=1000").await;
    let rows = v["items"].as_array().unwrap();
    assert_eq!(rows.last().unwrap()["frame"], "connect");
    assert_eq!(rows[0]["frame"].as_str().unwrap()[..3], *"ack");

    let path = "/api/v1/winlink/messages/AAAABBBBCCCC";
    let (st, _) = get(&state, path, None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = get(&state, "/api/v1/winlink/messages/NOPE", Some(&token), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn filters_recordings_by_dtmf() {
    let (dir, state, id, token) = setup(Public::default());
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    let count = |q: &'static str| {
        let state = state.clone();
        let token = token.clone();
        async move {
            let (st, body) = get(&state, q, Some(&token), None).await;
            assert_eq!(st, StatusCode::OK);
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            v["items"].as_array().unwrap().len()
        }
    };
    assert_eq!(count("/api/v1/recordings?dtmf=any").await, 0);
    ix.set_dtmf(id, Some("*73 1234#")).unwrap();
    assert_eq!(count("/api/v1/recordings?dtmf=any").await, 1);
    assert_eq!(count("/api/v1/recordings?dtmf=1234").await, 1);
    assert_eq!(count("/api/v1/recordings?dtmf=%2A73").await, 1);
    assert_eq!(count("/api/v1/recordings?dtmf=999").await, 0);
    assert_eq!(count("/api/v1/recordings?dtmf=").await, 1);
    let (_, body) = get(&state, "/api/v1/recordings", Some(&token), None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"][0]["dtmf"], "*73 1234#");
}

#[tokio::test]
async fn names_dmr_ids_and_finds_calls_by_callsign() {
    use scanner_store::dmr_ids::Source;
    use scanner_store::index::{Digital, DmrCall};
    let (dir, state, _, token) = setup(Public::default());
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    let add = |call_type, src, dst| {
        let id = ix
            .insert(&NewRow {
                freq_hz: 440.7125e6,
                channel: None,
                origin: "listed",
                mode: "dmr",
                start_ns: 1_795_330_500_000_000_000,
                audio_rate: 8000,
                wav_path: "d.wav",
            })
            .unwrap();
        ix.complete(id, 1, 1.0, 1.0, 20.0, 15.0, "d.wav", 14)
            .unwrap();
        let call = DmrCall {
            call_type: Some(call_type),
            src_id: Some(src),
            dst_id: Some(dst),
            ..Default::default()
        };
        ix.set_digital(id, &Digital::Dmr(call), 10).unwrap();
        id
    };
    let group = add("group", 3171501, 3187);
    let private = add("private", 3100001, 3171501);
    let fetch = |q: String| {
        let (state, token) = (state.clone(), token.clone());
        async move {
            let (st, body) = get(&state, &q, Some(&token), None).await;
            assert_eq!(st, StatusCode::OK);
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        }
    };
    // No id lists yet: just the numbers.
    let v = fetch(format!("/api/v1/recordings/{group}")).await;
    assert_eq!(v["src_id"], 3171501);
    assert!(v.get("src_user").is_none() && v.get("talkgroup").is_none());
    let v = fetch("/api/v1/recordings?callsign=kf7hvm".into()).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 0);

    let mut ids = DmrIds::open(&dir.path().join(scanner_store::dmr_ids::FILE)).unwrap();
    let users = "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n\
        3171501,KF7HVM,Masen,,Longview,Washington,United States\n";
    ids.import(Source::RadioId, users.as_bytes(), 1).unwrap();
    ids.import(Source::Pnw, "PNW 1,3187\n".as_bytes(), 1)
        .unwrap();
    ids.import(
        Source::BrandMeister,
        r#"{"3187":"Pacific NW"}"#.as_bytes(),
        1,
    )
    .unwrap();
    drop(ids);

    let v = fetch(format!("/api/v1/recordings/{group}")).await;
    assert_eq!(v["src_user"]["callsign"], "KF7HVM");
    assert_eq!(v["src_user"]["city"], "Longview");
    assert_eq!(v["talkgroup"]["name"], "PNW 1");
    assert_eq!(v["talkgroup"]["source"], "pnw");
    assert!(v.get("dst_user").is_none());
    // A private call names the called radio, and an unknown caller is
    // left out.
    let v = fetch(format!("/api/v1/recordings/{private}")).await;
    assert_eq!(v["dst_user"]["callsign"], "KF7HVM");
    assert!(v.get("src_user").is_none() && v.get("talkgroup").is_none());
    let v = fetch("/api/v1/recordings?callsign=kf7hvm".into()).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["id"], group);
    assert_eq!(v["items"][0]["talkgroup"]["name"], "PNW 1");
    let v = fetch("/api/v1/recordings/timeline?callsign=KF7HVM".into()).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn filters_recordings_by_cw() {
    let (dir, state, id, token) = setup(Public::default());
    let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
    let count = |q: &'static str| {
        let state = state.clone();
        let token = token.clone();
        async move {
            let (st, body) = get(&state, q, Some(&token), None).await;
            assert_eq!(st, StatusCode::OK);
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            v["items"].as_array().unwrap().len()
        }
    };
    assert_eq!(count("/api/v1/recordings?cw=any").await, 0);
    let tag = scanner_store::index::CwTag {
        text: "DE W7ABC/R".into(),
        wpm: Some(20.0),
        tone_hz: Some(1000.0),
    };
    ix.set_cw(id, Some(&tag)).unwrap();
    assert_eq!(count("/api/v1/recordings?cw=any").await, 1);
    assert_eq!(count("/api/v1/recordings?cw=w7abc").await, 1);
    assert_eq!(count("/api/v1/recordings?cw=K7").await, 0);
    let (_, body) = get(&state, "/api/v1/recordings", Some(&token), None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"][0]["cw"]["text"], "DE W7ABC/R");
    assert_eq!(v["items"][0]["cw"]["wpm"], 20.0);
}

#[tokio::test]
async fn lists_and_serves_audio_with_ranges() {
    let (_dir, state, id, token) = setup(Public::default());
    let token = token.as_str();
    let (st, body) = get(
        &state,
        "/api/v1/recordings?freq_min=146e6&freq_max=147e6",
        Some(token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"][0]["freq_hz"], 146.52e6);
    assert_eq!(
        v["items"][0]["audio_url"],
        format!("/api/v1/recordings/{id}/audio")
    );
    let (st, body) = get(
        &state,
        "/api/v1/recordings?freq_min=147e6",
        Some(token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 0);

    let audio = format!("/api/v1/recordings/{id}/audio");
    let (st, body) = get(&state, &audio, Some(token), None).await;
    assert_eq!(
        (st, body.as_slice()),
        (StatusCode::OK, b"RIFF0123456789".as_slice())
    );
    let (st, body) = get(&state, &audio, Some(token), Some("bytes=4-7")).await;
    assert_eq!(
        (st, body.as_slice()),
        (StatusCode::PARTIAL_CONTENT, b"0123".as_slice())
    );
    let (st, body) = get(&state, &audio, Some(token), Some("bytes=-2")).await;
    assert_eq!(
        (st, body.as_slice()),
        (StatusCode::PARTIAL_CONTENT, b"89".as_slice())
    );
    let (st, _) = get(&state, "/api/v1/recordings/999", Some(token), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn serves_the_opus_copy_by_default_and_wav_on_request() {
    let (dir, state, id, tok) = setup(Public::default());
    let token = Some(tok.as_str());
    let audio = format!("/api/v1/recordings/{id}/audio");
    // No copy yet: the default is the WAV, and asking for Opus is a 404.
    let (st, body) = get(&state, &audio, token, None).await;
    assert_eq!((st, &body[..4]), (StatusCode::OK, b"RIFF".as_slice()));
    let (st, _) = get(&state, &format!("{audio}?format=opus"), token, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    std::fs::write(dir.path().join("2026/11/22/a.opus"), b"OggS-opus").unwrap();
    Index::open(&dir.path().join("index.sqlite"))
        .unwrap()
        .set_opus(id, "2026/11/22/a.opus", 9)
        .unwrap();
    let r = send(
        &state,
        Request::get(&audio)
            .header(header::AUTHORIZATION, format!("Bearer {tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        (r.status, r.body.as_slice()),
        (StatusCode::OK, b"OggS-opus".as_slice())
    );
    assert_eq!(r.headers[header::CONTENT_TYPE], "audio/ogg; codecs=opus");
    assert_eq!(r.headers[header::CACHE_CONTROL], "private, max-age=3600");
    let (st, body) = get(&state, &format!("{audio}?format=wav"), token, None).await;
    assert_eq!((st, &body[..4]), (StatusCode::OK, b"RIFF".as_slice()));
    let (st, _) = get(&state, &format!("{audio}?format=mp3"), token, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (_, body) = get(&state, &format!("/api/v1/recordings/{id}"), token, None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["opus_path"], "2026/11/22/a.opus");
    assert_eq!(v["wav_url"], format!("{audio}?format=wav"));
}

#[test]
fn range_parsing() {
    assert_eq!(parse_range("bytes=0-0", 10), Some((0, 0)));
    assert_eq!(parse_range("bytes=5-", 10), Some((5, 9)));
    assert_eq!(parse_range("bytes=5-100", 10), Some((5, 9)));
    assert_eq!(parse_range("bytes=-3", 10), Some((7, 9)));
    assert_eq!(parse_range("bytes=10-", 10), None);
    assert_eq!(parse_range("bytes=1-2,4-5", 10), None);
    assert_eq!(parse_range("items=1-2", 10), None);
}

#[tokio::test]
async fn ui_is_served_with_security_headers_and_etags() {
    let (_dir, state, _, _) = setup(Public::default());
    for path in ui::paths() {
        let r = send(&state, Request::get(path).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert!(!r.body.is_empty());
        assert_eq!(r.headers[header::CONTENT_SECURITY_POLICY], ui::CSP);
        assert_eq!(r.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(r.headers[header::X_FRAME_OPTIONS], "DENY");
        let tag = r.headers[header::ETAG].clone();
        let again = send(
            &state,
            Request::get(path)
                .header(header::IF_NONE_MATCH, tag)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(again.status, StatusCode::NOT_MODIFIED, "{path}");
        assert!(again.body.is_empty());
    }
    let html = send(&state, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(html.headers[header::CACHE_CONTROL], "no-cache");
    let text = String::from_utf8(html.body).unwrap();
    // Every asset link carries a content version, so a deploy changes
    // the URL and no cache (browser or Cloudflare) serves the old file.
    for asset in ["/assets/app.js", "/assets/app.css", "/assets/icon.svg"] {
        let start = text
            .find(&format!("\"{asset}?v="))
            .unwrap_or_else(|| panic!("{asset} is linked with ?v="))
            + 1;
        let url = &text[start..start + text[start..].find('"').unwrap()];
        let r = send(&state, Request::get(url).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status, StatusCode::OK, "{url}");
        assert_eq!(
            r.headers[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable",
            "{url}"
        );
        // Cloudflare weakens the ETag when it compresses; still a 304.
        let weak = format!("W/{}", r.headers[header::ETAG].to_str().unwrap());
        let again = send(
            &state,
            Request::get(url)
                .header(header::IF_NONE_MATCH, weak)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(again.status, StatusCode::NOT_MODIFIED, "{url}");
        // A stale or unknown version is revalidated, never cached long.
        let stale = format!("{asset}?v=0000000000000000");
        let r = send(
            &state,
            Request::get(stale.as_str()).body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(r.headers[header::CACHE_CONTROL], "no-cache", "{stale}");
    }
    assert!(
        !text.contains("<script>"),
        "no inline script (CSP forbids it)"
    );
    // API errors carry the headers too.
    let r = send(
        &state,
        Request::get("/api/v1/recordings")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
}

#[tokio::test]
async fn egress_is_counted_by_role_and_the_budget_stops_visitors() {
    let open = Public {
        live: true,
        recordings: true,
        audio: true,
    };
    let (_dir, mut state, id, token) = setup(open);
    let eg = Arc::new(egress::Egress::new(2000, None));
    state.egress = Some(eg.clone());
    let audio = format!("/api/v1/recordings/{id}/audio");
    let (st, body) = get(&state, &audio, None, None).await;
    assert_eq!(st, StatusCode::OK);
    let anon = eg.status().anonymous_bytes;
    assert!(
        anon > body.len() as u64 && anon < body.len() as u64 + 1000,
        "{anon}"
    );
    // A made-up token is still anonymous.
    get(&state, &audio, Some("scn_made_up"), None).await;
    assert!(eg.status().anonymous_bytes > anon);
    assert_eq!(eg.status().admin_bytes, 0);
    get(&state, &audio, Some(&token), None).await;
    assert!(eg.status().admin_bytes > 0);

    // Spend the budget: visitors lose audio, the admin keeps it.
    eg.add(egress::Class::Limited, 2000);
    let (st, _) = get(&state, &audio, None, None).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    let (st, _) = get(&state, &audio, Some(&token), None).await;
    assert_eq!(st, StatusCode::OK);
    let (_, body) = get(&state, "/api/v1/auth/session", None, None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["budget"], "spent");
    assert!(v["budget_resets_ns"].as_i64().unwrap() > now_ns());
    let (_, body) = get(&state, "/api/v1/egress", Some(&token), None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["current"]["level"], "spent");
    assert_eq!(v["current"]["budget_bytes"], 2000);
}

#[tokio::test]
async fn storage_reports_usage_and_the_budget() {
    let (_dir, mut state, _, token) = setup(Public::default());
    let (st, body) = get(&state, "/api/v1/storage", Some(&token), None).await;
    assert_eq!(st, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["used_bytes"], 14);
    assert_eq!(v["oldest_ns"], 1_795_330_443_000_000_000i64);
    assert!(v["retention"].is_null());

    let ix = Index::open(&state.recordings.join("index.sqlite")).unwrap();
    let r = scanner_store::retention::Retention::new(Default::default(), &ix).unwrap();
    state.storage = Some(r.usage());
    let (_, body) = get(&state, "/api/v1/storage", Some(&token), None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["retention"]["budget_bytes"], 8_000_000_000u64);
    assert_eq!(v["retention"]["used_bytes"], 14);
    assert_eq!(v["retention"]["expired"], 0);
}

#[tokio::test]
async fn channels_and_session_report_what_the_ui_needs() {
    let (_dir, state, _, _) = setup(Public::default());
    state.channels.write().unwrap().push(ChannelInfo {
        freq_hz: 146.52e6,
        name: Some("Calling".into()),
        kind: "channel",
        mode: "nbfm".into(),
        bandwidth_hz: 16e3,
        priority: true,
        locked_out: false,
        record: true,
        transcribe: false,
        wide_audio: false,
        no_decode: false,
        pair_hz: None,
        overridden: false,
        spur: false,
        sites: Vec::new(),
    });
    let (status, body) = get(&state, "/api/v1/channels", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v[0]["name"], "Calling");
    assert_eq!(v[0]["kind"], "channel");
    assert!(v[0].get("sites").is_none(), "empty sites are left out");
    assert_eq!(v[0]["priority"], true);
    let (_, body) = get(&state, "/api/v1/auth/session", None, None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["role"], "anonymous");
    assert_eq!(
        v["permissions"],
        serde_json::json!(["channels.view", "live.view", "node.view"])
    );
    assert_eq!(v["sign_ups"], "closed");
    assert!(v["turnstile"].is_null());
}

#[tokio::test]
async fn live_socket_refuses_other_sites() {
    let (_dir, state, _, token) = setup(Public::default());
    let req = Request::get("/api/v1/live")
        .header(header::HOST, "scanner.example")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&state, req).await.status, StatusCode::FORBIDDEN);
    let req = Request::get("/api/v1/live")
        .header(header::HOST, "scanner.example")
        .header(header::ORIGIN, "https://scanner.example")
        .body(Body::empty())
        .unwrap();
    // Past the origin check, refused only as a handshake without upgrade
    // headers.
    assert_eq!(send(&state, req).await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn channel_edits_need_admin_persist_and_reach_the_scanner() {
    let (_dir, mut state, _, token) = setup(Public::default());
    state.settings = Some(Arc::new(Settings::in_memory().unwrap()));
    state.channels.write().unwrap().push(ChannelInfo {
        freq_hz: 146.52e6,
        name: Some("Calling".into()),
        kind: "channel",
        mode: "nbfm".into(),
        bandwidth_hz: 16e3,
        priority: false,
        locked_out: false,
        record: true,
        transcribe: false,
        wide_audio: false,
        no_decode: false,
        pair_hz: None,
        overridden: false,
        spur: false,
        sites: Vec::new(),
    });
    {
        let mut g = state.status.write().unwrap();
        g.sample_rate = 8e6;
        g.center_freq_hz = 146.0125e6;
    }
    // A stand-in DSP thread that applies the list to the channel list.
    let (tx, rx) = std::sync::mpsc::channel::<Control>();
    state.control = Some(tx);
    let channels = state.channels.clone();
    let applied = Arc::new(Mutex::new(Vec::new()));
    let seen = applied.clone();
    std::thread::spawn(move || {
        while let Ok(c) = rx.recv() {
            let Control::Overrides { list, done } = c else {
                panic!("only overrides are set here");
            };
            let mut g = channels.write().unwrap();
            for c in g.iter_mut() {
                let o = list.iter().find(|o| o.freq_hz as f64 == c.freq_hz);
                c.locked_out = o.and_then(|o| o.locked_out).unwrap_or(false);
                c.priority = o.and_then(|o| o.priority).unwrap_or(false);
                c.overridden = o.is_some();
            }
            seen.lock().unwrap().push(list.len());
            let _ = done.send(());
        }
    });
    let cookie = login(&state, "masen", PASSWORD).await.cookie().unwrap();
    let lock = serde_json::json!({"locked_out": true});
    let uri = "/api/v1/channels/146520000";
    let r = send(&state, json_req("PATCH", uri, lock.clone(), None, None)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(
        &state,
        json_req("PATCH", uri, lock.clone(), Some(&cookie), None),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "cookie without CSRF");
    let bearer = |method: &str, uri: &str, body: serde_json::Value| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let r = send(&state, bearer("PATCH", uri, lock.clone())).await;
    assert_eq!(r.status, StatusCode::OK);
    let v = r.json();
    assert_eq!(v["channel"]["locked_out"], true);
    assert_eq!(v["channel"]["overridden"], true);
    assert_eq!(v["override"]["updated_by"], "token:tests");
    // Priority is merged in, the lockout stays.
    let r = send(
        &state,
        bearer("PATCH", uri, serde_json::json!({"priority": true})),
    )
    .await;
    assert_eq!(r.json()["channel"]["priority"], true);
    assert_eq!(r.json()["channel"]["locked_out"], true);
    // Priority off a watched channel, lockouts outside the capture,
    // empty and unknown bodies: refused.
    for (u, body) in [
        (
            "/api/v1/channels/145212500",
            serde_json::json!({"priority": true}),
        ),
        (
            "/api/v1/channels/440000000",
            serde_json::json!({"locked_out": true}),
        ),
        (uri, serde_json::json!({})),
    ] {
        let r = send(&state, bearer("PATCH", u, body)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{u}");
    }
    let r = send(
        &state,
        bearer("PATCH", uri, serde_json::json!({"record": true})),
    )
    .await;
    assert!(r.status.is_client_error());
    // An off-grid lockout inside the capture is fine.
    let r = send(
        &state,
        bearer("PATCH", "/api/v1/channels/145212500", lock.clone()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        state.settings.as_ref().unwrap().overrides().unwrap().len(),
        2
    );
    // Reset.
    let del = "/api/v1/channels/146520000/override";
    let r = send(&state, bearer("DELETE", del, serde_json::json!(null))).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(&state, bearer("DELETE", del, serde_json::json!(null))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let c = state.channel_at(146_520_000).unwrap();
    assert!(!c.locked_out && !c.priority && !c.overridden);
    assert_eq!(*applied.lock().unwrap(), vec![1, 1, 2, 1]);
    let log = state.auth.as_ref().unwrap().recent_audit(20).unwrap();
    assert!(
        log.iter()
            .any(|e| e.action == "channel_changed" && e.detail.contains("146.5200 MHz locked out"))
    );
    assert!(log.iter().any(|e| e.action == "channel_reset"));
}

#[tokio::test]
async fn channel_edits_are_refused_without_a_settings_database() {
    let (_dir, state, _, token) = setup(Public::default());
    let req = Request::builder()
        .method("PATCH")
        .uri("/api/v1/channels/146520000")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"locked_out":true}"#))
        .unwrap();
    assert_eq!(
        send(&state, req).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

/// A stand-in for Mistral's API. Transcription answers one segment naming
/// how many transcriptions it has done; chat answers with what it was sent
/// (so a test can see the prompt).
fn fake_mistral() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = n.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let mut conn = conn.unwrap();
            let mut r = BufReader::new(conn.try_clone().unwrap());
            let (mut len, mut auth) = (0, false);
            let mut first = String::new();
            r.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                auth |= lower.starts_with("authorization: bearer k3y");
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            if first.starts_with("POST /v1/chat/completions") && auth {
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let said = v["messages"][1]["content"].as_str().unwrap();
                let reply = serde_json::json!({ "choices": [{ "message": { "content": format!("SUMMARY of {said}") } }] }).to_string();
                write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
                continue;
            }
            let k = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let ok =
                auth && String::from_utf8_lossy(&body).contains("name=\"timestamp_granularities\"");
            let reply = if ok {
                format!(
                    r#"{{"text":"over {k}","segments":[{{"text":" over {k}","start":0.5,"end":1.5}}]}}"#
                )
            } else {
                r#"{"message":"unauthorized"}"#.to_string()
            };
            let status = if ok { "200 OK" } else { "401 Unauthorized" };
            write!(
                conn,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    (url, n)
}

#[tokio::test(flavor = "multi_thread")]
async fn transcripts_are_asked_for_done_and_follow_their_qso() {
    let (_dir, mut state, first, token) = setup(Public::default());
    let settings = Arc::new(Settings::in_memory().unwrap());
    state.settings = Some(settings.clone());
    let (url, calls) = fake_mistral();
    let api = transcribe::Api {
        mistral: mistral::Mistral {
            base: url,
            key: "k3y".into(),
            timeout: std::time::Duration::from_secs(10),
        },
        model: "voxtral-test".into(),
        summary_model: "chat-test".into(),
    };
    state.transcriber = Some(
        transcribe::Transcriber::start(
            state.recordings.clone(),
            api,
            state.channels.clone(),
            Some((settings.clone(), state.time_zone.clone())),
            &state.stored,
        )
        .unwrap(),
    );
    let wait_for = |id: i64, status: &'static str| {
        let state = state.clone();
        let token = token.clone();
        async move {
            for _ in 0..100 {
                let (_, body) = get(
                    &state,
                    &format!("/api/v1/transcripts?ids={id}"),
                    Some(&token),
                    None,
                )
                .await;
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                if v["items"][0]["status"] == status {
                    return v["items"][0].clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("#{id} never {status}");
        }
    };
    let post = |body: serde_json::Value, token: Option<String>| {
        let state = state.clone();
        async move {
            let mut r = Request::post("/api/v1/transcripts")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(t) = token {
                r = r.header(header::AUTHORIZATION, format!("Bearer {t}"));
            }
            send(&state, r.body(Body::from(body.to_string())).unwrap()).await
        }
    };
    // Admin only.
    let r = post(serde_json::json!({ "ids": [first] }), None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = post(
        serde_json::json!({ "ids": [first], "follow": true }),
        Some(token.clone()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["queued"], 1);
    let t = wait_for(first, "done").await;
    assert_eq!(t["text"], "over 1");
    assert_eq!(t["segments"][0]["start"], 0.5);
    let (st, body) = get(
        &state,
        &format!("/api/v1/recordings/{first}/srt"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "1\n00:00:00,500 --> 00:00:01,500\nover 1\n\n"
    );
    // The list shows it was transcribed.
    let (_, body) = get(&state, "/api/v1/recordings", Some(&token), None).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"][0]["transcript"], "done");

    // A reply 20 s later joins the QSO and is transcribed by itself; one an
    // hour later starts another QSO and isn't.
    let ix = Index::open(&state.recordings.join("index.sqlite")).unwrap();
    let t0 = 1_795_330_443_000_000_000_i64;
    let add = |at_s: i64| {
        let id = ix
            .insert(&NewRow {
                freq_hz: 146.52e6,
                channel: None,
                origin: "listed",
                mode: "nbfm",
                start_ns: t0 + at_s * 1_000_000_000,
                audio_rate: 8000,
                wav_path: "2026/11/22/a.wav",
            })
            .unwrap();
        ix.complete(id, 0, 3.0, 3.0, 20.0, 15.0, "2026/11/22/a.wav", 14)
            .unwrap();
        id
    };
    let reply = add(20);
    state
        .stored
        .send(scanner_store::Stored::Recording(reply))
        .unwrap();
    assert_eq!(wait_for(reply, "done").await["text"], "over 2");
    let later = add(3600);
    state
        .stored
        .send(scanner_store::Stored::Recording(later))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let (_, body) = get(
        &state,
        &format!("/api/v1/transcripts?ids={later}"),
        Some(&token),
        None,
    )
    .await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);

    // A net marked for it is transcribed while it's due: the strongest copy
    // of each over.
    let due = jiff::Timestamp::from_second(t0 / 1_000_000_000 + 7200)
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::system());
    let net = scanner_store::settings::NetInfo {
        name: "Net".into(),
        is_net: true,
        when: scanner_store::nets::Schedule {
            days: 127,
            start_min: due.hour() as u16 * 60 + due.minute() as u16,
            minutes: 30,
            freqs: vec![146_520_000, 147_860_000],
            talkgroup: None,
        },
        auto_transcribe: true,
        note: String::new(),
    };
    settings.save_net(None, &net, 1, "masen").unwrap();
    let weak = ix
        .insert(&NewRow {
            freq_hz: 147.86e6,
            channel: None,
            origin: "listed",
            mode: "nbfm",
            start_ns: t0 + 7261 * 1_000_000_000,
            audio_rate: 8000,
            wav_path: "2026/11/22/a.wav",
        })
        .unwrap();
    ix.complete(weak, 0, 3.0, 3.0, 9.0, 5.0, "2026/11/22/a.wav", 14)
        .unwrap();
    let in_net = add(7261);
    let after = add(7200 + 3600);
    for id in [weak, after, in_net] {
        state
            .stored
            .send(scanner_store::Stored::Recording(id))
            .unwrap();
    }
    assert_eq!(wait_for(in_net, "done").await["text"], "over 3");
    let (_, body) = get(
        &state,
        &format!("/api/v1/transcripts?ids={weak},{after}"),
        Some(&token),
        None,
    )
    .await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 0);

    // Summarize the QSO from its overs' text: kept, and in the QSO list.
    let req = Request::post(format!("/api/v1/qsos/{first}/summary"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(
            serde_json::json!({ "ids": [reply, first] }).to_string(),
        ))
        .unwrap();
    let r = send(&state, req).await;
    assert_eq!(r.status, StatusCode::OK);
    let v = r.json();
    assert_eq!(v["overs"], 2);
    assert_eq!(v["model"], "chat-test");
    let text = v["text"].as_str().unwrap();
    assert!(
        text.starts_with(
            "SUMMARY of Heard on 146.5200 MHz (Calling), 06:54–06:54 UTC, 2 transmissions (2 transcribed)."
        ),
        "{text}"
    );
    // Oldest first, one line each.
    assert!(
        text.ends_with("[06:54:03] over 1\n[06:54:23] over 2"),
        "{text}"
    );
    let before = t0 / 1_000_000_000 + 600;
    let (_, body) = get(
        &state,
        &format!("/api/v1/qsos?before={before}&hours=1"),
        Some(&token),
        None,
    )
    .await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["items"][0]["id"], first);
    assert_eq!(v["items"][0]["summary"]["overs"], 2);

    // Without a key the API says so.
    let mut bare = state.clone();
    bare.transcriber = None;
    let req = Request::post("/api/v1/transcripts")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(
            serde_json::json!({ "ids": [first] }).to_string(),
        ))
        .unwrap();
    assert_eq!(
        send(&bare, req).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn nets_are_written_down_and_lined_up() {
    use StatusCode as S;
    let (_dir, mut state, _, token) = setup(Public::default());
    state.settings = Some(Arc::new(Settings::in_memory().unwrap()));
    // A conversation at noon, local time, on each of the last 28 days.
    let ix = Index::open(&state.recordings.join("index.sqlite")).unwrap();
    let tz = jiff::tz::TimeZone::system();
    let today = jiff::Timestamp::now().to_zoned(tz.clone()).date();
    for d in 1..=28_i64 {
        let day = today.checked_sub(jiff::Span::new().days(d)).unwrap();
        let noon = day.at(12, 0, 0, 0).to_zoned(tz.clone()).unwrap();
        let noon = noon.timestamp().as_nanosecond() as i64;
        for i in 0..20 {
            let id = ix
                .insert(&NewRow {
                    freq_hz: 146.88e6,
                    channel: Some("N7EI"),
                    origin: "repeater_output",
                    mode: "nbfm",
                    start_ns: noon + i * 45_000_000_000,
                    audio_rate: 8000,
                    wav_path: "x.wav",
                })
                .unwrap();
            ix.complete(id, 0, 30.0, 30.0, 20.0, 15.0, "x.wav", 14)
                .unwrap();
        }
    }
    let list = || async {
        let (st, body) = get(&state, "/api/v1/nets", Some(&token), None).await;
        assert_eq!(st, S::OK);
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()
    };
    let v = list().await;
    assert_eq!(v["nets"].as_array().unwrap().len(), 0);
    let found = &v["maybe"][0];
    assert_eq!(v["maybe"].as_array().unwrap().len(), 1);
    assert_eq!(found["days"], 127);
    assert_eq!(found["start_min"], 720);
    assert_eq!(found["freqs"], serde_json::json!([146_880_000]));
    assert_eq!((&found["heard"], &found["id"]), (&28.into(), &().into()));

    let call = |method: &str, uri: String, body: Option<serde_json::Value>, auth: bool| {
        let mut r = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if auth {
            r = r.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        send(&state, r.body(body).unwrap())
    };
    let mut net = serde_json::json!({ "name": "Noon net", "days": 1, "start_min": 720,
        "minutes": 30, "freqs": [146_880_000] });
    let nets = "/api/v1/nets".to_string();
    let r = call("POST", nets.clone(), Some(net.clone()), false).await;
    assert_eq!(r.status, S::UNAUTHORIZED);
    let r = call("POST", nets.clone(), Some(net.clone()), true).await;
    assert_eq!(r.status, S::OK);
    let id = r.json()["id"].as_i64().unwrap();
    net["days"] = 0.into();
    let r = call("POST", nets.clone(), Some(net.clone()), true).await;
    assert_eq!(r.status, S::BAD_REQUEST);

    // Known on Mondays now, still a question on the other days.
    let v = list().await;
    assert_eq!(v["nets"][0]["name"], "Noon net");
    assert_eq!(v["nets"][0]["heard"], 4);
    assert_eq!(v["maybe"][0]["days"], 126);

    // Its sessions, with recordings, a page at a time.
    let (_, body) = get(
        &state,
        &format!("/api/v1/nets/sessions?id={id}&limit=3"),
        Some(&token),
        None,
    )
    .await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let heard: Vec<_> = v["items"].as_array().unwrap().iter().collect();
    assert_eq!(heard.len(), 3);
    let full = heard.iter().find(|x| x["heard"] == "yes").unwrap();
    assert_eq!(full["takes"].as_array().unwrap().len(), 20);
    assert_eq!(full["takes"][0]["rec"]["channel"], "N7EI");
    assert_eq!(full["id"], full["takes"][0]["rec"]["id"]);
    let before = v["next_before"].as_f64().unwrap();
    let (_, body) = get(
        &state,
        &format!("/api/v1/nets/sessions?id={id}&before={before}"),
        Some(&token),
        None,
    )
    .await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(v["items"][0]["due_ms"].as_f64().unwrap() < before * 1000.0);
    assert!(v["next_before"].is_null());

    // Not a net after all, on any day: no longer suggested.
    net["days"] = 127.into();
    net["is_net"] = false.into();
    net["name"] = "".into();
    let r = call("PUT", format!("{nets}/{id}"), Some(net.clone()), true).await;
    assert_eq!(r.status, S::OK);
    assert_eq!(list().await["maybe"].as_array().unwrap().len(), 0);
    let r = call("PUT", format!("{nets}/99"), Some(net), true).await;
    assert_eq!(r.status, S::NOT_FOUND);
    let gone = || call("DELETE", format!("{nets}/{id}"), None, true);
    assert_eq!(gone().await.status, S::NO_CONTENT);
    assert_eq!(gone().await.status, S::NOT_FOUND);
}

#[tokio::test]
async fn nets_show_no_more_than_the_recordings_tab_and_cost_nothing_unasked() {
    let (_dir, mut state, _, _) = setup(CLOSED);
    state.settings = Some(Arc::new(Settings::in_memory().unwrap()));
    // One conversation, at the net's time yesterday.
    let ix = Index::open(&state.recordings.join("index.sqlite")).unwrap();
    let tz = state.time_zone.clone();
    let day = jiff::Timestamp::now().to_zoned(tz.clone()).date();
    let day = day.checked_sub(jiff::Span::new().days(1)).unwrap();
    let noon = day.at(12, 0, 0, 0).to_zoned(tz).unwrap().timestamp();
    for i in 0..20 {
        let id = ix
            .insert(&NewRow {
                freq_hz: 146.88e6,
                channel: Some("N7EI"),
                origin: "repeater_output",
                mode: "nbfm",
                start_ns: noon.as_nanosecond() as i64 + i * 45_000_000_000,
                audio_rate: 8000,
                wav_path: "x.wav",
            })
            .unwrap();
        ix.complete(id, 0, 30.0, 30.0, 20.0, 15.0, "x.wav", 14)
            .unwrap();
        ix.set_dtmf(id, Some("*88 123456")).unwrap();
    }
    let sessions = "/api/v1/nets/sessions?freqs=146880000&start_min=720";
    let look = async |name: &str, perms: &[&str]| {
        let (_, cookie, _) = account(&state, name, perms);
        let req = json_req("GET", sessions, serde_json::json!({}), Some(&cookie), None);
        let r = send(&state, req).await;
        assert_eq!(r.status, StatusCode::OK);
        let v = r.json();
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["heard"] == "yes")
            .unwrap()
            .clone()
    };
    let v = look("nets", &[perm::NETS_VIEW]).await;
    assert_eq!(v["overs"], 20);
    assert!(v["takes"].as_array().unwrap().is_empty() && v["id"].is_null());
    let v = look("calls", &[perm::NETS_VIEW, perm::RECORDINGS_VIEW]).await;
    assert_eq!(v["takes"].as_array().unwrap().len(), 20);
    assert!(!v.to_string().contains("123456"));
    let all = [perm::NETS_VIEW, perm::RECORDINGS_VIEW, perm::DTMF_VIEW];
    assert!(look("digits", &all).await.to_string().contains("123456"));

    // Transcribing by itself takes the permission to ask for transcripts.
    let (_, edit, edit_csrf) = account(&state, "edit", &[perm::NETS_EDIT]);
    let both = [perm::NETS_EDIT, perm::TRANSCRIPTS_REQUEST];
    let (_, pay, pay_csrf) = account(&state, "pay", &both);
    let put = async |method: &str, uri: &str, v: &serde_json::Value, pays: bool| {
        let (cookie, csrf) = if pays {
            (&pay, &pay_csrf)
        } else {
            (&edit, &edit_csrf)
        };
        send(
            &state,
            json_req(method, uri, v.clone(), Some(cookie), Some(csrf)),
        )
        .await
    };
    let nets = "/api/v1/nets";
    let mut net = serde_json::json!({ "name": "Noon net", "days": 127, "start_min": 720,
        "minutes": 30, "freqs": [146_880_000], "auto_transcribe": true });
    assert_eq!(
        put("POST", nets, &net, false).await.status,
        StatusCode::FORBIDDEN
    );
    let r = put("POST", nets, &net, true).await;
    assert_eq!(r.status, StatusCode::OK);
    let one = format!("{nets}/{}", r.json()["id"]);
    net["name"] = "Lunch net".into();
    assert_eq!(put("PUT", &one, &net, false).await.status, StatusCode::OK);
    net["minutes"] = 300.into();
    assert_eq!(
        put("PUT", &one, &net, false).await.status,
        StatusCode::FORBIDDEN
    );
    net["auto_transcribe"] = false.into();
    assert_eq!(put("PUT", &one, &net, false).await.status, StatusCode::OK);
    net["auto_transcribe"] = true.into();
    assert_eq!(
        put("PUT", &one, &net, false).await.status,
        StatusCode::FORBIDDEN
    );
}

/// An account with exactly `perms` (visitors have none); its session's
/// cookie and CSRF token.
fn account(state: &AppState, name: &str, perms: &[&str]) -> (i64, String, String) {
    let auth = state.auth.as_ref().unwrap();
    let id = auth.create_user(name, PASSWORD, &[], now_ns()).unwrap();
    auth.edit_user(
        id,
        &accounts::UserEdit {
            permissions: Some(perms.iter().map(|p| p.to_string()).collect()),
            ..Default::default()
        },
    )
    .unwrap();
    let s = auth.create_session(id, now_ns()).unwrap();
    (id, s.secret, s.csrf)
}

const CLOSED: Public = Public {
    live: false,
    recordings: false,
    audio: false,
};

fn a_node(commands: &str) -> Arc<node::Node> {
    let file = node::file::NodeFile::of(commands).unwrap();
    Arc::new(node::Node::new(file, None))
}

/// Every route that isn't open to all, with the permissions of which any
/// one lets a caller in, and none of the others do. A new route must be
/// added here.
#[tokio::test]
async fn each_route_needs_its_permission_and_no_other_will_do() {
    let (_dir, mut state, _, _) = setup(CLOSED);
    // Without the number it takes, it is refused and nothing runs.
    let commands =
        r#"command = [{id = "say", label = "Say", arg = "Number", run = ["/bin/false", "{N}"]}]"#;
    state.nodes = vec![a_node(commands)];
    state.settings = Some(Arc::new(Settings::in_memory().unwrap()));
    state.band = Some(Arc::new(a_band()));
    let label = &[perm::CHANNELS_LABEL, perm::CHANNELS_EDIT][..];
    let names = &[
        perm::CHANNELS_VIEW,
        perm::LIVE_VIEW,
        perm::RECORDINGS_VIEW,
        perm::NETS_VIEW,
        perm::PACKETS_VIEW,
        perm::FT8_VIEW,
        perm::DATA_VIEW,
    ][..];
    let socket = &[
        perm::LIVE_VIEW,
        perm::RECORDINGS_VIEW,
        perm::PACKETS_VIEW,
        perm::FT8_VIEW,
        perm::DATA_VIEW,
    ][..];
    let data = &[
        perm::DATA_VIEW,
        perm::PACKETS_VIEW,
        perm::WINLINK_VIEW,
        perm::FT8_VIEW,
    ][..];
    // Recording 99 doesn't exist, so nothing here changes anything.
    let routes: &[(&str, &str, &[&str])] = &[
        ("GET", "/status", &[perm::LIVE_VIEW]),
        ("GET", "/channels", names),
        ("GET", "/live", socket),
        ("GET", "/audio", &[perm::LIVE_LISTEN]),
        ("GET", "/recordings", &[perm::RECORDINGS_VIEW]),
        ("GET", "/recordings/timeline", &[perm::RECORDINGS_VIEW]),
        ("GET", "/recordings/99", &[perm::RECORDINGS_VIEW]),
        ("GET", "/qsos", &[perm::RECORDINGS_VIEW]),
        ("GET", "/nets", &[perm::NETS_VIEW]),
        ("GET", "/nets/sessions?id=99", &[perm::NETS_VIEW]),
        ("POST", "/nets", &[perm::NETS_EDIT]),
        ("PUT", "/nets/99", &[perm::NETS_EDIT]),
        ("DELETE", "/nets/99", &[perm::NETS_EDIT]),
        ("GET", "/recordings/99/audio", &[perm::RECORDINGS_PLAY]),
        ("PATCH", "/recordings/99", &[perm::RECORDINGS_STAR]),
        ("DELETE", "/recordings/99", &[perm::RECORDINGS_DELETE]),
        ("GET", "/transcripts?ids=1", &[perm::TRANSCRIPTS_VIEW]),
        ("GET", "/recordings/99/srt", &[perm::TRANSCRIPTS_VIEW]),
        ("POST", "/transcripts", &[perm::TRANSCRIPTS_REQUEST]),
        ("POST", "/qsos/99/summary", &[perm::SUMMARIES_REQUEST]),
        ("GET", "/data", data),
        ("GET", "/data/timeline", data),
        ("GET", "/data/queue", &[perm::DATA_VIEW]),
        ("GET", "/data/99", &[perm::DATA_VIEW]),
        ("GET", "/data/99/image", &[perm::DATA_VIEW]),
        ("GET", "/packets", &[perm::PACKETS_VIEW]),
        ("GET", "/packets/timeline", &[perm::PACKETS_VIEW]),
        ("GET", "/winlink", &[perm::WINLINK_VIEW]),
        ("GET", "/winlink/messages/x", &[perm::WINLINK_VIEW]),
        ("GET", "/ft8", &[perm::FT8_VIEW]),
        ("PATCH", "/channels/1", &[perm::CHANNELS_EDIT]),
        ("DELETE", "/channels/1/override", &[perm::CHANNELS_EDIT]),
        ("GET", "/channels/entries", &[perm::CHANNELS_VIEW]),
        ("POST", "/channels/entries", label),
        ("PUT", "/channels/entries/99", label),
        ("DELETE", "/channels/entries/99", &[perm::CHANNELS_EDIT]),
        ("GET", "/channels/history", label),
        ("POST", "/channels/history/99/undo", label),
        ("GET", "/channels/comments?freqs=1", &[perm::CHANNELS_VIEW]),
        ("POST", "/channels/comments", &[perm::CHANNELS_COMMENT]),
        (
            "DELETE",
            "/channels/comments/99",
            &[perm::CHANNELS_COMMENT, perm::CHANNELS_EDIT],
        ),
        ("GET", "/channels/export", &[perm::CHANNELS_VIEW]),
        ("POST", "/channels/import?mode=add", &[perm::CHANNELS_EDIT]),
        ("GET", "/node", &[perm::NODE_VIEW]),
        ("POST", "/node/commands/say", &["node.run.say"]),
        ("GET", "/auth/codes", &[perm::NODE_CODES]),
        ("POST", "/auth/codes", &[perm::NODE_CODES]),
        ("PUT", "/auth/codes", &[perm::NODE_CODES]),
        ("DELETE", "/auth/codes", &[perm::NODE_CODES]),
        ("POST", "/auth/codes/backup", &[perm::NODE_CODES]),
        ("DELETE", "/admin/users/9999/codes", &[perm::ADMIN_USERS]),
        ("GET", "/storage", &[perm::ADMIN_STORAGE]),
        ("GET", "/egress", &[perm::ADMIN_TRAFFIC]),
        (
            "GET",
            "/auth/tokens",
            &[perm::ACCOUNT_TOKENS, perm::ADMIN_TOKENS],
        ),
        ("POST", "/auth/tokens", &[perm::ACCOUNT_TOKENS]),
        (
            "DELETE",
            "/auth/tokens/99",
            &[perm::ACCOUNT_TOKENS, perm::ADMIN_TOKENS],
        ),
        ("GET", "/admin/access", &[perm::ADMIN_USERS]),
        ("POST", "/admin/users", &[perm::ADMIN_USERS]),
        ("PATCH", "/admin/users/9999", &[perm::ADMIN_USERS]),
        ("DELETE", "/admin/users/9999", &[perm::ADMIN_USERS]),
        ("PUT", "/admin/users/9999/password", &[perm::ADMIN_USERS]),
        ("POST", "/admin/groups", &[perm::ADMIN_USERS]),
        ("PATCH", "/admin/groups/nope", &[perm::ADMIN_USERS]),
        ("DELETE", "/admin/groups/nope", &[perm::ADMIN_USERS]),
        ("PUT", "/admin/registration", &[perm::ADMIN_USERS]),
        ("GET", "/admin/acl", &[perm::ADMIN_USERS]),
        ("GET", "/admin/audit", &[perm::ADMIN_AUDIT]),
    ];
    let body = |method: &str, route: &str| match route {
        "/auth/codes" if method == "PUT" => serde_json::json!({"code": "000000"}),
        "/auth/codes" | "/auth/codes/backup" => serde_json::json!({"password": "wrong"}),
        "/recordings/99" => serde_json::json!({"starred": true}),
        "/channels/entries/99" => serde_json::json!({"entry": {"kind": "channel",
            "freq": "146.52 MHz", "name": "x"}, "version": "0"}),
        "/channels/comments" => serde_json::json!({"freq_hz": 1, "text": ""}),
        "/transcripts" | "/qsos/99/summary" => serde_json::json!({"ids": [99]}),
        "/auth/tokens" => serde_json::json!({"name": "t"}),
        "/admin/users" => serde_json::json!({"username": "x", "password": "short"}),
        "/admin/users/9999/password" => serde_json::json!({"password": "short"}),
        "/admin/groups" => serde_json::json!({"name": "NOT VALID"}),
        "/admin/registration" => serde_json::json!({"mode": "closed", "groups": ["nope"]}),
        // Read before the permission is checked, so it must be a net; on no
        // day of the week, so it isn't saved.
        "/nets" | "/nets/99" => serde_json::json!({"name": "x", "days": 0, "start_min": 0,
            "minutes": 30, "freqs": [1]}),
        _ => serde_json::json!({}),
    };
    let catalog = state.catalog(Vec::new());
    let every: Vec<&str> = catalog.iter().map(|p| p.key.as_str()).collect();
    for (method, route, any) in routes {
        let uri = format!("/api/v1{route}");
        let r = send(
            &state,
            json_req(method, &uri, body(method, route), None, None),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{method} {route}");
        // With only the ones that open it, one at a time; then with all
        // the others together.
        let others: Vec<&str> = every.iter().copied().filter(|p| !any.contains(p)).collect();
        let tries = any
            .iter()
            .map(|p| (vec![*p], true))
            .chain([(others, false)]);
        for (i, (perms, open)) in tries.enumerate() {
            let name = format!("{}{i}", route.replace(['/', '?', '='], "-")) + method;
            let (_, cookie, csrf) = account(&state, &name, &perms);
            let send_as = |csrf: Option<&str>| {
                send(
                    &state,
                    json_req(method, &uri, body(method, route), Some(&cookie), csrf),
                )
            };
            let r = send_as(Some(&csrf)).await;
            let refused = r.status == StatusCode::FORBIDDEN;
            assert_eq!(refused, !open, "{method} {route} {perms:?}: {}", r.status);
            if open && *method != "GET" {
                let r = send_as(None).await;
                assert_eq!(r.status, StatusCode::FORBIDDEN, "{method} {route} no CSRF");
            }
        }
    }
}

#[tokio::test]
async fn conversations_need_both_the_nets_and_the_recordings() {
    let (_dir, state, ..) = setup(CLOSED);
    let uri = "/api/v1/nets/conversations?since=0&until=3600";
    let both = [perm::NETS_VIEW, perm::RECORDINGS_VIEW];
    for (i, (perms, want)) in [
        (&both[..1], StatusCode::FORBIDDEN),
        (&both[1..], StatusCode::FORBIDDEN),
        (&both[..], StatusCode::OK),
    ]
    .into_iter()
    .enumerate()
    {
        let (_, cookie, _) = account(&state, &format!("u{i}"), perms);
        assert_eq!(get_with_cookie(&state, uri, &cookie).await, want);
    }
}

#[tokio::test]
async fn tones_digits_and_transcripts_are_hidden_without_their_permission() {
    let (_dir, state, id, _) = setup(CLOSED);
    let ix = Index::open(&state.recordings.join("index.sqlite")).unwrap();
    ix.set_dtmf(id, Some("*88 123456")).unwrap();
    ix.request_transcripts(&[id], false, now_ns()).unwrap();
    let (_, plain, _) = account(&state, "plain", &[perm::RECORDINGS_VIEW]);
    let (_, full, _) = account(
        &state,
        "full",
        &[
            perm::RECORDINGS_VIEW,
            perm::TONES_VIEW,
            perm::DTMF_VIEW,
            perm::TRANSCRIPTS_VIEW,
        ],
    );
    let fetch = async |uri: String, cookie: &str| {
        send(
            &state,
            json_req("GET", &uri, serde_json::json!({}), Some(cookie), None),
        )
        .await
    };
    let one = format!("/api/v1/recordings/{id}");
    let r = fetch(one.clone(), &full).await.json();
    assert_eq!(
        (&r["dtmf"], &r["transcript"]),
        (&"*88 123456".into(), &"pending".into())
    );
    for uri in [
        one,
        "/api/v1/recordings".into(),
        "/api/v1/qsos?orphans=true&hours=168".into(),
    ] {
        let r = fetch(uri.clone(), &plain).await;
        assert_eq!(r.status, StatusCode::OK);
        let text = String::from_utf8(r.body).unwrap();
        assert!(
            !text.contains("123456") && !text.contains("pending"),
            "{uri}: {text}"
        );
    }
    // Nor can a filter be used to guess them.
    for list in ["recordings", "recordings/timeline", "qsos"] {
        for filter in ["dtmf=88", "dtmf=any", "tone=100.0"] {
            let uri = format!("/api/v1/{list}?{filter}");
            assert_eq!(
                fetch(uri.clone(), &plain).await.status,
                StatusCode::FORBIDDEN
            );
            assert_eq!(fetch(uri, &full).await.status, StatusCode::OK);
        }
        let uri = format!("/api/v1/{list}?dtmf=&tone=");
        assert_eq!(fetch(uri, &plain).await.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn a_helper_cannot_hand_out_more_than_they_have() {
    let (_dir, state, _, _) = setup(CLOSED);
    let auth = state.auth.clone().unwrap();
    let masen = auth.user_named("masen").unwrap().id;
    let (me, cookie, csrf) = account(
        &state,
        "helper",
        &[perm::ADMIN_USERS, perm::RECORDINGS_VIEW],
    );
    let (sam, _, _) = account(&state, "sam", &[]);
    auth.create_group(
        "listeners",
        &accounts::GroupEdit {
            permissions: Some(vec![perm::RECORDINGS_VIEW.into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let call = async |method: &str, uri: String, body: serde_json::Value| {
        send(
            &state,
            json_req(
                method,
                &format!("/api/v1/admin/{uri}"),
                body,
                Some(&cookie),
                Some(&csrf),
            ),
        )
        .await
        .status
    };
    use serde_json::json;
    let no = StatusCode::FORBIDDEN;
    for (method, uri, body) in [
        (
            "PATCH",
            format!("users/{me}"),
            json!({"groups": ["admins"]}),
        ),
        (
            "PATCH",
            format!("users/{me}"),
            json!({"permissions": ["admin.users", "recordings.view", "channels.edit"]}),
        ),
        (
            "PATCH",
            format!("users/{sam}"),
            json!({"groups": ["members"]}),
        ),
        (
            "PATCH",
            format!("users/{masen}"),
            json!({"status": "disabled"}),
        ),
        (
            "PUT",
            format!("users/{masen}/password"),
            json!({"password": "a brand new password"}),
        ),
        ("DELETE", format!("users/{masen}"), json!({})),
        (
            "POST",
            "users".into(),
            json!({"username": "x", "password": PASSWORD, "groups": ["admins"]}),
        ),
        (
            "PATCH",
            "groups/listeners".into(),
            json!({"permissions": ["channels.edit"]}),
        ),
        (
            "PATCH",
            "groups/anonymous".into(),
            json!({"permissions": ["live.view"]}),
        ),
        (
            "POST",
            "groups".into(),
            json!({"name": "x", "permissions": ["channels.edit"]}),
        ),
        ("DELETE", "groups/members".into(), json!({})),
        (
            "PUT",
            "registration".into(),
            json!({"mode": "open", "groups": ["members"]}),
        ),
        ("POST", "acl".into(), json!({})),
    ] {
        assert_eq!(
            call(method, uri.clone(), body.clone()).await,
            no,
            "{method} {uri} {body}"
        );
    }
    let ok = StatusCode::OK;
    let done = StatusCode::NO_CONTENT;
    assert_eq!(
        call(
            "PATCH",
            format!("users/{sam}"),
            json!({"groups": ["listeners"]})
        )
        .await,
        ok
    );
    assert_eq!(
        call(
            "PATCH",
            "groups/anonymous".into(),
            json!({"permissions": ["recordings.view"]})
        )
        .await,
        done
    );
    assert_eq!(
        call(
            "PUT",
            "registration".into(),
            json!({"mode": "approval", "groups": ["listeners"]})
        )
        .await,
        done
    );
    // Visitors have it at once.
    assert_eq!(get(&state, "/api/v1/recordings", None, None).await.0, ok);
    assert_eq!(
        call("DELETE", format!("users/{sam}"), json!({})).await,
        done
    );
    // What was done is in the log.
    let log = auth.recent_audit(20).unwrap();
    assert!(
        log.iter()
            .any(|e| e.actor == "helper" && e.detail == "anonymous: +recordings.view")
    );
}

#[tokio::test]
async fn sign_up_waits_for_approval_then_logs_in() {
    let (_dir, mut state, _, _) = setup(Public::default());
    state.client_ip_header = Some(header::HeaderName::from_static("cf-connecting-ip"));
    let auth = state.auth.clone().unwrap();
    // Everyone comes through the tunnel, so from loopback.
    let up = async |name: &str, pw: &str, ip: &str| {
        let mut req = json_req(
            "POST",
            "/api/v1/auth/register",
            serde_json::json!({"username": name, "password": pw, "callsign": "w7abc", "note": "hi"}),
            None,
            None,
        );
        req.headers_mut()
            .insert("cf-connecting-ip", ip.parse().unwrap());
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:9".parse::<std::net::SocketAddr>().unwrap(),
        ));
        send(&state, req).await
    };
    let r = up("sam", PASSWORD, "192.0.2.1").await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "closed until an admin opens it"
    );
    let mut reg = accounts::Registration {
        mode: accounts::SignUps::Approval,
        ..Default::default()
    };
    auth.set_registration(&reg).unwrap();
    let r = up("sam", PASSWORD, "192.0.2.1").await;
    assert_eq!((r.status, r.cookie()), (StatusCode::ACCEPTED, None));
    let r = login(&state, "sam", PASSWORD).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.json()["error"].as_str().unwrap().contains("waiting"));
    assert_eq!(
        login(&state, "sam", "wrong password").await.status,
        StatusCode::UNAUTHORIZED
    );
    let id = auth.user_named("sam").unwrap().id;
    auth.edit_user(
        id,
        &accounts::UserEdit {
            status: Some(accounts::Status::Active),
            ..Default::default()
        },
    )
    .unwrap();
    let r = login(&state, "Sam", PASSWORD).await;
    assert_eq!(r.status, StatusCode::OK, "the name's case doesn't matter");
    let me = r.json();
    assert_eq!(
        (&me["role"], &me["username"]),
        (&"user".into(), &"sam".into())
    );
    assert!(
        me["permissions"]
            .as_array()
            .unwrap()
            .contains(&"recordings.play".into())
    );

    // Three a day from one network; mistakes don't count, and another
    // network isn't affected. An IPv6 network is its /64.
    reg.mode = accounts::SignUps::Open;
    auth.set_registration(&reg).unwrap();
    assert_eq!(
        up("a1", "short", "2001:db8::1").await.status,
        StatusCode::BAD_REQUEST
    );
    for n in ["a1", "a2", "a3"] {
        let r = up(n, PASSWORD, "2001:db8::1").await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.cookie().is_some(), "logged in at once");
    }
    assert_eq!(
        up("a4", PASSWORD, "2001:db8::2").await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        up("a4", PASSWORD, "2001:db8:0:1::2").await.status,
        StatusCode::OK
    );
}

/// A stand-in for Turnstile's siteverify: `good` passes, `down` is an
/// internal error, anything else is a bad token. Counts the questions.
fn fake_turnstile() -> (turnstile::Turnstile, Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let t = turnstile::Turnstile {
        site_key: "s1te".into(),
        secret: "s3cret".into(),
        verify_url: format!("http://{}/siteverify", l.local_addr().unwrap()),
    };
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = n.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let mut conn = conn.unwrap();
            let mut r = BufReader::new(conn.try_clone().unwrap());
            let mut len = 0;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["secret"], "s3cret");
            let reply = match v["response"].as_str().unwrap() {
                "good" => r#"{"success":true,"error-codes":[]}"#,
                "down" => r#"{"success":false,"error-codes":["internal-error"]}"#,
                _ => r#"{"success":false,"error-codes":["invalid-input-response"]}"#,
            };
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    (t, n)
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_up_needs_a_turnstile_token_where_set_up() {
    let (_dir, mut state, _, _) = setup(Public::default());
    let auth = state.auth.clone().unwrap();
    let (t, asked) = fake_turnstile();
    let asked = || asked.load(std::sync::atomic::Ordering::SeqCst);
    state.turnstile = Some(Arc::new(t.clone()));
    let up = async |state: &AppState, name: &str, token: Option<&str>| {
        let mut body = serde_json::json!({"username": name, "password": PASSWORD});
        if let Some(t) = token {
            body["turnstile"] = t.into();
        }
        send(
            state,
            json_req("POST", "/api/v1/auth/register", body, None, None),
        )
        .await
    };
    let r = up(&state, "sam", Some("good")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(asked(), 0, "sign-ups are closed, so Cloudflare isn't asked");
    auth.set_registration(&accounts::Registration {
        mode: accounts::SignUps::Open,
        ..Default::default()
    })
    .unwrap();

    // More refusals than one network may have accounts: they don't count.
    let long = "x".repeat(2049);
    for token in [None, Some(""), Some(long.as_str())] {
        let r = up(&state, "sam", token).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(asked(), 0);
    let r = up(&state, "sam", Some("bad")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("person"));
    let r = up(&state, "sam", Some("down")).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(asked(), 2);
    let mut away = state.clone();
    away.turnstile = Some(Arc::new(turnstile::Turnstile {
        verify_url: "http://127.0.0.1:1/".into(),
        ..t
    }));
    let r = up(&away, "sam", Some("good")).await;
    assert_eq!(
        r.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "nobody gets in while Cloudflare is out of reach"
    );
    assert!(auth.user_named("sam").is_err());

    assert_eq!(up(&state, "sam", Some("good")).await.status, StatusCode::OK);
    // The page gets the public key, never the secret, and may load the widget.
    let r = send(
        &state,
        Request::get("/api/v1/auth/session")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.json()["turnstile"], "s1te");
    assert!(!String::from_utf8_lossy(&r.body).contains("s3cret"));
    let csp = r.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    let theirs = "https://challenges.cloudflare.com";
    assert!(csp.contains(&format!("script-src 'self' {theirs}; frame-src {theirs};")));
    // Logging in doesn't need it.
    assert_eq!(login(&state, "sam", PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn client_address_header_is_believed_only_from_this_machine() {
    let (_dir, mut state, _, _) = setup(CLOSED);
    let of = async |state: &AppState, peer: &str, told: &str| {
        let mut req = Request::get("/")
            .header("cf-connecting-ip", told)
            .body(())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            peer.parse::<std::net::SocketAddr>().unwrap(),
        ));
        let (mut parts, _) = req.into_parts();
        Client::from_request_parts(&mut parts, state)
            .await
            .unwrap()
            .0
    };
    assert_eq!(of(&state, "127.0.0.1:9", "192.0.2.1").await, "127.0.0.1");
    state.client_ip_header = Some(header::HeaderName::from_static("cf-connecting-ip"));
    assert_eq!(of(&state, "127.0.0.1:9", "192.0.2.1").await, "192.0.2.1");
    assert_eq!(of(&state, "127.0.0.1:9", "nonsense").await, "127.0.0.1");
    assert_eq!(
        of(&state, "198.51.100.7:9", "192.0.2.1").await,
        "198.51.100.7"
    );
}

#[tokio::test]
async fn tokens_do_what_their_owner_may_or_less() {
    let (_dir, state, _, _) = setup(CLOSED);
    let auth = state.auth.clone().unwrap();
    let (id, cookie, csrf) = account(
        &state,
        "sam",
        &[
            perm::ACCOUNT_TOKENS,
            perm::RECORDINGS_VIEW,
            perm::PACKETS_VIEW,
        ],
    );
    let make = async |body: serde_json::Value| {
        send(
            &state,
            json_req(
                "POST",
                "/api/v1/auth/tokens",
                body,
                Some(&cookie),
                Some(&csrf),
            ),
        )
        .await
    };
    let r = make(serde_json::json!({"name": "all"})).await.json();
    let all = r["token"].as_str().unwrap().to_string();
    let r = make(serde_json::json!({"name": "some", "scope": ["packets.view"]}))
        .await
        .json();
    let some = r["token"].as_str().unwrap().to_string();
    let r = make(serde_json::json!({"name": "more", "scope": ["channels.edit"]})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let code = async |uri: &str, t: &str| get(&state, uri, Some(t), None).await.0;
    assert_eq!(code("/api/v1/recordings", &all).await, StatusCode::OK);
    assert_eq!(code("/api/v1/storage", &all).await, StatusCode::FORBIDDEN);
    assert_eq!(code("/api/v1/packets", &some).await, StatusCode::OK);
    assert_eq!(
        code("/api/v1/recordings", &some).await,
        StatusCode::FORBIDDEN
    );
    // Sam sees two tokens, not the scanner's own; and can't revoke that.
    let (_, body) = get(&state, "/api/v1/auth/tokens", Some(&all), None).await;
    let mine: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(mine.as_array().unwrap().len(), 2);
    let r = send(
        &state,
        json_req(
            "DELETE",
            "/api/v1/auth/tokens/1",
            serde_json::json!({}),
            Some(&cookie),
            Some(&csrf),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // The owner loses a permission: so does the token.
    auth.edit_user(
        id,
        &accounts::UserEdit {
            permissions: Some(vec![]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(code("/api/v1/packets", &some).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn access_file_over_the_web() {
    let (_dir, state, _, token) = setup(CLOSED);
    let (_, text) = get(&state, "/api/v1/admin/acl", Some(&token), None).await;
    let text = String::from_utf8(text).unwrap();
    assert!(
        text.contains("[groups.members]") && !text.contains("argon2"),
        "{text}"
    );
    let post = async |uri: &str, text: String| {
        let req = Request::post(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(text))
            .unwrap();
        send(&state, req).await
    };
    let edited = format!("{text}\n[groups.ops]\npermissions = [\"channels.edit\"]\n");
    let auth = state.auth.clone().unwrap();
    for (uri, groups) in [
        ("/api/v1/admin/acl?dry_run=true", 4),
        ("/api/v1/admin/acl", 5),
    ] {
        let r = post(uri, edited.clone()).await;
        assert_eq!(
            r.json()["changes"],
            serde_json::json!(["new group ops: +channels.edit"])
        );
        assert_eq!(auth.groups().unwrap().len(), groups);
    }
    let r = post("/api/v1/admin/acl", "version = 1\nnope = 2".into()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn node_commands_need_their_own_permission() {
    let (dir, mut state, _, _) = setup(Public::default());
    let out = dir.path().join("said");
    let toml = format!(
        r#"
        [[command]]
        id = "say"
        label = "Say"
        group = "Announce"
        arg = "Number"
        run = ["/bin/sh", "-c", "echo {{N}} >> {0}"]
        [[command]]
        id = "fail"
        label = "Fail"
        run = ["/bin/false"]
        [[command]]
        id = "patch"
        label = "Patch"
        dtmf = "6X"
        arg = "Speed dial"
        choices = ["/bin/sh", "-c", "echo '1 Weather line'; echo '22 no'; echo 3"]
        dialplan = "patch {{N}}"
        "#,
        out.display()
    );
    state.nodes = vec![a_node(&toml)];
    let auth = state.auth.clone().unwrap();
    let edit = accounts::GroupEdit {
        permissions: Some(vec!["node.run.say".into()]),
        ..Default::default()
    };
    auth.edit_group("anonymous", &edit).unwrap();
    let id = auth.create_user("sam", PASSWORD, &[], 1).unwrap();

    let give = |who: Option<(String, String)>, id: &str, body: serde_json::Value| {
        let (cookie, csrf) = who.unzip();
        json_req(
            "POST",
            &format!("/api/v1/node/commands/{id}"),
            body,
            cookie.as_deref(),
            csrf.as_deref(),
        )
    };
    let n = |n: &str| serde_json::json!({ "arg": n });
    // Visitors can't key the radio, even if someone ticks the box for them.
    let r = send(&state, give(None, "say", n("5"))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let r = login(&state, "sam", PASSWORD).await;
    let csrf = r.json()["csrf_token"].as_str().unwrap().to_string();
    let sam = Some((r.cookie().unwrap(), csrf));
    let no_csrf = sam.clone().map(|(c, _)| (c, String::new()));
    let r = send(&state, give(no_csrf, "say", n("5"))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    for (cmd, arg, want) in [
        ("say", "12", StatusCode::OK),
        ("say", "1;2", StatusCode::BAD_REQUEST),
        ("say", "", StatusCode::BAD_REQUEST),
        ("fail", "", StatusCode::FORBIDDEN),
        ("nothing", "", StatusCode::FORBIDDEN),
    ] {
        let r = send(&state, give(sam.clone(), cmd, n(arg))).await;
        assert_eq!(r.status, want, "{cmd} {arg}");
    }
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "12\n");

    // They see the ones they may give, and the Admin page all of them.
    let list = |cookie: String| {
        let req = Request::get("/api/v1/node/commands")
            .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
            .body(Body::empty())
            .unwrap();
        send(&state, req)
    };
    let mine = list(sam.clone().unwrap().0).await.json();
    assert_eq!(mine.as_array().unwrap().len(), 1);
    assert_eq!(mine[0]["group"], "Announce");
    auth.edit_user(
        id,
        &accounts::UserEdit {
            groups: Some(vec!["admins".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let all = list(sam.clone().unwrap().0).await.json();
    assert_eq!(all.as_array().unwrap().len(), 3);
    assert_eq!(all[0]["choices"], serde_json::Value::Null);
    assert_eq!(
        all[2]["choices"],
        serde_json::json!([["1", "Weather line"]])
    );
    let r = send(&state, give(sam.clone(), "fail", n(""))).await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    let r = send(&state, give(sam, "patch", n("1"))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        state
            .catalog(Vec::new())
            .iter()
            .any(|p| p.key == "node.run.patch")
    );
}

#[tokio::test]
async fn a_command_goes_to_the_node_it_is_for() {
    let (dir, mut state, _, token) = setup(Public::default());
    let out = dir.path().join("said");
    let node = |n: &str, own: &str| {
        let text = format!(
            r#"
            number = "{n}"
            [[command]]
            id = "say"
            label = "Say"
            run = ["/bin/sh", "-c", "echo {{node}} >> {0}"]
            {own}
            "#,
            out.display()
        );
        Arc::new(node::Node::new(
            node::file::NodeFile::parse_alone(&text).unwrap(),
            None,
        ))
    };
    let own = "[[command]]\nid = \"own\"\nlabel = \"Own\"\nrun = [\"/bin/sh\", \"-c\", \":\"]";
    state.nodes = vec![node("2000", ""), node("2001", own)];
    let ask = |method: &str, path: &str| {
        Request::builder()
            .method(method)
            .uri(format!("/api/v1/node/commands{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };
    for (path, want) in [
        ("/say", StatusCode::OK),
        ("/say?node=2001", StatusCode::OK),
        ("/own?node=2001", StatusCode::OK),
        ("/own", StatusCode::NOT_FOUND),
        ("/say?node=2002", StatusCode::NOT_FOUND),
    ] {
        assert_eq!(send(&state, ask("POST", path)).await.status, want, "{path}");
    }
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "2000\n2001\n");
    let list = send(&state, ask("GET", "?node=2001")).await.json();
    assert_eq!(list.as_array().unwrap().len(), 2);
    // One box to tick for a command both have.
    let keys: Vec<String> = state
        .catalog(Vec::new())
        .into_iter()
        .map(|p| p.key)
        .collect();
    assert_eq!(keys.iter().filter(|k| *k == "node.run.say").count(), 1);
}

#[tokio::test]
async fn codes_are_set_up_with_the_password_and_a_right_code() {
    let (_dir, mut state, _, token) = setup(Public::default());
    state.nodes = vec![Arc::new(node::Node::new(
        node::file::NodeFile::shipped(),
        None,
    ))];
    let r = login(&state, "masen", PASSWORD).await;
    let csrf = r.json()["csrf_token"].as_str().unwrap().to_string();
    let cookie = r.cookie().unwrap();
    let go = |method: &str, path: &str, body: serde_json::Value| {
        json_req(
            method,
            &format!("/api/v1/auth/codes{path}"),
            body,
            Some(&cookie),
            Some(&csrf),
        )
    };
    let pw = serde_json::json!({ "password": PASSWORD });

    // A script can't make itself codes.
    let mut req = go("POST", "", pw.clone());
    req.headers_mut().remove(header::COOKIE);
    req.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    assert_eq!(send(&state, req).await.status, StatusCode::FORBIDDEN);

    let r = send(
        &state,
        go("POST", "", serde_json::json!({"password": "no"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(&state, go("PUT", "", serde_json::json!({"code": "123456"}))).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "nothing to confirm yet");

    let r = send(&state, go("POST", "", pw.clone())).await.json();
    let uri = r["uri"].as_str().unwrap();
    assert!(
        uri.starts_with("otpauth://totp/KF7HVM%20radio:masen?secret="),
        "{uri}"
    );
    let qr = r["qr"].as_array().unwrap();
    assert!(qr.iter().all(|row| row.as_str().unwrap().len() == qr.len()));
    let auth = state.auth.clone().unwrap();
    let id = auth.user_named("masen").unwrap().id;
    assert_eq!(auth.code_status(id).unwrap(), None);

    let secret = state.pending_codes.lock().unwrap()[&id].0;
    let now = now_ns() / 1_000_000_000;
    let right = otp::tests::totp(&secret, now);
    let wrong = otp::tests::totp(&secret, now + 3600);
    let r = send(&state, go("PUT", "", serde_json::json!({ "code": wrong }))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let spaced = format!("{} {}", &right[..3], &right[3..]);
    let r = send(&state, go("PUT", "", serde_json::json!({ "code": spaced }))).await;
    assert_eq!(r.status, StatusCode::OK);
    let first = r.json()["backup_codes"].clone();
    assert_eq!(first.as_array().unwrap().len(), 20);

    let r = send(&state, go("POST", "/backup", pw)).await.json();
    assert_ne!(r["backup_codes"], first);
    let r = send(&state, go("GET", "", serde_json::json!({})))
        .await
        .json();
    assert_eq!(r["codes"]["backup_left"], 20);

    // The access file is for sharing: nothing about codes is in it.
    let acl = auth.acl().unwrap().to_toml().unwrap();
    assert!(!acl.contains(&otp::base32(&secret)));

    let req = json_req(
        "DELETE",
        &format!("/api/v1/admin/users/{id}/codes"),
        serde_json::json!({}),
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(send(&state, req).await.status, StatusCode::NO_CONTENT);
    assert_eq!(auth.code_status(id).unwrap(), None);
}

fn a_band() -> scanner_core::config::Profile {
    let text = include_str!("../../../config/example-2m.toml");
    let file = scanner_core::config::ConfigFile::parse(text).unwrap();
    let name = file.profiles.keys().next().unwrap().clone();
    file.profile(&name).unwrap()
}

/// A scanner with a channel list of two entries: the calling frequency and
/// a repeater. The lists the "scanner" is told to watch go into the mutex.
type Told = Arc<Mutex<Vec<Vec<scanner_core::config::Slot>>>>;

fn with_a_list(public: Public) -> (tempfile::TempDir, AppState, i64, Told) {
    let (dir, mut state, id, _) = setup(public);
    let file = scanner_core::config::ConfigFile::parse(
        r#"
        [profiles.test]
        span = { start = "144 MHz", stop = "148 MHz" }
        spacing = "25 kHz"
        bandwidth = "16 kHz"
        deviation = "5 kHz"
        channels = [{ freq = "146.52 MHz", name = "Calling" }]
        repeaters = [{ output = "146.82 MHz", offset = "-600 kHz", name = "K7RPT" }]
        "#,
    )
    .unwrap();
    let settings = Settings::in_memory().unwrap();
    let band = file.profile("test").unwrap();
    settings
        .load_channels("test", band.lists(), now_ns())
        .unwrap();
    state.settings = Some(Arc::new(settings));
    state.band = Some(Arc::new(band));
    let (tx, rx) = std::sync::mpsc::channel::<Control>();
    state.control = Some(tx);
    let told: Told = Default::default();
    let seen = told.clone();
    std::thread::spawn(move || {
        while let Ok(c) = rx.recv() {
            if let Control::Plan { plan, done } = c {
                seen.lock().unwrap().push(plan);
                let _ = done.send(());
            }
        }
    });
    (dir, state, id, told)
}

/// Requests as one signed-in person.
struct Me<'a>(&'a AppState, String, String);

impl<'a> Me<'a> {
    fn new(state: &'a AppState, name: &str, perms: &[&str]) -> Self {
        let (_, cookie, csrf) = account(state, name, perms);
        Me(state, cookie, csrf)
    }

    async fn ask(&self, method: &str, route: &str, body: serde_json::Value) -> Reply {
        let uri = format!("/api/v1/channels/{route}");
        let r = json_req(method, &uri, body, Some(&self.1), Some(&self.2));
        send(self.0, r).await
    }

    /// The list entry on a frequency.
    async fn entry(&self, freq_hz: i64) -> serde_json::Value {
        let r = self.ask("GET", "entries", serde_json::json!(null)).await;
        let v = r.json();
        let all = v["entries"].as_array().unwrap();
        let e = all.iter().find(|e| e["freq_hz"] == freq_hz);
        e.cloned().unwrap_or_default()
    }

    /// Change fields of the entry on a frequency.
    async fn edit(&self, freq_hz: i64, set: serde_json::Value) -> Reply {
        let mut e = self.entry(freq_hz).await;
        for (k, v) in set.as_object().unwrap() {
            e["entry"][k] = v.clone();
        }
        let body = serde_json::json!({"entry": e["entry"], "version": e["version"]});
        self.ask("PUT", &format!("entries/{}", e["id"]), body).await
    }
}

#[tokio::test]
async fn labelling_a_channel_names_it_everywhere_and_can_be_undone() {
    let (_dir, state, id, told) = with_a_list(CLOSED);
    let me = Me::new(&state, "lee", &[perm::CHANNELS_VIEW, perm::CHANNELS_LABEL]);
    let recorded = || {
        let ix = state.index().unwrap();
        ix.get(id).unwrap().unwrap()
    };
    let freq = recorded().freq_hz as i64;
    let ed = Me::new(&state, "ed", &[perm::CHANNELS_VIEW, perm::CHANNELS_EDIT]);
    let listed = format!("entries/{}", ed.entry(freq).await["id"]);
    ed.ask("DELETE", &listed, serde_json::json!(null)).await;
    assert_eq!(recorded().channel, None);
    // Now it's a frequency nobody has listed.
    let new = serde_json::json!({"kind": "channel", "freq": freq,
        "name": " Tacoma net ", "notes": "Heard on Mondays"});
    let r = me.ask("POST", "entries", new.clone()).await;
    let text = String::from_utf8_lossy(&r.body).into_owned();
    assert_eq!(r.status, StatusCode::OK, "{text}");
    assert_eq!(recorded().channel.as_deref(), Some("Tacoma net"));
    let watched = told.lock().unwrap().last().unwrap().clone();
    assert!(
        watched
            .iter()
            .any(|s| s.name.as_deref() == Some("Tacoma net"))
    );
    assert_eq!(me.entry(freq).await["updated_by"], "lee");
    let r = me.ask("POST", "entries", new).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "listed twice");

    // Another name.
    let r = me
        .edit(freq, serde_json::json!({"name": "Olympia net"}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(recorded().channel.as_deref(), Some("Olympia net"));

    // It can be taken back, latest first.
    let log = me
        .ask("GET", "history?limit=9", serde_json::json!(null))
        .await;
    let log = log.json()["items"].clone();
    assert_eq!(log[0]["before"]["name"], "Tacoma net");
    assert_eq!(log[0]["after"]["name"], "Olympia net");
    let undo = async |i: usize| {
        let route = format!("history/{}/undo", log[i]["id"]);
        me.ask("POST", &route, serde_json::json!(null)).await.status
    };
    assert_eq!(undo(1).await, StatusCode::CONFLICT);
    assert_eq!(undo(0).await, StatusCode::OK);
    assert_eq!(recorded().channel.as_deref(), Some("Tacoma net"));
    // Taking the entry out again is more than a label.
    assert_eq!(undo(1).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn labels_dont_let_anyone_change_what_is_recorded() {
    let (_dir, state, _, told) = with_a_list(CLOSED);
    let me = Me::new(&state, "lee", &[perm::CHANNELS_VIEW, perm::CHANNELS_LABEL]);
    for set in [
        serde_json::json!({"record": false}),
        serde_json::json!({"priority": true}),
        serde_json::json!({"freq": "146.54 MHz"}),
        serde_json::json!({"bandwidth": "12.5 kHz"}),
    ] {
        let r = me.edit(146_520_000, set.clone()).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{set}");
    }
    let lockout = serde_json::json!({"kind": "lockout", "start": "145.0 MHz", "stop": "145.1 MHz"});
    let r = me.ask("POST", "entries", lockout.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let id = me.entry(146_520_000).await["id"].clone();
    let r = me
        .ask("DELETE", &format!("entries/{id}"), serde_json::json!(null))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(told.lock().unwrap().is_empty());

    let ed = Me::new(&state, "ed", &[perm::CHANNELS_VIEW, perm::CHANNELS_EDIT]);
    let stale = ed.entry(146_520_000).await;
    let r = ed
        .edit(146_520_000, serde_json::json!({"priority": true}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        ed.ask("POST", "entries", lockout).await.status,
        StatusCode::OK
    );
    // An edit of what it was before that is refused.
    let r = ed
        .ask(
            "PUT",
            &format!("entries/{id}"),
            serde_json::json!({"entry": stale["entry"], "version": stale["version"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // So is one that makes no sense.
    for set in [
        serde_json::json!({"freq": "440.0 MHz"}),
        serde_json::json!({"nmae": "typo"}),
        serde_json::json!({"freq": "146.82 MHz"}),
    ] {
        let r = ed.edit(146_520_000, set.clone()).await;
        assert!(r.status.is_client_error(), "{set}");
    }
    let r = ed
        .ask("DELETE", &format!("entries/{id}"), serde_json::json!(null))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let watched = told.lock().unwrap().last().unwrap().clone();
    assert!(!watched.iter().any(|s| s.name.as_deref() == Some("Calling")));
}

#[tokio::test]
async fn transcribing_a_channel_takes_the_permission_to_ask_for_it() {
    let (_dir, state, _, told) = with_a_list(CLOSED);
    let edit = [perm::CHANNELS_VIEW, perm::CHANNELS_EDIT];
    let ed = Me::new(&state, "ed", &edit);
    let all = [edit[0], edit[1], perm::TRANSCRIPTS_REQUEST];
    let ann = Me::new(&state, "ann", &all);
    let new = serde_json::json!({"kind": "channel", "freq": "146.58 MHz", "transcribe": true});
    let r = ed.ask("POST", "entries", new.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(ann.ask("POST", "entries", new).await.status, StatusCode::OK);
    // On already, others may edit the rest, and turn it off.
    let quiet = serde_json::json!({"record": false, "locked_out": true});
    assert_eq!(ed.edit(146_580_000, quiet).await.status, StatusCode::OK);
    let plan = told.lock().unwrap().last().unwrap().clone();
    let slot = plan.iter().find(|s| s.freq == 146.58e6).unwrap();
    assert!(slot.locked_out && !slot.record && slot.transcribe);
}

#[tokio::test]
async fn comments_are_their_authors_to_delete() {
    let (_dir, state, ..) = with_a_list(CLOSED);
    let may = [perm::CHANNELS_VIEW, perm::CHANNELS_COMMENT];
    let (lee, kim) = (Me::new(&state, "lee", &may), Me::new(&state, "kim", &may));
    let ed = Me::new(&state, "ed", &[perm::CHANNELS_VIEW, perm::CHANNELS_EDIT]);
    let say = serde_json::json!({"freq_hz": 146_580_000, "text": " Loggers, mornings "});
    let a = lee.ask("POST", "comments", say.clone()).await;
    assert_eq!(a.status, StatusCode::OK);
    let b = lee.ask("POST", "comments", say).await.json()["id"].clone();
    let null = || serde_json::json!(null);
    let seen = kim
        .ask("GET", "comments?freqs=146580000", null())
        .await
        .json();
    assert_eq!(seen[0]["text"], "Loggers, mornings");
    assert_eq!(
        (&seen[0]["by"], &seen[0]["may_delete"]),
        (&"lee".into(), &false.into())
    );
    let one = format!("comments/{}", a.json()["id"]);
    assert_eq!(
        kim.ask("DELETE", &one, null()).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        lee.ask("DELETE", &one, null()).await.status,
        StatusCode::NO_CONTENT
    );
    let other = format!("comments/{b}");
    assert_eq!(
        ed.ask("DELETE", &other, null()).await.status,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn visitors_see_comments_but_not_who_wrote_them() {
    let (_dir, state, ..) = with_a_list(Public::default());
    let lee = Me::new(
        &state,
        "lee",
        &[perm::CHANNELS_VIEW, perm::CHANNELS_COMMENT],
    );
    let say = serde_json::json!({"freq_hz": 146_580_000, "text": "Loggers"});
    lee.ask("POST", "comments", say).await;
    let (status, body) = get(
        &state,
        "/api/v1/channels/comments?freqs=146580000",
        None,
        None,
    )
    .await;
    let text = String::from_utf8(body).unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(text.contains("Loggers") && !text.contains("lee"), "{text}");
    let (_, body) = get(&state, "/api/v1/channels/entries", None, None).await;
    assert!(!String::from_utf8(body).unwrap().contains("updated_by"));
}

#[tokio::test]
async fn the_list_goes_out_as_a_file_and_comes_back() {
    let (_dir, state, ..) = with_a_list(CLOSED);
    let ed = Me::new(&state, "ed", &[perm::CHANNELS_VIEW, perm::CHANNELS_EDIT]);
    let load = async |mode: &str, text: &str| {
        let req = Request::post(format!("/api/v1/channels/import?mode={mode}"))
            .header(header::COOKIE, format!("{SESSION_COOKIE}={}", ed.1))
            .header(CSRF_HEADER, &ed.2)
            .body(Body::from(text.to_string()))
            .unwrap();
        let r = send(&state, req).await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
        r.json()
    };
    let r = ed.ask("GET", "export", serde_json::json!(null)).await;
    let file = String::from_utf8(r.body).unwrap();
    assert!(file.contains("Calling") && file.contains("K7RPT"), "{file}");
    // Loading it back changes nothing.
    assert_eq!(
        load("replace", &file).await["changes"],
        serde_json::json!([])
    );

    let more = r#"
        [profiles.other]
        span = { start = "144 MHz", stop = "148 MHz" }
        channels = [
            { freq = "146.52 MHz", name = "National calling" },
            { freq = "146.58 MHz", name = "Loggers" },
            { freq = "440.0 MHz", name = "Not on this band" },
        ]"#;
    let v = load("add&dry_run=true", more).await;
    assert_eq!(v["changes"].as_array().unwrap().len(), 1);
    assert_eq!(v["left_out"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(ed.entry(146_580_000).await, serde_json::Value::Null);
    load("update", more).await;
    assert_eq!(
        ed.entry(146_520_000).await["entry"]["name"],
        "National calling"
    );
    assert_eq!(ed.entry(146_820_000).await["entry"]["name"], "K7RPT");
    load("replace", more).await;
    assert_eq!(ed.entry(146_820_000).await, serde_json::Value::Null);
}
