//! Nets: the ones someone has written down, conversations that look like
//! one, and what was heard each time (see [`scanner_store::nets`]).

use super::*;
use jiff::tz::TimeZone;
use qsos::{TakeJson, take_json};
use scanner_store::nets::{self, Heard, Over, Schedule, Session as NetSession};
use scanner_store::settings::{Net, NetInfo};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const DAY_NS: i64 = 24 * 3600 * 1_000_000_000;
/// How far back nets are looked for.
const WEEKS: i64 = 5;
/// The recordings are read afresh this often, and new ones added to them in
/// between: reading them all takes a Pi a while.
const RELOAD: Duration = Duration::from_secs(3600);
/// Asking again this soon gets the same answer.
const FRESH: Duration = Duration::from_secs(10);

/// The recordings the net search works on, kept between requests.
#[derive(Default)]
pub struct NetCache(Mutex<Option<Loaded>>);

struct Loaded {
    all_at: Instant,
    at: Instant,
    overs: Arc<Vec<Over>>,
    /// Recordings that start before this are all here.
    settled_ns: i64,
}

impl NetCache {
    fn overs(&self, ix: &Index) -> Result<Arc<Vec<Over>>, ApiError> {
        let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        // One still being recorded will come in with an earlier start.
        let settled_ns = ix.open_since_ns().map_err(db_err)?.unwrap_or(now_ns());
        if let Some(l) = g.as_mut()
            && now - l.all_at < RELOAD
        {
            if now - l.at >= FRESH {
                let mut v = Arc::unwrap_or_clone(std::mem::take(&mut l.overs));
                v.truncate(v.partition_point(|o| o.call.start_ns < l.settled_ns));
                v.extend(ix.net_overs(l.settled_ns).map_err(db_err)?);
                l.overs = Arc::new(v);
                l.at = now;
                l.settled_ns = settled_ns;
            }
            return Ok(l.overs.clone());
        }
        let since = now_ns() - WEEKS * 7 * DAY_NS;
        let overs = Arc::new(ix.net_overs(since).map_err(db_err)?);
        *g = Some(Loaded {
            all_at: now,
            at: now,
            overs: overs.clone(),
            settled_ns,
        });
        Ok(overs)
    }
}

/// A net, or something that looks like one (`id` null).
#[derive(Serialize)]
struct NetJson {
    id: Option<i64>,
    #[serde(flatten)]
    info: NetInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    talkgroup_name: Option<String>,
    /// Times it was heard, of those the scanner was recording.
    heard: usize,
    recorded: usize,
    /// Audio a week, one copy of each over, to go by for transcribing.
    week_secs: f64,
    /// On the air by its schedule.
    on_now: bool,
    next_ms: Option<i64>,
    /// Newest first.
    sessions: Vec<SessionJson>,
}

/// One time a net was due.
#[derive(Serialize)]
struct SessionJson {
    due_ms: i64,
    heard: Heard,
    start_ms: i64,
    end_ms: i64,
    overs: usize,
    talk_secs: f64,
}

/// The same with its recordings, shaped like a QSO of the QSO list.
#[derive(Serialize)]
struct FullSession {
    #[serde(flatten)]
    session: SessionJson,
    /// Its first over's lowest recording id: what a summary is kept under.
    id: Option<i64>,
    freqs: Vec<i64>,
    takes: Vec<TakeJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<scanner_store::transcripts::Summary>,
}

fn session_json(x: &NetSession) -> SessionJson {
    SessionJson {
        due_ms: x.due_ns / 1_000_000,
        heard: x.heard,
        start_ms: x.start_ns / 1_000_000,
        end_ms: x.end_ns / 1_000_000,
        overs: x.takes.len(),
        talk_secs: (x.talk_secs * 10.0).round() / 10.0,
    }
}

fn net_json(
    id: Option<i64>,
    info: NetInfo,
    overs: &[Over],
    tz: &TimeZone,
    now: i64,
    ids: Option<&DmrIds>,
) -> NetJson {
    let sessions = nets::sessions(overs, &info.when, tz, 0, now + 1);
    let count = |f: fn(Heard) -> bool| sessions.iter().filter(|x| f(x.heard)).count();
    let two_weeks = sessions
        .iter()
        .filter(|x| x.due_ns > now - 14 * DAY_NS)
        .map(|x| x.talk_secs)
        .sum::<f64>();
    NetJson {
        id,
        talkgroup_name: info.when.talkgroup.and_then(|t| {
            let t = u32::try_from(t).ok()?;
            Some(ids?.talkgroup(t).ok()??.name)
        }),
        heard: count(|h| h == Heard::Yes),
        recorded: count(|h| h != Heard::Off),
        week_secs: (two_weeks / 2.0).round(),
        on_now: info.when.during(tz, now).is_some_and(|due| due <= now),
        next_ms: info
            .when
            .due(tz, now, now + 8 * DAY_NS)
            .first()
            .map(|ns| ns / 1_000_000),
        sessions: sessions.iter().map(session_json).collect(),
        info,
    }
}

/// Schedules that look like nets, less the times already written down (as a
/// net, or as not one).
fn suggestions(overs: &[Over], known: &[Net], tz: &TimeZone, now: i64) -> Vec<Schedule> {
    let mut found = nets::find(overs, tz, now);
    for s in &mut found {
        let taken = known
            .iter()
            .filter(|n| n.info.when.like(s))
            .fold(0, |days, n| days | n.info.when.days);
        s.days &= !taken;
    }
    found.retain(|s| s.days != 0);
    found
}

fn unnamed(when: Schedule) -> NetInfo {
    NetInfo {
        name: String::new(),
        is_net: true,
        when,
        auto_transcribe: false,
        note: String::new(),
    }
}

/// Every net with each time it was due over the last weeks (`nets`; those
/// with `is_net` false were looked at and aren't one), and what looks like a
/// net but hasn't been named (`maybe`).
pub(crate) async fn list_nets(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::NETS_VIEW)?;
    let v = blocking(move || {
        let known = match &s.settings {
            Some(st) => st.nets().map_err(settings_err)?,
            None => Vec::new(),
        };
        let ids = s.dmr_ids();
        let overs = s.nets.overs(&s.index()?)?;
        let (tz, now) = (s.time_zone.clone(), now_ns());
        let json = |id, info| net_json(id, info, &overs, &tz, now, ids.as_ref());
        let maybe: Vec<NetJson> = suggestions(&overs, &known, &tz, now)
            .into_iter()
            .map(|w| json(None, unnamed(w)))
            .collect();
        let nets: Vec<NetJson> = known
            .into_iter()
            .map(|n| json(Some(n.id), n.info))
            .collect();
        Ok(serde_json::json!({
            "nets": nets,
            "maybe": maybe,
            "tz": tz.iana_name(),
            "since_ms": overs.first().map(|o| o.call.start_ns / 1_000_000),
        }))
    })
    .await?;
    Ok(Json(v))
}

/// Query string of the sessions list: a net's `id`, or a schedule.
#[derive(Deserialize)]
pub(crate) struct SessionParams {
    id: Option<i64>,
    days: Option<u8>,
    start_min: Option<u16>,
    minutes: Option<u16>,
    /// Hz, comma-separated.
    freqs: Option<String>,
    talkgroup: Option<i64>,
    /// Only sessions due before (from) this, in Unix seconds.
    before: Option<f64>,
    since: Option<f64>,
    /// Default 5, at most 40.
    limit: Option<usize>,
}

/// What was heard each time a net was due, newest first, with its
/// recordings if the caller may see those. `next_before` pages back (null when there's nothing older).
pub(crate) async fn net_sessions(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<SessionParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::NETS_VIEW)?;
    let calls = c.has(perm::RECORDINGS_VIEW);
    let sees = Sees::of(&c);
    let v = blocking(move || {
        let when = match p.id {
            Some(id) => find_net(&s, id)?.info.when,
            None => {
                let info = NetInfo {
                    is_net: false,
                    ..unnamed(Schedule {
                        days: p.days.unwrap_or(127),
                        start_min: p.start_min.unwrap_or(1440),
                        minutes: p.minutes.unwrap_or(30),
                        freqs: p
                            .freqs
                            .as_deref()
                            .unwrap_or("")
                            .split(',')
                            .filter_map(|f| f.trim().parse().ok())
                            .collect(),
                        talkgroup: p.talkgroup,
                    })
                };
                check(&info)?;
                info.when
            }
        };
        let ix = s.index()?;
        let ids = s.dmr_ids();
        let overs = s.nets.overs(&ix)?;
        let ns = |t: f64| (t * 1e9) as i64;
        let mut found = nets::sessions(
            &overs,
            &when,
            &s.time_zone,
            p.since.map_or(0, ns),
            p.before.map_or(now_ns() + 1, ns),
        );
        let limit = p.limit.unwrap_or(5).clamp(1, 40);
        let next = (found.len() > limit).then(|| found[limit - 1].due_ns as f64 / 1e9);
        found.truncate(limit);
        let snr: HashMap<i64, (f64, Option<f64>)> = found
            .iter()
            .filter(|x| !x.takes.is_empty())
            .flat_map(|x| {
                let a = overs.partition_point(|o| o.call.start_ns < x.start_ns);
                let b = overs.partition_point(|o| o.call.start_ns <= x.end_ns);
                &overs[a..b]
            })
            .map(|o| (o.call.id, (o.call.freq_hz, o.call.snr_db)))
            .collect();
        let best: Vec<i64> = found
            .iter()
            .flat_map(|x| x.takes.iter().map(|t| t.ids[0]))
            .collect();
        let mut rows: HashMap<i64, Row> = ix
            .rows(&best)
            .map_err(db_err)?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        let first = |x: &NetSession| x.takes.first().and_then(|t| t.ids.iter().copied().min());
        let mut sums: HashMap<i64, _> = ix
            .summaries(&found.iter().filter_map(first).collect::<Vec<_>>())
            .map_err(db_err)?
            .into_iter()
            .map(|s| (s.qso_id, s))
            .collect();
        let items: Vec<FullSession> = found
            .iter()
            .map(|x| FullSession {
                session: session_json(x),
                id: first(x).filter(|_| calls),
                freqs: when.freqs.clone(),
                takes: x
                    .takes
                    .iter()
                    .filter(|_| calls)
                    .map(|t| take_json(t, &mut rows, &snr, &s.base, ids.as_ref(), sees))
                    // Deleted since the recordings were read.
                    .filter(|t| t.rec.is_some())
                    .collect(),
                summary: first(x)
                    .filter(|_| calls && sees.transcripts)
                    .and_then(|id| sums.remove(&id)),
            })
            .collect();
        Ok(serde_json::json!({ "items": items, "next_before": next }))
    })
    .await?;
    Ok(Json(v))
}

/// Query string of the conversations list.
#[derive(Deserialize)]
pub(crate) struct ConversationParams {
    /// Unix seconds.
    since: f64,
    until: f64,
    /// Only on this frequency (Hz).
    freq: Option<f64>,
    /// Not on this one.
    without: Option<f64>,
    /// How many come with their recordings: default 10.
    limit: Option<usize>,
}

/// Talk long enough to be a net.
#[derive(Serialize)]
struct ConversationJson {
    /// Where most of it was heard first.
    freqs: Vec<i64>,
    talkgroup: Option<i64>,
    talkgroup_name: Option<String>,
    start_ms: i64,
    end_ms: i64,
    /// When a net would have opened, and whether that is on the hour or half
    /// hour.
    opens_ms: i64,
    on_time: bool,
    /// Of 1, 7 and 14 days before, when the channel was in conversation then
    /// too.
    earlier_ms: Vec<i64>,
    overs: usize,
    talk_secs: f64,
    /// Its recordings on the first frequency, oldest first.
    recs: Vec<Recording>,
    /// Recordings of its first ten minutes on the others.
    opening_copies: Vec<i64>,
}

/// The longest stretch looked through at once.
const CONVERSATIONS_NS: i64 = 7 * DAY_NS;
/// Recordings given of one conversation.
const CONVERSATION_RECS: usize = 500;

/// Conversations long enough to be a net, the likeliest first: those that
/// began when nets do, and the longest of them.
pub(crate) async fn conversations(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<ConversationParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::NETS_VIEW)?;
    c.require(perm::RECORDINGS_VIEW)?;
    let sees = Sees::of(&c);
    let (from, to) = ((p.since * 1e9) as i64, (p.until * 1e9) as i64);
    if to.saturating_sub(from) > CONVERSATIONS_NS {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "at most a week at once".into(),
        ));
    }
    let v = blocking(move || {
        let ix = s.index()?;
        let ids = s.dmr_ids();
        let overs = s.nets.overs(&ix)?;
        let near = |f: Option<f64>, o: &Over| f.map(|f| (o.call.freq_hz - f).abs() < 1300.0);
        let mut found = nets::conversations(&overs, from, to, |o| {
            near(p.freq, o).unwrap_or(true) && !near(p.without, o).unwrap_or(false)
        });
        // Most talk first already.
        found.sort_by_key(|c| !c.opening().1);
        let limit = p.limit.unwrap_or(10).min(40);
        let mut items = Vec::new();
        for (i, c) in found.iter().enumerate() {
            let (opens, on_time) = c.opening();
            let some = &c.ids[..c.ids.len().min(CONVERSATION_RECS)];
            let mut rows = if i < limit {
                ix.rows(some).map_err(db_err)?
            } else {
                Vec::new()
            };
            rows.sort_by_key(|r| r.start_ns);
            let a = overs.partition_point(|o| o.call.start_ns < opens);
            let b = overs.partition_point(|o| o.call.start_ns < opens + 600 * 1_000_000_000);
            let group = c.talkgroup.and_then(|t| u32::try_from(t).ok());
            items.push(ConversationJson {
                freqs: c.freqs.clone(),
                talkgroup: c.talkgroup,
                talkgroup_name: group.and_then(|t| Some(ids.as_ref()?.talkgroup(t).ok()??.name)),
                start_ms: c.start_ns / 1_000_000,
                end_ms: c.end_ns / 1_000_000,
                opens_ms: opens / 1_000_000,
                on_time,
                earlier_ms: if i < limit {
                    let days = c.earlier(&overs, &s.time_zone);
                    days.iter().map(|ns| ns / 1_000_000).collect()
                } else {
                    Vec::new()
                },
                overs: c.ids.len(),
                talk_secs: c.talk_secs,
                recs: rows
                    .into_iter()
                    .map(|r| recording(&s.base, r, ids.as_ref(), sees))
                    .collect(),
                opening_copies: overs[a..b]
                    .iter()
                    .map(|o| o.call.id)
                    .filter(|id| c.copies.contains(id))
                    .collect(),
            });
        }
        Ok(serde_json::json!({ "items": items }))
    })
    .await?;
    Ok(Json(v))
}

fn settings(s: &AppState) -> Result<Arc<Settings>, ApiError> {
    s.settings.clone().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "nets can't be saved on this scanner".into(),
    ))
}

fn no_net() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "no such net".into())
}

fn find_net(s: &AppState, id: i64) -> Result<Net, ApiError> {
    let all = settings(s)?.nets().map_err(settings_err)?;
    all.into_iter().find(|n| n.id == id).ok_or_else(no_net)
}

fn check(n: &NetInfo) -> Result<(), ApiError> {
    n.check()
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.into()))
}

async fn save(
    s: AppState,
    headers: HeaderMap,
    client: String,
    id: Option<i64>,
    n: NetInfo,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::NETS_EDIT, &headers)?;
    check(&n)?;
    let st = settings(&s)?;
    // Each transcript costs money, so having more of them made takes the
    // permission to ask for them. A new name or note doesn't.
    if n.is_net && n.auto_transcribe && !c.has(perm::TRANSCRIPTS_REQUEST) {
        let old = id.map(|id| find_net(&s, id)).transpose()?;
        let same =
            old.is_some_and(|o| o.info.is_net && o.info.auto_transcribe && o.info.when == n.when);
        if !same {
            c.require(perm::TRANSCRIPTS_REQUEST)?;
        }
    }
    let actor = c.actor();
    let by = actor.clone();
    let what = format!(
        "{}{}{}",
        n.name.trim(),
        if n.is_net { "" } else { " (not a net)" },
        if n.auto_transcribe {
            ", transcribed automatically"
        } else {
            ""
        }
    );
    let id = blocking(move || {
        st.save_net(id, &n, now_ns(), &by)
            .map_err(settings_err)?
            .ok_or_else(no_net)
    })
    .await?;
    if let Some(auth) = &s.auth {
        auth.audit(
            now_ns(),
            &actor,
            "net_saved",
            &format!("#{id} {what}"),
            &client,
        );
    }
    Ok(Json(serde_json::json!({ "id": id })))
}

/// Write down a net (or that something isn't one).
pub(crate) async fn add_net(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(n): Json<NetInfo>,
) -> Result<Json<serde_json::Value>, ApiError> {
    save(s, headers, client, None, n).await
}

/// Replace what is written down about a net.
pub(crate) async fn edit_net(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
    Json(n): Json<NetInfo>,
) -> Result<Json<serde_json::Value>, ApiError> {
    save(s, headers, client, Some(id), n).await
}

/// Forget a net. Its recordings stay, so it may be suggested again.
pub(crate) async fn delete_net(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::NETS_EDIT, &headers)?;
    let st = settings(&s)?;
    if !blocking(move || st.delete_net(id).map_err(settings_err)).await? {
        return Err(no_net());
    }
    if let Some(auth) = &s.auth {
        auth.audit(
            now_ns(),
            &c.actor(),
            "net_deleted",
            &format!("#{id}"),
            &client,
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Whether a recording is part of a net to transcribe as it comes in.
pub(crate) fn wants_transcript(
    settings: &Settings,
    tz: &TimeZone,
    freq_hz: f64,
    talkgroup: Option<i64>,
    start_ns: i64,
) -> bool {
    let nets = settings.nets().unwrap_or_default();
    nets.iter().any(|n| {
        n.info.is_net
            && n.info.auto_transcribe
            && n.info.when.carries(freq_hz, talkgroup)
            && n.info.when.during(tz, start_ns).is_some()
    })
}
