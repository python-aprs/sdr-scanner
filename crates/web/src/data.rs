//! Everything decoded, in one list: pictures and Winlink sessions one by
//! one, and between them the APRS packets, other packets and FT8 messages
//! counted together, as there are far too many to list.
//!
//! An answer of `GET /api/v1/data` covers a stretch of time, up to
//! `next_before` (`null` when nothing older is left). Its `items`, newest
//! first, each have a `type`:
//!
//! - `data`: a picture, a session of a data modem or unidentified data (see
//!   [`scanner_store::data::Data`]), with `image_url`, `null` once the
//!   picture was deleted to make space. What a session's stations sent is
//!   left out here and comes with `GET /api/v1/data/{id}`. One that passed
//!   Winlink mail is only listed as `winlink`, if the caller may see that;
//! - `winlink`: a session as `GET /api/v1/winlink` gives it;
//! - `aprs`, `packets`, `ft8`: `count` of them from `stations` stations,
//!   heard from `start_ns` to `end_ns`, on `freq_hz` if all were on one
//!   frequency. No group runs past midnight.

use super::*;
use scanner_core::winlink::{Mail, Session};
use scanner_store::data::{Connected, Data, Many, Run, unhex};
use std::collections::BTreeSet;

/// The most one answer covers, counted back from the newest thing in it.
const DAYS: i64 = 3;

/// The kinds of [`Data`] that can be asked for alone.
const KINDS: &[&str] = &["picture", "session", "unidentified"];

#[derive(Debug, Default, Deserialize)]
pub(crate) struct DataParams {
    freq_min: Option<f64>,
    freq_max: Option<f64>,
    since: Option<f64>,
    until: Option<f64>,
    q: Option<String>,
    /// `picture`, `session` or `unidentified`: only those.
    kind: Option<String>,
    /// Only what was sent with a mode that starts with this.
    modem: Option<String>,
    /// Only what is older than this (Unix ns).
    before: Option<i64>,
    limit: Option<usize>,
}

/// The parts of the list a caller may see.
#[derive(Clone, Copy)]
struct Parts {
    data: bool,
    winlink: bool,
    packets: bool,
    ft8: bool,
}

impl Parts {
    fn of(c: &Caller) -> Result<Parts, ApiError> {
        c.require_any(&[
            perm::DATA_VIEW,
            perm::PACKETS_VIEW,
            perm::WINLINK_VIEW,
            perm::FT8_VIEW,
        ])?;
        Ok(Parts {
            data: c.has(perm::DATA_VIEW),
            winlink: c.has(perm::WINLINK_VIEW),
            packets: c.has(perm::PACKETS_VIEW),
            ft8: c.has(perm::FT8_VIEW),
        })
    }

    /// What is counted together, with its `type`.
    fn many(self) -> Vec<(Many, &'static str)> {
        [
            (self.packets, Many::Aprs, "aprs"),
            (self.ft8, Many::Ft8, "ft8"),
        ]
        .into_iter()
        .filter(|x| x.0)
        .map(|x| (x.1, x.2))
        .collect()
    }
}

impl DataParams {
    fn query(&self, limit: usize) -> PacketQuery {
        let ns = |t: Option<f64>| t.map(|t| (t * 1e9) as i64);
        PacketQuery {
            freq_min: self.freq_min,
            freq_max: self.freq_max,
            since_ns: ns(self.since),
            until_ns: match (ns(self.until), self.before) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            text: self
                .q
                .as_deref()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
            modem: self.modem.clone().filter(|m| !m.is_empty()),
            limit,
            ..Default::default()
        }
    }
}

/// Whether a session starts in the time and band of `q`, and it or its mail
/// contains the text.
fn session_fits(x: &Session, mail: &Mail, q: &PacketQuery) -> bool {
    q.since_ns.is_none_or(|t| x.start_ns >= t)
        && q.until_ns.is_none_or(|t| x.start_ns < t)
        && q.freq_min.is_none_or(|f| x.freq_hz >= f)
        && q.freq_max.is_none_or(|f| x.freq_hz <= f)
        && q.text
            .as_ref()
            .is_none_or(|t| winlink::matches(x, mail, &t.to_lowercase()))
}

/// Whether a packet belongs to one of these sessions.
fn in_session(p: &Connected, all: &[&Session]) -> bool {
    /// Calls and goodbyes around a session (ns).
    const AROUND: i64 = 60_000_000_000;
    all.iter().any(|s| {
        (s.start_ns - AROUND..=s.end_ns + AROUND).contains(&p.time_ns)
            && (p.freq_hz - s.freq_hz).abs() < 1_000.0
            && ((p.source == s.caller && p.dest == s.called)
                || (p.source == s.called && p.dest == s.caller))
    })
}

/// These packets counted together; `None` without any.
fn run(ps: &[&Connected]) -> Option<Run> {
    let (start_ns, end_ns) = (
        ps.iter().map(|p| p.time_ns).min()?,
        ps.iter().map(|p| p.time_ns).max()?,
    );
    let hz = ps[0].freq_hz;
    Some(Run {
        count: ps.len() as i64,
        stations: ps.iter().map(|p| &p.source).collect::<BTreeSet<_>>().len() as i64,
        start_ns,
        end_ns,
        freq_hz: ps
            .iter()
            .all(|p| (p.freq_hz - hz).abs() < 1.0)
            .then_some(hz),
    })
}

/// The midnights in `lo..hi` (ns), and the start of the day `days` before
/// `t`'s.
fn midnights(tz: &jiff::tz::TimeZone, lo: i64, hi: i64) -> Vec<i64> {
    let mut out = Vec::new();
    let mut t = day_start(tz, hi, 0);
    while t > lo && out.len() < 400 {
        out.push(t);
        t = day_start(tz, t - 1, 0);
    }
    out
}

fn day_start(tz: &jiff::tz::TimeZone, t: i64, days_before: i64) -> i64 {
    use jiff::ToSpan;
    jiff::Timestamp::from_nanosecond(t.into())
        .ok()
        .and_then(|t| {
            let day = t.to_zoned(tz.clone()).date();
            let day = day.checked_sub(days_before.days()).ok()?;
            Some(day.to_zoned(tz.clone()).ok()?.timestamp())
        })
        .and_then(|t| i64::try_from(t.as_nanosecond()).ok())
        .unwrap_or(t - (days_before + 1) * 86_400_000_000_000)
}

fn data_json(base: &str, d: &Data) -> serde_json::Value {
    let mut v = serde_json::json!(d);
    v["type"] = "data".into();
    v["image_url"] = d
        .file_path
        .as_ref()
        .filter(|f| !f.is_empty())
        .map(|_| format!("{base}/data/{}/image", d.id))
        .into();
    if let Some(x) = v["detail"].as_object_mut() {
        x.remove("turns");
        x.remove("other");
    }
    v
}

/// The same with everything a session's stations sent, readable. That of
/// one that passed mail is for those who may read mail; `private` says it
/// was left out.
fn data_json_whole(base: &str, d: &Data, may_read_mail: bool) -> serde_json::Value {
    let mut v = data_json(base, d);
    if d.kind != "session" {
        return v;
    }
    if d.detail["winlink"] == true && !may_read_mail {
        v["private"] = true.into();
        return v;
    }
    for k in ["turns", "other"] {
        if !d.detail[k].is_null() {
            v["detail"][k] = d.detail[k].clone();
        }
    }
    for t in v["detail"]["turns"].as_array_mut().into_iter().flatten() {
        if let Some(hex) = t["hex"].as_str() {
            t["text"] = scanner_store::data::plain(&unhex(hex)).into();
        }
    }
    v
}

/// Whether a session's row says less than one of these Winlink sessions
/// about the same.
fn is_mail(d: &Data, sessions: &[&Session]) -> bool {
    d.kind == "session"
        && d.detail["winlink"] == true
        && sessions.iter().any(|s| {
            s.id == -d.id
                || (s.modem == d.mode
                    && (s.freq_hz - d.freq_hz).abs() < 1_000.0
                    && s.start_ns <= d.end_ns
                    && s.end_ns >= d.start_ns)
        })
}

pub(crate) async fn list_data(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<DataParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    let parts = Parts::of(&c)?;
    let limit = p.limit.unwrap_or(30).clamp(1, 200);
    let only = match p.kind.as_deref() {
        None | Some("") => None,
        Some(k) => {
            let known = KINDS.iter().find(|x| **x == k);
            Some(*known.ok_or_else(|| {
                let m = "kind is picture, session or unidentified, or left out";
                ApiError(StatusCode::BAD_REQUEST, m.into())
            })?)
        }
    };
    if only.is_some() {
        c.require(perm::DATA_VIEW)?;
    }
    blocking(move || {
        let ix = s.index()?;
        let q = p.query(limit + 1);
        if let Some(kind) = only {
            let mut rows = ix.data(&[kind], &q).map_err(db_err)?;
            let more = rows.len() > limit;
            rows.truncate(limit);
            return Ok(Json(serde_json::json!({
                "items": rows.iter().map(|d| data_json(&s.base, d)).collect::<Vec<_>>(),
                "next_before": rows.last().filter(|_| more).map(|d| d.start_ns.to_string()),
            })));
        }

        // What is listed one by one.
        let mut looked = None;
        let mut items: Vec<(i64, serde_json::Value)> = Vec::new();
        let mail = if parts.winlink {
            winlink::mail(&ix)?
        } else {
            Mail::default()
        };
        let sessions: Vec<&Session> = mail
            .sessions
            .iter()
            .filter(|x| !x.transfers.is_empty())
            .collect();
        if parts.data {
            let rows = ix.data(&[], &q).map_err(db_err)?;
            // Some may be left out: no further back than was looked.
            looked = rows.get(limit).map(|d| d.start_ns);
            let rows = rows.iter().filter(|d| !is_mail(d, &sessions));
            items.extend(rows.map(|d| (d.start_ns, data_json(&s.base, d))));
        }
        items.extend(
            sessions
                .iter()
                .rev()
                .filter(|x| session_fits(x, &mail, &q))
                .take(limit + 1)
                .map(|x| {
                    let mut v = winlink::session_json(x, &mail);
                    v["type"] = "winlink".into();
                    (x.start_ns, v)
                }),
        );
        items.sort_by_key(|x| std::cmp::Reverse(x.0));

        // How far back this answer goes.
        let many = parts.many();
        let mut newest = items.first().map(|x| x.0);
        for (what, _) in &many {
            newest = newest.max(ix.newest(*what, &q).map_err(db_err)?);
        }
        let connected = |q: &PacketQuery| -> Result<Vec<Connected>, ApiError> {
            if !parts.packets {
                return Ok(Vec::new());
            }
            let mut all = ix.connected(q).map_err(db_err)?;
            // Those a data modem carried are in its session.
            all.retain(|p| !(parts.data && p.modem.is_some()) && !in_session(p, &sessions));
            Ok(all)
        };
        let one = PacketQuery {
            limit: 1000,
            ..q.clone()
        };
        newest = newest.max(connected(&one)?.first().map(|p| p.time_ns));
        let Some(newest) = newest else {
            return Ok(Json(
                serde_json::json!({ "items": [], "next_before": null }),
            ));
        };
        let mut lo = day_start(&s.time_zone, newest, DAYS - 1);
        if items.len() > limit {
            lo = lo.max(items[limit - 1].0);
        }
        lo = lo.max(looked.map_or(i64::MIN, |t| t + 1));
        lo = lo.max(q.since_ns.unwrap_or(i64::MIN));
        let hi = q.until_ns.unwrap_or(i64::MAX).min(newest + 1);
        items.retain(|x| x.0 >= lo);

        // The rest, counted between them.
        let mut edges: Vec<i64> = items.iter().map(|x| x.0).collect();
        edges.extend(midnights(&s.time_zone, lo, hi));
        edges.push(lo);
        edges.sort_unstable_by_key(|&t| std::cmp::Reverse(t));
        edges.dedup();
        let others = connected(&PacketQuery {
            since_ns: Some(lo),
            until_ns: Some(hi),
            limit: usize::MAX,
            ..q.clone()
        })?;
        let mut until = hi;
        for since in edges {
            if since >= until {
                continue;
            }
            let gap = PacketQuery {
                since_ns: Some(since),
                until_ns: Some(until),
                ..q.clone()
            };
            let mut runs: Vec<(&str, Run)> = Vec::new();
            for (what, kind) in &many {
                if let Some(r) = ix.run(*what, &gap).map_err(db_err)? {
                    runs.push((kind, r));
                }
            }
            let here: Vec<&Connected> = others
                .iter()
                .filter(|p| (since..until).contains(&p.time_ns))
                .collect();
            runs.extend(run(&here).map(|r| ("packets", r)));
            for (kind, r) in runs {
                let mut v = serde_json::json!(r);
                v["type"] = kind.into();
                // After whatever starts at the same moment, which bounds it.
                items.push((r.end_ns, v));
            }
            until = since;
        }
        items.sort_by_key(|x| std::cmp::Reverse(x.0));

        // Is there anything older?
        let older = PacketQuery {
            until_ns: Some(lo),
            limit: 1,
            ..q.clone()
        };
        let mut more = parts.data && !ix.data(&[], &older).map_err(db_err)?.is_empty()
            || sessions.iter().any(|x| session_fits(x, &mail, &older))
            || !connected(&PacketQuery {
                limit: 1000,
                ..older.clone()
            })?
            .is_empty();
        for (what, _) in &many {
            more = more || ix.newest(*what, &older).map_err(db_err)?.is_some();
        }
        Ok(Json(serde_json::json!({
            "items": items.into_iter().map(|x| x.1).collect::<Vec<_>>(),
            "next_before": more.then(|| lo.to_string()),
        })))
    })
    .await
}

/// What was heard when, for the chart above the list: `lanes` with a `kind`
/// each. The many are counted per `step_ms` (`counts`: `[start_ms, n]`), the
/// others listed (`spans`: `[start_ms, end_ms]`).
pub(crate) async fn data_timeline(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<DataParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let parts = Parts::of(&s.caller(&headers).await?)?;
    blocking(move || {
        const MS: i64 = 1_000_000;
        let ix = s.index()?;
        let mut q = p.query(Index::TIMELINE_MAX);
        let until = q.until_ns.unwrap_or_else(now_ns);
        let since = q.since_ns.unwrap_or(until - 86_400_000 * MS).min(until);
        (q.since_ns, q.until_ns) = (Some(since), Some(until));
        // Fine enough for a wide screen.
        let step = ((until - since) / 240).max(60_000 * MS);
        let mut lanes = Vec::new();
        let mut counted = |kind: &str, counts: Vec<(i64, i64)>| {
            let counts: Vec<_> = counts.iter().map(|&(t, n)| [t / MS, n]).collect();
            lanes.push(serde_json::json!({ "kind": kind, "counts": counts }));
        };
        for (what, kind) in parts.many() {
            counted(kind, ix.counts(what, &q, step).map_err(db_err)?);
        }
        if parts.packets {
            let mut by_step = std::collections::BTreeMap::new();
            for p in ix.connected(&q).map_err(db_err)? {
                *by_step.entry(p.time_ns / step * step).or_insert(0) += 1;
            }
            counted("packets", by_step.into_iter().collect());
        }
        let mut listed = |kind: &str, spans: Vec<[i64; 2]>| {
            lanes.push(serde_json::json!({ "kind": kind, "spans": spans }));
        };
        if parts.winlink {
            let mail = winlink::mail(&ix)?;
            let spans = mail.sessions.iter().filter(|x| !x.transfers.is_empty());
            let spans = spans.filter(|x| session_fits(x, &mail, &q));
            listed(
                "winlink",
                spans.map(|x| [x.start_ns / MS, x.end_ns / MS]).collect(),
            );
        }
        if parts.data {
            for kind in KINDS {
                let rows = ix.data(&[kind], &q).map_err(db_err)?;
                if rows.is_empty() && *kind != "picture" {
                    continue;
                }
                let spans = rows.iter().map(|d| [d.start_ns / MS, d.end_ns / MS]);
                listed(kind, spans.collect());
            }
        }
        Ok(Json(serde_json::json!({
            "since_ms": since / MS,
            "until_ms": until / MS,
            "step_ms": step / MS,
            "lanes": lanes,
        })))
    })
    .await
}

pub(crate) async fn get_data(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::DATA_VIEW)?;
    let mail = c.has(perm::WINLINK_VIEW);
    blocking(move || {
        let d = s.index()?.data_by_id(id).map_err(db_err)?;
        d.map(|d| Json(data_json_whole(&s.base, &d, mail)))
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such data".into()))
    })
    .await
}

/// How far behind the decoder is.
pub(crate) async fn data_queue(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<scanner_store::data::Queue>, ApiError> {
    s.caller(&headers).await?.require(perm::DATA_VIEW)?;
    blocking(move || Ok(Json(s.index()?.decode_queue().map_err(db_err)?))).await
}

pub(crate) async fn data_image(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<Response, ApiError> {
    let caller = s.caller(&headers).await?;
    caller.require(perm::DATA_VIEW)?;
    if s.egress_level(caller.class) == egress::Level::Spent {
        return Err(budget_spent());
    }
    let root = s.recordings.clone();
    let none = |m: &'static str| ApiError(StatusCode::NOT_FOUND, m.into());
    let path = blocking(move || s.index()?.data_by_id(id).map_err(db_err))
        .await?
        .and_then(|d| d.file_path)
        .filter(|p| inside(p))
        .ok_or_else(|| none("no such picture"))?;
    let bytes = tokio::fs::read(root.join(path))
        .await
        .map_err(|_| none("the picture's file is missing"))?;
    // As recordings: only the viewer's own browser keeps it.
    Ok((
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "private, max-age=3600"),
        ],
        bytes,
    )
        .into_response())
}
