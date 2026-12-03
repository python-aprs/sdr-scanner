//! QSOs: the recordings grouped into conversations (see
//! [`scanner_store::qso`]), a window of time at a time.

use super::*;
use scanner_store::qso;

/// Query string the QSO list adds to the recordings list's filters.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct QsoParams {
    /// The window ends here (Unix seconds; default now, or the list's
    /// `until`): paging back is asking with the last answer's `next_before`.
    pub before: Option<f64>,
    /// The window's length (default 12, 1 to 168).
    pub hours: Option<f64>,
    /// Seconds between overs that still continue a QSO (default 60).
    pub gap: Option<f64>,
    /// Include lone overs (default false).
    pub orphans: Option<bool>,
}

/// How far around the window calls are read, so a QSO that runs across
/// its edges is whole: one that starts before the window belongs to an
/// older page, one that starts in it is kept with all its overs.
const MARGIN_NS: i64 = 3 * 3600 * 1_000_000_000;

#[derive(Serialize)]
struct QsoJson {
    /// Its first over's lowest recording id.
    id: i64,
    start_ms: i64,
    end_ms: i64,
    /// Busiest first.
    freqs: Vec<f64>,
    talk_secs: f64,
    orphan: bool,
    /// Oldest first.
    takes: Vec<TakeJson>,
}

#[derive(Serialize)]
struct TakeJson {
    /// The strongest recording of the over.
    rec: Option<Recording>,
    /// The same over on other frequencies, weaker: `[id, freq_hz, snr_db]`.
    alts: Vec<(i64, f64, Option<f64>)>,
}

/// QSOs that start in a window of time, newest first, from the recordings
/// matching the list's filters. Each over carries its strongest recording
/// in full; its copies on linked frequencies come as ids to fetch when
/// wanted. `next_before` is where the next older window ends (null when
/// there's nothing older), and `cursor` is the list's.
pub(crate) async fn list_qsos(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<ListParams>,
    UrlQuery(w): UrlQuery<QsoParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(s.public.recordings)?;
    let mut q = list_query(p, 0);
    let now = now_ns();
    let end = [w.before.map(|t| (t * 1e9) as i64), q.until_ns, Some(now)]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(now);
    let hours = w.hours.unwrap_or(12.0).clamp(1.0, 168.0);
    let start = (end - (hours * 3600e9) as i64).max(q.since_ns.unwrap_or(i64::MIN));
    let filter_since = q.since_ns;
    q.since_ns = Some(start - MARGIN_NS).max(filter_since);
    q.until_ns = Some(end + MARGIN_NS).min(q.until_ns.or(Some(i64::MAX)));
    q.before_id = None;
    q.after_id = None;
    let params = qso::Params {
        gap_secs: w.gap.unwrap_or(60.0).clamp(0.0, 3600.0),
        links: s.channels.read().map_or_else(
            |_| Vec::new(),
            |ch| {
                ch.iter()
                    .filter_map(|c| Some((c.freq_hz, c.pair_hz?)))
                    .collect()
            },
        ),
        ..qso::Params::default()
    };
    let orphans = w.orphans.unwrap_or(false);
    let (items, older, open) = blocking(move || {
        let ix = s.index()?;
        let ids = s.dmr_ids();
        add_callsign_ids(&mut q, ids.as_ref());
        let open = ix.open_since_ns().map_err(db_err)?;
        let calls = ix.qso_calls(&q).map_err(db_err)?;
        let snr: std::collections::HashMap<i64, (f64, Option<f64>)> = calls
            .iter()
            .map(|c| (c.id, (c.freq_hz, c.snr_db)))
            .collect();
        let qsos: Vec<qso::Qso> = qso::group(&calls, &params)
            .into_iter()
            .filter(|g| g.start_ns >= start && g.start_ns < end && (orphans || !g.is_orphan()))
            .collect();
        let best: Vec<i64> = qsos
            .iter()
            .flat_map(|g| g.takes.iter().map(|t| t.ids[0]))
            .collect();
        let mut rows: std::collections::HashMap<i64, Row> = ix
            .rows(&best)
            .map_err(db_err)?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        let items: Vec<QsoJson> = qsos
            .into_iter()
            .map(|g| QsoJson {
                id: g.takes[0].ids.iter().copied().min().unwrap_or(g.id),
                start_ms: g.start_ns / 1_000_000,
                end_ms: g.end_ns / 1_000_000,
                freqs: g.freqs.iter().map(|f| f.round()).collect(),
                talk_secs: (g.talk_secs * 10.0).round() / 10.0,
                orphan: g.is_orphan(),
                takes: g
                    .takes
                    .iter()
                    .map(|t| TakeJson {
                        rec: rows.remove(&t.ids[0]).map(|r| recording(r, ids.as_ref())),
                        alts: t.ids[1..]
                            .iter()
                            .map(|id| {
                                let (f, snr) = snr.get(id).copied().unwrap_or_default();
                                (*id, f.round(), snr.map(|s| (s * 10.0).round() / 10.0))
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect();
        let older = filter_since.is_none_or(|f| start > f)
            && ix
                .oldest_complete_ns()
                .map_err(db_err)?
                .is_some_and(|o| o < start);
        Ok((items, older, open))
    })
    .await?;
    Ok(Json(serde_json::json!({
        "items": items,
        "since": start as f64 / 1e9,
        "until": end as f64 / 1e9,
        "next_before": older.then_some(start as f64 / 1e9),
        "cursor": cursor_ms(open),
    })))
}
