//! Winlink sessions and the mail they passed, read from the stored packets
//! (see [`scanner_core::winlink`]).

use super::*;
use scanner_core::winlink::{Mail, Message, Session, sessions};

/// Characters of a message's body the session list carries; the rest comes
/// with the message itself.
const PREVIEW: usize = 600;

/// Query string for the session list: the packet list's filters, with `q`
/// looked for in the stations and the mail.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct WinlinkParams {
    freq_min: Option<f64>,
    freq_max: Option<f64>,
    since: Option<f64>,
    until: Option<f64>,
    q: Option<String>,
    /// Also list sessions in which no mail was offered.
    #[serde(default)]
    empty: bool,
    /// Only those sent with this, as in the packet list.
    modem: Option<String>,
    before_id: Option<i64>,
    limit: Option<usize>,
}

pub(crate) fn mail(ix: &Index) -> Result<Mail, ApiError> {
    // Everything, whatever the filters: a message can be spread over
    // sessions.
    Ok(sessions(
        &ix.winlink_packets().map_err(db_err)?,
        &ix.winlink_streams().map_err(db_err)?,
    ))
}

/// Whether a session or its mail contains `needle` (lower case).
pub(crate) fn matches(s: &Session, mail: &Mail, needle: &str) -> bool {
    let has = |t: &str| t.to_lowercase().contains(needle);
    has(&s.caller)
        || has(&s.called)
        || s.modem.as_deref().is_some_and(has)
        || s.transfers
            .iter()
            .filter_map(|t| mail.messages.get(&t.mid))
            .any(|m| {
                [&m.mid, &m.title, &m.subject, &m.from, &m.body]
                    .into_iter()
                    .chain(&m.to)
                    .chain(&m.cc)
                    .chain(m.attachments.iter().map(|a| &a.name))
                    .chain(m.attachments.iter().filter_map(|a| a.text.as_ref()))
                    .any(|t| has(t))
            })
}

/// The message cut down for the list; `more` says something was left out.
fn preview(m: &Message) -> serde_json::Value {
    let mut p = m.clone();
    let mut more = false;
    if let Some((at, _)) = p.body.char_indices().nth(PREVIEW) {
        p.body.truncate(at);
        more = true;
    }
    for a in &mut p.attachments {
        more |= a.text.take().is_some();
    }
    let mut v = serde_json::json!(p);
    v["more"] = more.into();
    v
}

/// A session with the start of each of its messages.
pub(crate) fn session_json(x: &Session, mail: &Mail) -> serde_json::Value {
    let mut v = serde_json::json!(x);
    if let Some(all) = v["transfers"].as_array_mut() {
        for (t, j) in x.transfers.iter().zip(all) {
            j["message"] = mail.messages.get(&t.mid).map(preview).into();
        }
    }
    v
}

pub(crate) async fn list_winlink(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<WinlinkParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::WINLINK_VIEW)?;
    let limit = p.limit.unwrap_or(50).clamp(1, 200);
    blocking(move || {
        let mail = mail(&s.index()?)?;
        let needle = p.q.as_deref().unwrap_or_default().trim().to_lowercase();
        let secs = |ns: i64| ns as f64 / 1e9;
        // Ids aren't in order of time: a page starts after its session.
        let from = p.before_id.map_or(0, |b| {
            let at = mail.sessions.iter().rev().position(|x| x.id == b);
            at.map_or(mail.sessions.len(), |i| i + 1)
        });
        let mut found = mail.sessions.iter().rev().skip(from).filter(|x| {
            let modem = x.modem.as_deref().unwrap_or("packet");
            (p.empty || !x.transfers.is_empty())
                && p.modem
                    .as_ref()
                    .is_none_or(|m| modem.starts_with(m.as_str()))
                && p.freq_min.is_none_or(|f| x.freq_hz >= f)
                && p.freq_max.is_none_or(|f| x.freq_hz <= f)
                && p.since.is_none_or(|t| secs(x.end_ns) >= t)
                && p.until.is_none_or(|t| secs(x.start_ns) < t)
                && (needle.is_empty() || matches(x, &mail, &needle))
        });
        let page: Vec<&Session> = found.by_ref().take(limit).collect();
        let next = found.next().and(page.last()).map(|x| x.id);
        let items: Vec<serde_json::Value> = page.iter().map(|x| session_json(x, &mail)).collect();
        Ok(Json(
            serde_json::json!({ "items": items, "next_before_id": next }),
        ))
    })
    .await
}

pub(crate) async fn winlink_message(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlPath(mid): UrlPath<String>,
) -> Result<Json<Message>, ApiError> {
    s.caller(&headers).await?.require(perm::WINLINK_VIEW)?;
    blocking(move || {
        mail(&s.index()?)?
            .messages
            .remove(&mid)
            .map(Json)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such message".into()))
    })
    .await
}
