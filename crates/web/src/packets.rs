//! Decoded packets and FT8 messages: lists and the packet timeline.

use super::*;

/// Query string for the packet list and timeline. Frequencies in Hz, times
/// as Unix seconds, `q` text the packet contains (any case).
#[derive(Debug, Default, Deserialize)]
pub(crate) struct PacketParams {
    freq_min: Option<f64>,
    freq_max: Option<f64>,
    since: Option<f64>,
    until: Option<f64>,
    q: Option<String>,
    /// Only packets sent without a connection, such as APRS (`true`), or
    /// only the others (`false`).
    ui: Option<bool>,
    /// Only those sent with this: `packet` (packet radio), `Modem73`,
    /// `VARA FM`.
    modem: Option<String>,
    before_id: Option<i64>,
    after_id: Option<i64>,
    limit: Option<usize>,
}

pub(crate) fn packet_query(p: PacketParams, default_limit: usize) -> PacketQuery {
    PacketQuery {
        freq_min: p.freq_min,
        freq_max: p.freq_max,
        since_ns: p.since.map(|t| (t * 1e9) as i64),
        until_ns: p.until.map(|t| (t * 1e9) as i64),
        text: p.q.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
        ui: p.ui,
        modem: p.modem,
        before_id: p.before_id,
        after_id: p.after_id,
        limit: p.limit.unwrap_or(default_limit),
    }
}

pub(crate) async fn list_packets(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<PacketParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::PACKETS_VIEW)?;
    let q = packet_query(p, 100);
    let limit = q.limit.clamp(1, 1000);
    let rows = blocking(move || s.index()?.packets(&q).map_err(db_err)).await?;
    let next = (rows.len() == limit)
        .then(|| rows.last().map(|r| r.id))
        .flatten();
    Ok(Json(
        serde_json::json!({ "items": rows, "next_before_id": next }),
    ))
}

/// When and where the packets matching the list's filters were heard, for
/// the timeline above the packets table: rows as [`timeline_json`] gives
/// them, each `secs` 0 unless merged.
pub(crate) async fn packets_timeline(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<PacketParams>,
    UrlQuery(t): UrlQuery<TimelineParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::PACKETS_VIEW)?;
    let q = packet_query(p, 2000);
    let limit = q.limit.clamp(1, Index::TIMELINE_MAX);
    let cursor = s.cursor_ms(None);
    let spans = blocking(move || s.index()?.packet_timeline(&q).map_err(db_err)).await?;
    Ok(Json(timeline_json(spans, limit, t.merge, cursor)))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Ft8Params {
    before_id: Option<i64>,
    limit: Option<usize>,
    call: Option<String>,
    since: Option<f64>,
    until: Option<f64>,
}

pub(crate) async fn list_ft8(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<Ft8Params>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::FT8_VIEW)?;
    let limit = p.limit.unwrap_or(100);
    let call = p
        .call
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    let ns = |t: Option<f64>| t.map(|t| (t * 1e9) as i64);
    let times = (ns(p.since), ns(p.until));
    let rows = blocking(move || {
        s.index()?
            .ft8(p.before_id, call.as_deref(), times, limit)
            .map_err(db_err)
    })
    .await?;
    let next = (rows.len() == limit.clamp(1, 1000))
        .then(|| rows.last().map(|r| r.id))
        .flatten();
    Ok(Json(
        serde_json::json!({ "items": rows, "next_before_id": next }),
    ))
}
