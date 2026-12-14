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
    before_id: Option<i64>,
    limit: Option<usize>,
}

fn mail(s: &AppState) -> Result<Mail, ApiError> {
    // Everything, whatever the filters: a message can be spread over
    // sessions.
    Ok(sessions(&s.index()?.winlink_packets().map_err(db_err)?))
}

fn matches(s: &Session, mail: &Mail, needle: &str) -> bool {
    let has = |t: &str| t.to_lowercase().contains(needle);
    has(&s.caller)
        || has(&s.called)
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

pub(crate) async fn list_winlink(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<WinlinkParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(s.public.recordings)?;
    let limit = p.limit.unwrap_or(50).clamp(1, 200);
    blocking(move || {
        let mail = mail(&s)?;
        let needle = p.q.as_deref().unwrap_or_default().trim().to_lowercase();
        let secs = |ns: i64| ns as f64 / 1e9;
        let mut found = mail.sessions.iter().rev().filter(|x| {
            (p.empty || !x.transfers.is_empty())
                && p.before_id.is_none_or(|b| x.id < b)
                && p.freq_min.is_none_or(|f| x.freq_hz >= f)
                && p.freq_max.is_none_or(|f| x.freq_hz <= f)
                && p.since.is_none_or(|t| secs(x.end_ns) >= t)
                && p.until.is_none_or(|t| secs(x.start_ns) < t)
                && (needle.is_empty() || matches(x, &mail, &needle))
        });
        let page: Vec<&Session> = found.by_ref().take(limit).collect();
        let next = found.next().and(page.last()).map(|x| x.id);
        let items: Vec<serde_json::Value> = page
            .iter()
            .map(|x| {
                let mut v = serde_json::json!(x);
                for (t, j) in x.transfers.iter().zip(
                    v["transfers"]
                        .as_array_mut()
                        .map(|a| a.iter_mut())
                        .into_iter()
                        .flatten(),
                ) {
                    j["message"] = mail.messages.get(&t.mid).map(preview).into();
                }
                v
            })
            .collect();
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
    s.caller(&headers).await?.require(s.public.recordings)?;
    blocking(move || {
        mail(&s)?
            .messages
            .remove(&mid)
            .map(Json)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such message".into()))
    })
    .await
}
