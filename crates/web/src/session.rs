//! Your own account: signing up, login, logout, the session, password
//! changes and API tokens.

use super::*;

#[derive(Deserialize)]
pub(crate) struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Serialize)]
pub(crate) struct SessionInfo {
    /// "anonymous", "user", or "admin" for one with every permission.
    role: &'static str,
    username: Option<String>,
    callsign: Option<String>,
    groups: Vec<String>,
    /// What this caller may see and do (see [`perm`]).
    permissions: Vec<String>,
    /// Send this in `X-CSRF-Token` on requests that change something.
    csrf_token: Option<String>,
    expires_ns: Option<i64>,
    /// "session", "token" or null.
    via: Option<&'static str>,
    accounts_configured: bool,
    /// Whether new accounts can be made here, for those without one.
    sign_ups: accounts::SignUps,
    /// Signing up needs a Turnstile token, from a widget with this site key.
    turnstile: Option<String>,
    /// Where this caller stands against the monthly data budget.
    budget: egress::Level,
    /// When the budget starts again, if there is one.
    budget_resets_ns: Option<i64>,
    /// For a logged-in browser: the newest What's new date this account
    /// has seen ("" if none). Null otherwise; visitors keep it locally.
    news_seen: Option<String>,
    /// The date of the newest What's new entry.
    news_latest: &'static str,
    /// Speech to text is set up.
    transcribe: bool,
}

/// What the web UI needs to know about its user.
async fn describe(s: &AppState, c: Caller) -> Result<SessionInfo, ApiError> {
    let user_id = match &c.via {
        Via::Session { session, .. } => Some(session.user_id),
        Via::Token(t) => t.owner_id,
        _ => None,
    };
    let auth = s.auth.clone();
    let (user, sign_ups, at_sites) = blocking(move || {
        let Some(auth) = auth else {
            return Ok((None, accounts::SignUps::Closed, Vec::new()));
        };
        let user = match user_id {
            Some(id) => auth.user(id).map_err(auth_err)?,
            None => None,
        };
        let sign_ups = auth.registration().map_err(auth_err)?.mode;
        Ok((user, sign_ups, auth.site_commands().map_err(auth_err)?))
    })
    .await?;
    let (callsign, groups) = user.map_or((None, Vec::new()), |u| (Some(u.callsign), u.groups));
    let mut info = SessionInfo {
        role: match &c.via {
            _ if c.perms.is_all() => "admin",
            Via::Session { .. } | Via::Token(_) => "user",
            _ => "anonymous",
        },
        username: None,
        callsign,
        groups,
        permissions: c.perms.expand(&s.catalog(at_sites)),
        csrf_token: None,
        expires_ns: None,
        via: None,
        accounts_configured: s.auth.is_some(),
        sign_ups,
        turnstile: s.turnstile.as_ref().map(|t| t.site_key.clone()),
        budget: s.egress_level(c.class),
        budget_resets_ns: s
            .egress
            .as_ref()
            .map(|e| e.status())
            .filter(|st| st.budget_bytes > 0)
            .map(|st| st.resets_ns),
        news_seen: None,
        news_latest: news::latest(),
        transcribe: s.transcriber.is_some(),
    };
    match c.via {
        Via::Session { session, .. } => {
            info.username = Some(session.username);
            info.csrf_token = Some(session.csrf);
            info.expires_ns = Some(session.expires_ns);
            info.news_seen = Some(session.news_seen);
            info.via = Some("session");
        }
        Via::Token(t) => {
            info.username = Some(format!("token:{}", t.name));
            info.expires_ns = t.expires_ns;
            info.via = Some("token");
        }
        _ => {}
    }
    Ok(info)
}

fn limiter_keys(client: &Client, username: &str) -> Vec<String> {
    vec![
        format!("ip:{}", client.limit_key()),
        format!("user:{}", username.to_lowercase()),
    ]
}

pub(crate) fn too_many(wait_s: u64) -> Response {
    let mut r = ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        format!("too many failed logins; try again in {wait_s} s").into(),
    )
    .into_response();
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(wait_s));
    r
}

/// Check a password with rate limiting; the account's id on success.
pub(crate) async fn check_password(
    s: &AppState,
    auth: Arc<AuthStore>,
    client: &Client,
    username: String,
    password: String,
) -> Result<Result<i64, Response>, ApiError> {
    let _slot = s.hashing.acquire().await;
    let keys = limiter_keys(client, &username);
    let now = now_ns();
    if let Some(wait) = s.limiter.lock().unwrap().check(&keys, now) {
        return Ok(Err(too_many(wait)));
    }
    let a2 = auth.clone();
    let u2 = username.clone();
    let ok = blocking(move || a2.verify_password(&u2, &password).map_err(auth_err)).await?;
    let mut lim = s.limiter.lock().unwrap();
    match ok {
        Some(id) => {
            lim.succeeded(&keys);
            Ok(Ok(id))
        }
        None => {
            lim.failed(&keys, now);
            drop(lim);
            auth.audit(now, &username, "login_failed", "", &client.0);
            Ok(Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "wrong username or password".into(),
            )
            .into_response()))
        }
    }
}

pub(crate) async fn login(
    State(s): State<AppState>,
    client: Client,
    Json(req): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    let auth = s.auth()?;
    let id = match check_password(&s, auth.clone(), &client, req.username, req.password).await? {
        Ok(id) => id,
        Err(resp) => return Ok(resp),
    };
    let user = {
        let auth = auth.clone();
        blocking(move || auth.user(id).map_err(auth_err)).await?
    }
    .ok_or(ApiError(StatusCode::UNAUTHORIZED, "no such account".into()))?;
    // Only someone with the password learns this much.
    let refused = match user.status {
        accounts::Status::Active => None,
        accounts::Status::Pending => Some("this account is waiting to be approved"),
        accounts::Status::Disabled => Some("this account is disabled"),
    };
    if let Some(why) = refused {
        auth.audit(now_ns(), &user.username, "login_refused", why, &client.0);
        return Err(ApiError(StatusCode::FORBIDDEN, why.into()));
    }
    start_session(&s, auth, id, "login", &client).await
}

/// Log this browser in as `id`: the answer is its [`SessionInfo`] and the
/// cookie.
async fn start_session(
    s: &AppState,
    auth: Arc<AuthStore>,
    id: i64,
    action: &str,
    client: &Client,
) -> Result<Response, ApiError> {
    let now = now_ns();
    let secret = blocking(move || {
        let new = auth.create_session(id, now).map_err(auth_err)?;
        auth.logged_in(id, now).map_err(auth_err)?;
        Ok(new.secret)
    })
    .await?;
    let cookie = s.set_cookie(&secret, auth::SESSION_MAX_NS / 1_000_000_000);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("{SESSION_COOKIE}={secret}")).expect("base64url"),
    );
    let c = s.caller(&headers).await?;
    s.audit(&c, action, "", client);
    let mut resp = Json(describe(s, c).await?).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(resp)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignUp {
    username: String,
    password: String,
    #[serde(default)]
    callsign: String,
    #[serde(default)]
    note: String,
    /// The token from the Turnstile widget, where that is set up.
    #[serde(default)]
    turnstile: String,
}

/// Check a sign-up's Turnstile token, where that is set up. Cloudflare isn't
/// asked when the sign-up would be refused anyway.
async fn require_person(
    s: &AppState,
    auth: Arc<AuthStore>,
    token: String,
    now: i64,
) -> Result<(), ApiError> {
    use turnstile::Refused;
    let Some(t) = s.turnstile.clone() else {
        return Ok(());
    };
    blocking(move || {
        auth.takes_sign_ups(now).map_err(auth_err)?;
        t.check(&token).map_err(|e| match e {
            Refused::Token => ApiError(
                StatusCode::BAD_REQUEST,
                "the check that you're a person is missing or has expired; do it again".into(),
            ),
            Refused::Unknown(why) => {
                eprintln!("sign-up refused, Turnstile check failed: {why}");
                ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the check that you're a person isn't working right now; try again later"
                        .into(),
                )
            }
        })
    })
    .await
}

/// Someone makes their own account, if this scanner lets them. It is logged
/// in at once where sign-ups are open; otherwise the answer is
/// `{"pending": true}` and it works once it is approved.
pub(crate) async fn sign_up(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<SignUp>,
) -> Result<Response, ApiError> {
    if !live::same_origin(&headers) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "cross-site request refused".into(),
        ));
    }
    let auth = s.auth()?;
    let key = client.limit_key();
    let now = now_ns();
    if !s.sign_ups.lock().unwrap().take(&key, now) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many sign-ups from your network; try again tomorrow".into(),
        ));
    }
    let made = async {
        // Not while holding the hashing slot: logins wait for that.
        require_person(&s, auth.clone(), req.turnstile, now).await?;
        let _slot = s.hashing.acquire().await;
        let auth = auth.clone();
        blocking(move || {
            auth.sign_up(&req.username, &req.password, &req.callsign, &req.note, now)
                .map_err(auth_err)
        })
        .await
    }
    .await;
    let user = match made {
        Ok(u) => u,
        Err(e) => {
            // A taken name or a short password isn't an account.
            s.sign_ups.lock().unwrap().give_back(&key);
            return Err(e);
        }
    };
    if user.status == accounts::Status::Active {
        return start_session(&s, auth, user.id, "signed_up", &client).await;
    }
    auth.audit(
        now,
        &user.username,
        "signed_up",
        "waiting for approval",
        &client.0,
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "pending": true, "username": user.username })),
    )
        .into_response())
}

pub(crate) async fn logout(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let c = s.caller(&headers).await?;
    if let Via::Session { secret, session } = &c.via {
        check_csrf(session, &headers)?;
        let auth = s.auth()?;
        let secret = secret.clone();
        let a2 = auth.clone();
        blocking(move || a2.delete_session(&secret).map_err(auth_err)).await?;
        auth.audit(now_ns(), &session.username, "logout", "", &client);
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, s.set_cookie("", 0));
    Ok(resp)
}

pub(crate) async fn session_info(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SessionInfo>, ApiError> {
    let c = s.caller(&headers).await?;
    Ok(Json(describe(&s, c).await?))
}

#[derive(Deserialize)]
pub(crate) struct NewsSeen {
    date: String,
}

/// Record that this account has read What's new up to `date`, so the
/// header's dot clears in every browser it logs in from.
pub(crate) async fn set_news_seen(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<NewsSeen>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    let Via::Session { session, .. } = &c.via else {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "only a logged-in browser keeps what's new seen".into(),
        ));
    };
    check_csrf(session, &headers)?;
    let auth = s.auth()?;
    let id = session.user_id;
    let date = blocking(move || auth.set_news_seen(id, &req.date).map_err(auth_err)).await?;
    Ok(Json(serde_json::json!({ "news_seen": date })))
}

#[derive(Deserialize)]
pub(crate) struct PasswordChange {
    current: String,
    new: String,
}

/// Change your own password. Ends every session of the account, then logs
/// this browser back in with a fresh one.
pub(crate) async fn change_password(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<PasswordChange>,
) -> Result<Response, ApiError> {
    let c = s.caller(&headers).await?;
    let Via::Session { session, .. } = &c.via else {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "log in with a password to change it".into(),
        ));
    };
    check_csrf(session, &headers)?;
    let auth = s.auth()?;
    let username = session.username.clone();
    let id = match check_password(&s, auth.clone(), &client, username.clone(), req.current).await? {
        Ok(id) => id,
        Err(resp) => return Ok(resp),
    };
    let now = now_ns();
    let a2 = auth.clone();
    let u2 = username.clone();
    let slot = s.hashing.acquire().await;
    let new = blocking(move || {
        a2.set_password(&u2, &req.new).map_err(auth_err)?;
        a2.create_session(id, now).map_err(auth_err)
    })
    .await?;
    drop(slot);
    auth.audit(now, &username, "password_changed", "", &client.0);
    let mut resp = Json(serde_json::json!({ "csrf_token": new.csrf })).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        s.set_cookie(&new.secret, auth::SESSION_MAX_NS / 1_000_000_000),
    );
    Ok(resp)
}

/// Whose tokens the caller may see and revoke: everyone's, or (`Some`)
/// their own.
fn token_reach(c: &Caller) -> Result<Option<i64>, ApiError> {
    if c.has(perm::ADMIN_TOKENS) {
        return Ok(None);
    }
    c.require(perm::ACCOUNT_TOKENS)?;
    match &c.via {
        Via::Session { session, .. } => Ok(Some(session.user_id)),
        Via::Token(Token {
            owner_id: Some(id), ..
        }) => Ok(Some(*id)),
        // A visitor, should their group be given this permission.
        _ => Err(ApiError(StatusCode::UNAUTHORIZED, "login required".into())),
    }
}

/// API tokens: the caller's own, or with `admin.tokens` everyone's.
pub(crate) async fn list_tokens(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Token>>, ApiError> {
    let reach = token_reach(&s.caller(&headers).await?)?;
    let auth = s.auth()?;
    let mut list = blocking(move || auth.tokens().map_err(auth_err)).await?;
    list.retain(|t| reach.is_none() || t.owner_id == reach);
    Ok(Json(list))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewTokenRequest {
    name: String,
    /// Days until it stops working; absent for no expiry.
    expires_days: Option<f64>,
    /// Use only these of the owner's permissions; absent for all of them,
    /// whatever they are at the time.
    scope: Option<Vec<String>>,
}

/// Make a token that belongs to the caller.
pub(crate) async fn create_token(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<NewTokenRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::ACCOUNT_TOKENS, &headers)?;
    let bad = |m: &'static str| Err(ApiError(StatusCode::BAD_REQUEST, m.into()));
    let owner = match &c.via {
        Via::Session { session, .. } => Some(session.user_id),
        // A token can't make one that does more than itself.
        Via::Token(t) if t.scope.is_none() => t.owner_id,
        Via::Token(_) => {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "a limited token can't make tokens".into(),
            ));
        }
        _ => return Err(ApiError(StatusCode::UNAUTHORIZED, "login required".into())),
    };
    if let Some(scope) = &req.scope
        && !scope.iter().all(|k| perm::valid_key(k) && c.has(k))
    {
        return bad("a token can only have permissions you have");
    }
    let auth = s.auth()?;
    let now = now_ns();
    let expires = match req.expires_days {
        Some(d) if !(d > 0.0 && d <= 3650.0) => {
            return bad("expires_days must be between 0 and 3650");
        }
        Some(d) => Some(now + (d * 86400e9) as i64),
        None => None,
    };
    let name = req.name.clone();
    let (id, secret) = blocking(move || {
        auth.create_token_for(owner, req.scope.as_deref(), &name, expires, now)
            .map_err(auth_err)
    })
    .await?;
    s.audit(&c, "token_created", &format!("{id} {}", req.name), &client);
    Ok(Json(serde_json::json!({
        "id": id,
        "name": req.name.trim(),
        "token": secret,
        "expires_ns": expires,
    })))
}

pub(crate) async fn revoke_token(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let c = s.caller(&headers).await?;
    let reach = token_reach(&c)?;
    c.require_csrf(&headers)?;
    let auth = s.auth()?;
    let found = blocking(move || {
        let mine = reach.is_none()
            || auth
                .tokens()
                .map_err(auth_err)?
                .iter()
                .any(|t| t.id == id && t.owner_id == reach);
        Ok(mine && auth.revoke_token(id).map_err(auth_err)?)
    })
    .await?;
    if !found {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such token".into()));
    }
    s.audit(&c, "token_revoked", &id.to_string(), &client);
    Ok(StatusCode::NO_CONTENT)
}
