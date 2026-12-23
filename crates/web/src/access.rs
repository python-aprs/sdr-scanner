//! Managing users, groups, visitors and sign-ups over the web (see
//! [`accounts`]).
//!
//! `admin.users` doesn't make anyone an admin: whoever has it can only hand
//! out, take away, or manage accounts with, permissions they have
//! themselves. Otherwise a helper who approves sign-ups could approve
//! themselves into anything.

use super::*;
use accounts::{Acl, GroupEdit, Registration, SignUps, User, UserEdit};
use std::collections::HashMap;

/// Accounts one network may make per day.
const SIGN_UPS_PER_CLIENT: usize = 3;
const DAY_NS: i64 = 24 * 3600 * 1_000_000_000;

/// Counts sign-ups per client address (see [`Client::limit_key`]).
#[derive(Debug, Default)]
pub struct SignUpLimiter(HashMap<String, Vec<i64>>);

impl SignUpLimiter {
    /// Count one more, unless the client has had its share.
    pub(crate) fn take(&mut self, key: &str, now: i64) -> bool {
        self.0.retain(|_, v| {
            v.retain(|t| now - t < DAY_NS);
            !v.is_empty()
        });
        let v = self.0.entry(key.into()).or_default();
        let ok = v.len() < SIGN_UPS_PER_CLIENT;
        if ok {
            v.push(now);
        }
        ok
    }

    /// The last one came to nothing.
    pub(crate) fn give_back(&mut self, key: &str) {
        if let Some(v) = self.0.get_mut(key) {
            v.pop();
        }
    }
}

fn beyond() -> ApiError {
    ApiError(
        StatusCode::FORBIDDEN,
        "you can only manage permissions you have yourself".into(),
    )
}

fn need(may: &Perms, what: &Perms) -> Result<(), ApiError> {
    if may.covers(what) {
        Ok(())
    } else {
        Err(beyond())
    }
}

fn set(keys: &[String]) -> Perms {
    keys.iter().cloned().collect()
}

/// The groups in one list and not the other must be ones `may` covers.
fn need_groups(
    auth: &AuthStore,
    may: &Perms,
    old: &[String],
    new: &[String],
) -> Result<(), ApiError> {
    for g in set(old).changed(&set(new)).iter() {
        need(may, &auth.group_perms(g).map_err(auth_err)?)?;
    }
    Ok(())
}

/// The account `id`, if the caller may manage it.
fn target(auth: &AuthStore, may: &Perms, id: i64) -> Result<User, ApiError> {
    let u = auth
        .user(id)
        .map_err(auth_err)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "no such user".into()))?;
    need(may, &auth.permissions(Some(id)).map_err(auth_err)?)?;
    Ok(u)
}

impl AppState {
    /// The permissions this scanner knows; `at_sites` are those for the
    /// commands of its sites' nodes ([`AuthStore::site_commands`]).
    pub(crate) fn catalog(&self, at_sites: Vec<perm::Info>) -> Vec<perm::Info> {
        let mut list = perm::catalog();
        // After the Node tab's own.
        let mut at = list
            .iter()
            .rposition(|p| p.section == "Node")
            .map_or(0, |i| i + 1);
        let here = self.nodes.iter().flat_map(|n| n.file.catalog());
        for info in here.chain(at_sites) {
            // One permission for the same command on every node.
            if !list.iter().any(|p| p.key == info.key) {
                list.insert(at, info);
                at += 1;
            }
        }
        list
    }

    /// Someone who may manage users, for a request that changes something.
    async fn manager(&self, headers: &HeaderMap) -> Result<(Caller, Arc<AuthStore>), ApiError> {
        let c = self.caller(headers).await?;
        c.require_write(perm::ADMIN_USERS, headers)?;
        Ok((c, self.auth()?))
    }
}

/// Everything the Users and Groups pages show.
pub(crate) async fn access(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::ADMIN_USERS)?;
    let auth = s.auth()?;
    blocking(move || {
        let catalog = s.catalog(auth.site_commands().map_err(auth_err)?);
        Ok(Json(serde_json::json!({
            "permissions": catalog,
            "users": auth.users().map_err(auth_err)?,
            "groups": auth.groups().map_err(auth_err)?,
            "registration": auth.registration().map_err(auth_err)?,
        })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewUser {
    username: String,
    password: String,
    #[serde(default)]
    callsign: String,
    #[serde(default)]
    groups: Vec<String>,
}

pub(crate) async fn create_user(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<NewUser>,
) -> Result<Json<User>, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let _slot = s.hashing.acquire().await;
    let u = blocking(move || {
        need_groups(&auth, &may, &[], &req.groups)?;
        let id = auth
            .create_user(&req.username, &req.password, &req.groups, now_ns())
            .map_err(auth_err)?;
        auth.edit_user(
            id,
            &UserEdit {
                callsign: Some(req.callsign),
                ..Default::default()
            },
        )
        .map_err(auth_err)
    })
    .await?;
    s.audit(
        &c,
        "user_created",
        &format!("{} in {}", u.username, list(&u.groups)),
        &client,
    );
    Ok(Json(u))
}

fn list(v: &[String]) -> String {
    if v.is_empty() {
        "nothing".into()
    } else {
        v.join(", ")
    }
}

pub(crate) async fn edit_user(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
    Json(req): Json<UserEdit>,
) -> Result<Json<User>, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let (old, new) = blocking(move || {
        let old = target(&auth, &may, id)?;
        if let Some(g) = &req.groups {
            need_groups(&auth, &may, &old.groups, g)?;
        }
        if let Some(p) = &req.permissions {
            need(&may, &set(&old.permissions).changed(&set(p)))?;
        }
        let new = auth.edit_user(id, &req).map_err(auth_err)?;
        Ok((old, new))
    })
    .await?;
    let mut what = vec![new.username.clone()];
    if old.status != new.status {
        what.push(format!("now {:?}", new.status).to_lowercase());
    }
    if old.groups != new.groups {
        what.push(format!("groups: {}", list(&new.groups)));
    }
    if old.permissions != new.permissions {
        what.push(format!("own permissions: {}", list(&new.permissions)));
    }
    s.audit(&c, "user_changed", &what.join("; "), &client);
    Ok(Json(new))
}

pub(crate) async fn delete_user(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let u = blocking(move || {
        let u = target(&auth, &may, id)?;
        auth.delete_user(id).map_err(auth_err)?;
        Ok(u)
    })
    .await?;
    s.audit(&c, "user_deleted", &u.username, &client);
    Ok(StatusCode::NO_CONTENT)
}

/// Someone's one-time codes stop working, say because they lost their phone.
pub(crate) async fn remove_codes(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let u = blocking(move || {
        let u = target(&auth, &may, id)?;
        auth.remove_codes(id).map_err(auth_err)?;
        Ok(u)
    })
    .await?;
    s.audit(&c, "codes_removed", &u.username, &client);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewPassword {
    password: String,
}

/// Set someone's password for them, which logs them out everywhere.
pub(crate) async fn reset_password(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
    Json(req): Json<NewPassword>,
) -> Result<StatusCode, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let _slot = s.hashing.acquire().await;
    let u = blocking(move || {
        let u = target(&auth, &may, id)?;
        auth.set_password(&u.username, &req.password)
            .map_err(auth_err)?;
        Ok(u)
    })
    .await?;
    s.audit(&c, "password_set", &u.username, &client);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewGroup {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    permissions: Vec<String>,
}

pub(crate) async fn create_group(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<NewGroup>,
) -> Result<StatusCode, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    need(&c.perms, &set(&req.permissions))?;
    let what = format!("{}: {}", req.name, list(&req.permissions));
    blocking(move || {
        let e = GroupEdit {
            description: Some(req.description),
            permissions: Some(req.permissions),
        };
        auth.create_group(&req.name, &e).map_err(auth_err)
    })
    .await?;
    s.audit(&c, "group_created", &what, &client);
    Ok(StatusCode::CREATED)
}

/// Change a group, the `anonymous` one included.
pub(crate) async fn edit_group(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(name): UrlPath<String>,
    Json(req): Json<GroupEdit>,
) -> Result<StatusCode, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let what = blocking(move || {
        let old = auth.group_perms(&name).map_err(auth_err)?;
        let mut what = name.clone();
        if let Some(p) = &req.permissions {
            let new = set(p);
            let changed = old.changed(&new);
            need(&may, &changed)?;
            let signs: Vec<String> = changed
                .iter()
                .map(|k| format!("{}{k}", if new.has(k) { '+' } else { '-' }))
                .collect();
            what = format!("{name}: {}", list(&signs));
        }
        auth.edit_group(&name, &req).map_err(auth_err)?;
        Ok(what)
    })
    .await?;
    s.audit(&c, "group_changed", &what, &client);
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn delete_group(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(name): UrlPath<String>,
) -> Result<StatusCode, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let what = name.clone();
    blocking(move || {
        need(&may, &auth.group_perms(&name).map_err(auth_err)?)?;
        auth.delete_group(&name).map_err(auth_err)
    })
    .await?;
    s.audit(&c, "group_deleted", &what, &client);
    Ok(StatusCode::NO_CONTENT)
}

/// Who may sign up, and into which groups.
pub(crate) async fn set_registration(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<Registration>,
) -> Result<StatusCode, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    let may = c.perms.clone();
    let what = format!(
        "{}, into {}",
        match req.mode {
            SignUps::Closed => "closed",
            SignUps::Approval => "with approval",
            SignUps::Open => "open",
        },
        list(&req.groups)
    );
    blocking(move || {
        need_groups(&auth, &may, &[], &req.groups)?;
        auth.set_registration(&req).map_err(auth_err)
    })
    .await?;
    s.audit(&c, "sign_ups_changed", &what, &client);
    Ok(StatusCode::NO_CONTENT)
}

/// The access file (see [`Acl`]).
pub(crate) async fn export_acl(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    s.caller(&headers).await?.require(perm::ADMIN_USERS)?;
    let auth = s.auth()?;
    let text = blocking(move || auth.acl().and_then(|a| a.to_toml()).map_err(auth_err)).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/toml; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"scanner-access.toml\"",
            ),
        ],
        text,
    )
        .into_response())
}

#[derive(Deserialize)]
pub(crate) struct ImportParams {
    /// Only say what would change.
    #[serde(default)]
    dry_run: bool,
}

/// Load an access file. It can change anyone's permissions, so only
/// someone who has them all may.
pub(crate) async fn import_acl(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<ImportParams>,
    text: String,
) -> Result<Json<accounts::Imported>, ApiError> {
    let (c, auth) = s.manager(&headers).await?;
    if !c.perms.is_all() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "only someone in the admins group can load an access file".into(),
        ));
    }
    let done = blocking(move || {
        let a = Acl::from_toml(&text).map_err(auth_err)?;
        auth.import_acl(&a, p.dry_run).map_err(auth_err)
    })
    .await?;
    if !p.dry_run {
        s.audit(&c, "access_imported", &list(&done.changes), &client);
    }
    Ok(Json(done))
}

#[derive(Deserialize)]
pub(crate) struct AuditParams {
    limit: Option<usize>,
}

/// The activity log, newest first.
pub(crate) async fn audit_log(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<AuditParams>,
) -> Result<Json<Vec<auth::AuditEntry>>, ApiError> {
    s.caller(&headers).await?.require(perm::ADMIN_AUDIT)?;
    let auth = s.auth()?;
    let n = p.limit.unwrap_or(100).clamp(1, 1000);
    Ok(Json(
        blocking(move || auth.recent_audit(n).map_err(auth_err)).await?,
    ))
}
