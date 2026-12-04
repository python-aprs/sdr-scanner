//! Accounts: login, logout, the session, password changes and API tokens.

use super::*;

#[derive(Deserialize)]
pub(crate) struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Serialize)]
pub(crate) struct SessionInfo {
    role: Role,
    username: Option<String>,
    /// Send this in `X-CSRF-Token` on requests that change something.
    csrf_token: Option<String>,
    expires_ns: Option<i64>,
    /// "session", "token" or null.
    via: Option<&'static str>,
    accounts_configured: bool,
    /// What anonymous visitors may see.
    public: Public,
    /// Where this caller stands against the monthly data budget.
    budget: egress::Level,
    /// When the budget starts again, if there is one.
    budget_resets_ns: Option<i64>,
    /// For a logged-in browser: the newest What's new date this account
    /// has seen ("" if none). Null otherwise; visitors keep it locally.
    news_seen: Option<String>,
    /// Speech to text is set up (an admin can ask for transcripts).
    transcribe: bool,
}

pub(crate) fn limiter_keys(client: &str, username: &str) -> Vec<String> {
    vec![format!("ip:{client}"), format!("user:{username}")]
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

/// Check a password with rate limiting; `Ok(Some(admin_id))` on success.
pub(crate) async fn check_password(
    s: &AppState,
    auth: Arc<AuthStore>,
    client: &str,
    username: String,
    password: String,
) -> Result<Result<i64, Response>, ApiError> {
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
            auth.audit(now, &username, "login_failed", "", client);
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
    Client(client): Client,
    Json(req): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    let auth = s.auth()?;
    let id = match check_password(
        &s,
        auth.clone(),
        &client,
        req.username.clone(),
        req.password,
    )
    .await?
    {
        Ok(id) => id,
        Err(resp) => return Ok(resp),
    };
    let now = now_ns();
    let a2 = auth.clone();
    let (new, news_seen) = blocking(move || {
        Ok::<_, ApiError>((
            a2.create_session(id, now).map_err(auth_err)?,
            a2.news_seen(id).map_err(auth_err)?,
        ))
    })
    .await?;
    auth.audit(now, &req.username, "login", "", &client);
    let mut resp = Json(SessionInfo {
        role: Role::Admin,
        username: Some(req.username),
        csrf_token: Some(new.csrf),
        expires_ns: Some(new.expires_ns),
        via: Some("session"),
        accounts_configured: true,
        public: s.public,
        budget: egress::Level::Ok,
        budget_resets_ns: None,
        news_seen: Some(news_seen),
        transcribe: s.transcriber.is_some(),
    })
    .into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        s.set_cookie(&new.secret, auth::SESSION_MAX_NS / 1_000_000_000),
    );
    Ok(resp)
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
    let configured = s.auth.is_some();
    let transcribe = s.transcriber.is_some();
    let budget = s.egress_level(c.role);
    let budget_resets_ns = s
        .egress
        .as_ref()
        .map(|e| e.status())
        .filter(|st| st.budget_bytes > 0)
        .map(|st| st.resets_ns);
    Ok(Json(match c.via {
        Via::Session { session, .. } => SessionInfo {
            role: c.role,
            username: Some(session.username),
            csrf_token: Some(session.csrf),
            expires_ns: Some(session.expires_ns),
            via: Some("session"),
            accounts_configured: configured,
            public: s.public,
            budget,
            budget_resets_ns,
            news_seen: Some(session.news_seen),
            transcribe,
        },
        Via::Token(t) => SessionInfo {
            role: c.role,
            username: Some(format!("token:{}", t.name)),
            csrf_token: None,
            expires_ns: t.expires_ns,
            via: Some("token"),
            accounts_configured: configured,
            public: s.public,
            budget,
            budget_resets_ns,
            news_seen: None,
            transcribe,
        },
        _ => SessionInfo {
            role: c.role,
            username: None,
            csrf_token: None,
            expires_ns: None,
            via: None,
            accounts_configured: configured,
            public: s.public,
            budget,
            budget_resets_ns,
            news_seen: None,
            transcribe,
        },
    }))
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
    let id = session.admin_id;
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
    Client(client): Client,
    headers: HeaderMap,
    Json(req): Json<PasswordChange>,
) -> Result<Response, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(false)?;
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
    let new = blocking(move || {
        a2.set_password(&u2, &req.new).map_err(auth_err)?;
        a2.create_session(id, now).map_err(auth_err)
    })
    .await?;
    auth.audit(now, &username, "password_changed", "", &client);
    let mut resp = Json(serde_json::json!({ "csrf_token": new.csrf })).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        s.set_cookie(&new.secret, auth::SESSION_MAX_NS / 1_000_000_000),
    );
    Ok(resp)
}

pub(crate) async fn list_tokens(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Token>>, ApiError> {
    s.caller(&headers).await?.require(false)?;
    let auth = s.auth()?;
    Ok(Json(
        blocking(move || auth.tokens().map_err(auth_err)).await?,
    ))
}

#[derive(Deserialize)]
pub(crate) struct NewTokenRequest {
    name: String,
    /// Days until it stops working; absent for no expiry.
    expires_days: Option<f64>,
}

pub(crate) async fn create_token(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(req): Json<NewTokenRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(&headers)?;
    let auth = s.auth()?;
    let now = now_ns();
    let expires = match req.expires_days {
        Some(d) if !(d > 0.0 && d <= 3650.0) => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "expires_days must be between 0 and 3650".into(),
            ));
        }
        Some(d) => Some(now + (d * 86400e9) as i64),
        None => None,
    };
    let a2 = auth.clone();
    let name = req.name.clone();
    let (id, secret) =
        blocking(move || a2.create_token(&name, expires, now).map_err(auth_err)).await?;
    auth.audit(
        now,
        &c.actor(),
        "token_created",
        &format!("{id} {}", req.name),
        &client,
    );
    Ok(Json(serde_json::json!({
        "id": id,
        "name": req.name.trim(),
        "token": secret,
        "expires_ns": expires,
    })))
}

pub(crate) async fn revoke_token(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(&headers)?;
    let auth = s.auth()?;
    let a2 = auth.clone();
    if !blocking(move || a2.revoke_token(id).map_err(auth_err)).await? {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such token".into()));
    }
    auth.audit(
        now_ns(),
        &c.actor(),
        "token_revoked",
        &id.to_string(),
        &client,
    );
    Ok(StatusCode::NO_CONTENT)
}
