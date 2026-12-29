//! Giving the node commands (see [`commands`]) from the web, and setting up
//! one's codes for giving them over the air (see [`otp`]).

use super::commands::{Command, Doing};
use super::file::NodeFile;
use super::*;
use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;

/// How long to wait to say how a command went. It isn't stopped after that.
const WAIT: Duration = Duration::from_secs(10);
/// How long the list of commands waits for a command's choices.
const CHOICES_WAIT: Duration = Duration::from_secs(5);
/// A shown secret that nobody confirmed is forgotten after this long.
const SETUP_NS: i64 = 15 * 60 * 1_000_000_000;

/// Secrets shown but not yet confirmed, by account, and when.
pub type PendingCodes = Arc<Mutex<HashMap<i64, ([u8; 20], i64)>>>;

/// The commands this caller may give.
pub(crate) async fn list_commands(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(which): UrlQuery<Which>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let c = s.caller(&headers).await?;
    let node = s.node(which.node.as_deref())?;
    let mut out = Vec::new();
    for x in node.file.commands() {
        if !c.signed_in() || !c.has(&x.permission()) {
            continue;
        }
        out.push(serde_json::json!({
            "id": x.id,
            "label": x.label,
            "group": x.group,
            "detail": x.detail,
            "arg": x.arg,
            "choices": choices(&node.file, x).await,
            "dtmf": x.dtmf,
            "open": x.open,
            "confirm": x.confirm,
            "web": x.runs(),
        }));
    }
    Ok(Json(out))
}

/// `[number, what it stands for]` for each number the command can take, or
/// `None` if it doesn't say or can't be asked.
async fn choices(node: &NodeFile, c: &Command) -> Option<Vec<(String, String)>> {
    if c.choices.is_empty() {
        return None;
    }
    let argv = node.as_user(c.choices.iter().cloned());
    let run = tokio::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .output();
    let out = match tokio::time::timeout(CHOICES_WAIT, run).await {
        Ok(Ok(o)) if o.status.success() => o.stdout,
        Ok(Ok(o)) => {
            eprintln!("choices for {}: {}", c.id, o.status);
            return None;
        }
        Ok(Err(e)) => {
            eprintln!("choices for {}: {}: {e}", c.id, argv[0]);
            return None;
        }
        Err(_) => {
            eprintln!("choices for {}: no answer", c.id);
            return None;
        }
    };
    Some(
        String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(n, _)| c.arg_ok(n))
            .map(|(n, what)| (n.into(), what.trim().into()))
            .collect(),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Give {
    #[serde(default)]
    arg: String,
}

/// Have the node do something. Answers `{"done": true}`, or false if it is
/// still at it.
pub(crate) async fn give_command(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    UrlQuery(which): UrlQuery<Which>,
    Json(req): Json<Give>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    let node = s.node(which.node.as_deref())?;
    // It keys a transmitter: someone has to answer for it, whatever visitors
    // have been given.
    if !c.signed_in() {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "log in to give the node commands".into(),
        ));
    }
    c.require_write(&format!("node.run.{id}"), &headers)?;
    let cmd = node
        .file
        .command(&id)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "no such command".into()))?;
    let doing = node.file.doing(cmd, req.arg.trim()).ok_or(ApiError(
        StatusCode::BAD_REQUEST,
        match &cmd.arg {
            _ if !cmd.runs() => "that one works only over the air".into(),
            Some(a) => format!("{a}: digits only").into(),
            None => "this command takes no number".into(),
        },
    ))?;
    // One at a time, so a row of clicks doesn't pile up on the node.
    let _turn = node.turn.try_lock().map_err(|_| {
        ApiError(
            StatusCode::CONFLICT,
            "the node is busy with another command; try again in a moment".into(),
        )
    })?;
    let mut what = commands::describe(cmd, req.arg.trim());
    if s.nodes.len() > 1 {
        what += &format!(" on {}", node.file.number);
    }
    s.audit(&c, "node_command", &what, &client);
    let failed = |why: String| {
        eprintln!("node command {what}: {why}");
        ApiError(StatusCode::BAD_GATEWAY, "the node didn't take it".into())
    };
    let argv = match doing {
        Doing::Program(argv) => argv,
        Doing::Assistant(does) => {
            node.assistant_does(does)
                .map_err(|e| ApiError(StatusCode::CONFLICT, e.into()))?;
            return Ok(Json(serde_json::json!({ "done": true })));
        }
    };
    let mut child = tokio::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| failed(format!("{}: {e}", argv[0])))?;
    let done = match tokio::time::timeout(WAIT, child.wait()).await {
        Ok(Ok(st)) if st.success() => true,
        Ok(Ok(st)) => return Err(failed(st.to_string())),
        Ok(Err(e)) => return Err(failed(e.to_string())),
        // Dropping `child` leaves it running.
        Err(_) => false,
    };
    Ok(Json(serde_json::json!({ "done": done })))
}

/// A logged-in browser whose user may have codes. A script's token won't do:
/// a leaked one could then be turned into codes that outlive it.
async fn holder(
    s: &AppState,
    headers: &HeaderMap,
) -> Result<(Caller, Session, Arc<AuthStore>), ApiError> {
    let c = s.caller(headers).await?;
    c.require(perm::NODE_CODES)?;
    let Via::Session { session, .. } = &c.via else {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "log in with a password to manage codes".into(),
        ));
    };
    let session = session.clone();
    Ok((c, session, s.auth()?))
}

/// What codes are for, as an authenticator app shows it: the node, or at a
/// hub without one, the hub, whose accounts its sites' nodes go by.
async fn codes_for(s: &AppState) -> Result<String, ApiError> {
    let none = match s.node(None) {
        Ok(n) => return Ok(n.file.name.clone()),
        Err(e) => e,
    };
    let (Some(hub), Some(auth)) = (s.hub.clone(), s.auth.clone()) else {
        return Err(none);
    };
    let sites = blocking(move || auth.sites().map_err(auth_err)).await?;
    if sites.is_empty() {
        return Err(none);
    }
    Ok(hub.label.clone())
}

/// Whether the caller has codes, and how many backup codes are left.
pub(crate) async fn my_codes(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    codes_for(&s).await?;
    let (_, me, auth) = holder(&s, &headers).await?;
    let codes = blocking(move || auth.code_status(me.user_id).map_err(auth_err)).await?;
    Ok(Json(serde_json::json!({ "codes": codes })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WithPassword {
    password: String,
}

pub(crate) fn percent(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Start setting up codes: a new secret for an authenticator app. Any codes
/// from before keep working until [`confirm_codes`].
pub(crate) async fn start_codes(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<WithPassword>,
) -> Result<Response, ApiError> {
    let name = codes_for(&s).await?;
    let (c, me, auth) = holder(&s, &headers).await?;
    c.require_csrf(&headers)?;
    if let Err(resp) =
        session::check_password(&s, auth, &client, me.username.clone(), req.password).await?
    {
        return Ok(resp);
    }
    let secret = otp::new_secret();
    let now = now_ns();
    {
        let mut p = s.pending_codes.lock().unwrap();
        p.retain(|_, (_, t)| now - *t < SETUP_NS);
        p.insert(me.user_id, (secret, now));
    }
    let key = otp::base32(&secret);
    let name = percent(&name);
    let uri = format!(
        "otpauth://totp/{name}:{}?secret={key}&issuer={name}",
        percent(&me.username)
    );
    let qr = qrcode::QrCode::new(&uri).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't draw the QR code".into(),
        )
    })?;
    // One string per row, "1" for dark.
    let rows: Vec<String> = qr
        .to_colors()
        .chunks(qr.width())
        .map(|r| r.iter().map(|c| c.select('1', '0')).collect())
        .collect();
    Ok(Json(serde_json::json!({ "secret": key, "uri": uri, "qr": rows })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirm {
    code: String,
}

fn backup_list(codes: Vec<String>) -> Response {
    Json(serde_json::json!({ "backup_codes": codes })).into_response()
}

/// Finish setting up: a code from the app, which shows it has the secret.
/// The answer is the only time the backup codes are shown.
pub(crate) async fn confirm_codes(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<Confirm>,
) -> Result<Response, ApiError> {
    let (c, me, auth) = holder(&s, &headers).await?;
    c.require_csrf(&headers)?;
    let now = now_ns();
    let secret = s
        .pending_codes
        .lock()
        .unwrap()
        .get(&me.user_id)
        .filter(|(_, t)| now - t < SETUP_NS)
        .map(|(k, _)| *k)
        .ok_or(ApiError(
            StatusCode::CONFLICT,
            "that took too long; start again".into(),
        ))?;
    let code: String = req.code.chars().filter(|c| !c.is_whitespace()).collect();
    let list = blocking(move || {
        auth.set_codes(me.user_id, &secret, &code, now)
            .map_err(auth_err)
    })
    .await?
    .ok_or(ApiError(
        StatusCode::BAD_REQUEST,
        "that isn't the code the app shows now; try the next one".into(),
    ))?;
    s.pending_codes.lock().unwrap().remove(&me.user_id);
    s.audit(&c, "codes_set_up", "", &client);
    Ok(backup_list(list))
}

/// A fresh list of backup codes.
pub(crate) async fn fresh_backup_codes(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<WithPassword>,
) -> Result<Response, ApiError> {
    let (c, me, auth) = holder(&s, &headers).await?;
    c.require_csrf(&headers)?;
    let user = me.username.clone();
    if let Err(resp) =
        session::check_password(&s, auth.clone(), &client, user, req.password).await?
    {
        return Ok(resp);
    }
    let list = blocking(move || auth.new_backup_codes(me.user_id).map_err(auth_err))
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "no codes yet".into()))?;
    s.audit(&c, "backup_codes_made", "", &client);
    Ok(backup_list(list))
}

/// Turn one's own codes off.
pub(crate) async fn remove_my_codes(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let (c, me, auth) = holder(&s, &headers).await?;
    c.require_csrf(&headers)?;
    if blocking(move || auth.remove_codes(me.user_id).map_err(auth_err)).await? {
        s.audit(&c, "codes_removed", &me.username, &client);
    }
    Ok(StatusCode::NO_CONTENT)
}
