//! Recordings: the list, its timeline, one recording, starring, deleting and
//! its audio.

use super::*;

/// Query string for the recordings list. Frequencies in Hz, times as Unix
/// seconds.
#[derive(Debug, Default, Deserialize)]
pub struct ListParams {
    pub freq_min: Option<f64>,
    pub freq_max: Option<f64>,
    pub since: Option<f64>,
    pub until: Option<f64>,
    pub min_secs: Option<f64>,
    /// Exact tone label: `100.0` or `D023N`.
    pub tone: Option<String>,
    /// DTMF digits the recording must contain; `any` for any digits.
    pub dtmf: Option<String>,
    /// Text the recording's CW (Morse) must contain, any case; `any` for
    /// any CW.
    pub cw: Option<String>,
    /// Only starred (`true`) or unstarred (`false`) recordings.
    pub starred: Option<bool>,
    /// Digital calls to this talkgroup or radio id.
    pub dst_id: Option<i64>,
    /// Digital calls from this radio id.
    pub src_id: Option<i64>,
    /// System Fusion, D-STAR or DMR calls from this callsign (DMR through
    /// the radio ids registered to it).
    pub callsign: Option<String>,
    pub before_id: Option<i64>,
    /// Paging toward newer: the `limit` calls after this id, nearest first
    /// in time (the answer is newest first all the same).
    pub after_id: Option<i64>,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct Recording {
    #[serde(flatten)]
    row: Row,
    #[serde(flatten)]
    names: DmrNames,
    /// The Opus copy when there is one, else the WAV.
    audio_url: String,
    /// Always the WAV.
    wav_url: String,
}

/// Who a DMR call's ids are, from `dmr_ids.sqlite` (see
/// [`scanner_store::dmr_ids`]). Each is left out when unknown, or when no
/// id lists have been imported.
#[derive(Debug, Default, Serialize)]
pub(crate) struct DmrNames {
    /// The calling radio's registration (radioid.net).
    #[serde(skip_serializing_if = "Option::is_none")]
    src_user: Option<DmrUser>,
    /// A group call's talkgroup name (PNWDigital's, else BrandMeister's).
    #[serde(skip_serializing_if = "Option::is_none")]
    talkgroup: Option<Talkgroup>,
    /// A private call's called radio.
    #[serde(skip_serializing_if = "Option::is_none")]
    dst_user: Option<DmrUser>,
}

/// The parts of a recording that need a permission of their own.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sees {
    tones: bool,
    dtmf: bool,
    pub(crate) transcripts: bool,
}

impl Sees {
    pub(crate) fn of(c: &Caller) -> Self {
        Sees {
            tones: c.has(perm::TONES_VIEW),
            dtmf: c.has(perm::DTMF_VIEW),
            transcripts: c.has(perm::TRANSCRIPTS_VIEW),
        }
    }

    /// Refuse a filter on something the caller can't see: what it finds
    /// would tell.
    pub(crate) fn check_filters(self, p: &ListParams) -> Result<(), ApiError> {
        let set = |f: &Option<String>| f.as_deref().is_some_and(|t| !t.trim().is_empty());
        for (used, may, key) in [
            (set(&p.tone), self.tones, perm::TONES_VIEW),
            (set(&p.dtmf), self.dtmf, perm::DTMF_VIEW),
        ] {
            if used && !may {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    format!("that filter needs the permission {key}").into(),
                ));
            }
        }
        Ok(())
    }
}

pub(crate) fn recording(mut r: Row, ids: Option<&DmrIds>, sees: Sees) -> Recording {
    if !sees.tones {
        r.tone = None;
    }
    if !sees.dtmf {
        r.dtmf = None;
    }
    if !sees.transcripts {
        r.transcript = None;
    }
    let names = ids.map(|ids| dmr_names(&r, ids)).unwrap_or_default();
    Recording {
        audio_url: format!("/api/v1/recordings/{}/audio", r.id),
        wav_url: format!("/api/v1/recordings/{}/audio?format=wav", r.id),
        names,
        row: r,
    }
}

pub(crate) fn dmr_names(r: &Row, ids: &DmrIds) -> DmrNames {
    let id = |n: Option<i64>| n.and_then(|n| u32::try_from(n).ok());
    // A lookup that fails just leaves the name out.
    let user = |n| id(n).and_then(|n| ids.user(n).ok().flatten());
    let private = r.call_type.as_deref() == Some("private");
    DmrNames {
        src_user: user(r.src_id),
        talkgroup: (!private)
            .then(|| id(r.dst_id).and_then(|n| ids.talkgroup(n).ok().flatten()))
            .flatten(),
        dst_user: private.then(|| user(r.dst_id)).flatten(),
    }
}

#[derive(Deserialize)]
pub(crate) struct AudioParams {
    /// `wav`, `opus` or `amb` (a digital call's raw voice frames); left
    /// out, the Opus copy if there is one.
    format: Option<String>,
}

pub(crate) fn list_query(p: ListParams, default_limit: usize) -> Query {
    Query {
        freq_min: p.freq_min,
        freq_max: p.freq_max,
        since_ns: p.since.map(|t| (t * 1e9) as i64),
        until_ns: p.until.map(|t| (t * 1e9) as i64),
        min_secs: p.min_secs,
        tone: p.tone.filter(|t| !t.is_empty()),
        dtmf: p
            .dtmf
            .map(|d| d.trim().to_ascii_uppercase())
            .filter(|d| !d.is_empty())
            .map(|d| if d == "ANY" { String::new() } else { d }),
        cw: p
            .cw
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .map(|c| if c == "ANY" { String::new() } else { c }),
        starred: p.starred,
        dst_id: p.dst_id,
        src_id: p.src_id,
        callsign: p
            .callsign
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty()),
        callsign_ids: Vec::new(),
        before_id: p.before_id,
        after_id: p.after_id,
        limit: p.limit.unwrap_or(default_limit),
    }
}

/// A callsign search also finds DMR calls from the radio ids registered to
/// that callsign.
pub(crate) fn add_callsign_ids(q: &mut Query, ids: Option<&DmrIds>) {
    if let (Some(c), Some(ids)) = (&q.callsign, ids) {
        q.callsign_ids = ids.ids_for_callsign(c).unwrap_or_default();
    }
}

pub(crate) async fn list_recordings(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<ListParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::RECORDINGS_VIEW)?;
    let sees = Sees::of(&c);
    sees.check_filters(&p)?;
    let mut q = list_query(p, 100);
    let (items, next, open) = blocking(move || {
        let ix = s.index()?;
        let ids = s.dmr_ids();
        add_callsign_ids(&mut q, ids.as_ref());
        let open = ix.open_since_ns().map_err(db_err)?;
        let rows = ix.search(&q).map_err(db_err)?;
        let next = rows.last().map(|r| r.id);
        let items: Vec<Recording> = rows
            .into_iter()
            .map(|r| recording(r, ids.as_ref(), sees))
            .collect();
        Ok((items, next, open))
    })
    .await?;
    // `cursor`: as the timeline's, for fetching only what's new.
    Ok(Json(
        serde_json::json!({ "items": items, "next_before_id": next, "cursor": cursor_ms(open) }),
    ))
}

/// Query string the two timelines add to their list's filters.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct TimelineParams {
    /// Run calls on one frequency together when the next starts within this
    /// many seconds of the last one's end: about a pixel or two of the
    /// chart, so a long window stays a small response.
    pub(crate) merge: Option<f64>,
}

/// How far back a browser that has cached a timeline must ask again
/// (`since`) to be sure it has every row: rows that start before this are
/// final. A transmission only becomes a row when it ends, and its tags
/// follow its completion by a moment, so this is a little before the
/// earliest one still open, or before now.
pub(crate) const SETTLE_MS: i64 = 120_000;

pub(crate) fn cursor_ms(open_since_ns: Option<i64>) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    open_since_ns.map_or(now, |ns| now.min(ns / 1_000_000)) - SETTLE_MS
}

/// Timeline rows as the browser takes them: `[id, freq_hz, start_ms, secs,
/// count]`, `count` being how many calls (or packets) a merged row holds,
/// its id the newest one's. `truncated` says the limit cut off older ones.
/// `cursor` (Unix ms) is where a later request for only what's new should
/// start (`since`); rows from there on replace the ones the browser has.
pub(crate) fn timeline_json(
    spans: Vec<Span>,
    limit: usize,
    merge: Option<f64>,
    cursor: i64,
) -> serde_json::Value {
    let truncated = spans.len() == limit;
    let rows: Vec<(Span, u32)> = match merge {
        Some(gap) if gap.is_finite() && gap >= 0.0 => merge_spans(&spans, gap),
        _ => spans.into_iter().map(|s| (s, 1)).collect(),
    };
    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(sp, n)| {
            serde_json::json!([
                sp.id,
                sp.freq_hz.round() as i64,
                sp.start_ns / 1_000_000,
                (sp.secs * 10.0).round() / 10.0,
                n
            ])
        })
        .collect();
    serde_json::json!({ "items": items, "truncated": truncated, "cursor": cursor })
}

/// When and where the recordings matching the list's filters were, for the
/// timeline above the recordings table. Compact, since it can be thousands
/// of rows (`limit` default 2000, at most [`Index::TIMELINE_MAX`]); see
/// [`timeline_json`] and [`TimelineParams`].
pub(crate) async fn recordings_timeline(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<ListParams>,
    UrlQuery(t): UrlQuery<TimelineParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::RECORDINGS_VIEW)?;
    Sees::of(&c).check_filters(&p)?;
    let mut q = list_query(p, 2000);
    let limit = q.limit.clamp(1, Index::TIMELINE_MAX);
    let (spans, open) = blocking(move || {
        let ix = s.index()?;
        add_callsign_ids(&mut q, s.dmr_ids().as_ref());
        // The open rows first: one that completes in between is then
        // either in the rows or still after the cursor.
        let open = ix.open_since_ns().map_err(db_err)?;
        Ok((ix.timeline(&q).map_err(db_err)?, open))
    })
    .await?;
    Ok(Json(timeline_json(spans, limit, t.merge, cursor_ms(open))))
}

/// The registrations of every radio id heard making a DMR call, as a
/// `users.csv` in radioid.net's layout. Ids nobody registered are left out.
pub(crate) async fn heard_dmr_users(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    s.caller(&headers).await?.require(perm::RECORDINGS_VIEW)?;
    let csv = blocking(move || {
        let Some(ids) = s.dmr_ids() else {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "no DMR id lists on this scanner (see scanner dmr-ids import)".into(),
            ));
        };
        let heard = s.index()?.dmr_callers().map_err(db_err)?;
        let users = ids.users(&heard).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DMR id database error".into(),
            )
        })?;
        Ok(scanner_store::dmr_ids::users_csv(
            heard.iter().filter_map(|id| users.get(id)),
        ))
    })
    .await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"users.csv\"",
            ),
            // Cloudflare keeps a `.csv` by its extension unless told not to,
            // and would hand it to callers who may not see it.
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        csv,
    )
        .into_response())
}

pub(crate) async fn get_recording(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::RECORDINGS_VIEW)?;
    let sees = Sees::of(&c);
    let rec = blocking(move || {
        let row = s.index()?.get(id).map_err(db_err)?;
        Ok(row.map(|r| recording(r, s.dmr_ids().as_ref(), sees)))
    })
    .await?;
    match rec {
        Some(r) => Ok(Json(serde_json::to_value(r).unwrap_or_default())),
        None => Err(ApiError(StatusCode::NOT_FOUND, "no such recording".into())),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordingEdit {
    starred: bool,
}

/// Star or unstar a recording. Starred recordings are never
/// deleted by retention.
pub(crate) async fn edit_recording(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
    Json(req): Json<RecordingEdit>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::RECORDINGS_STAR, &headers)?;
    let s2 = s.clone();
    let row = blocking(move || {
        let ix = s2.index()?;
        if !ix.set_starred(id, req.starred).map_err(db_err)? {
            return Ok(None);
        }
        ix.get(id).map_err(db_err)
    })
    .await?
    .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such recording".into()))?;
    if let Some(auth) = &s.auth {
        auth.audit(
            now_ns(),
            &c.actor(),
            if req.starred {
                "recording_starred"
            } else {
                "recording_unstarred"
            },
            &format!("#{id} {:.4} MHz", row.freq_hz / 1e6),
            &client,
        );
    }
    Ok(Json(
        serde_json::to_value(recording(row, s.dmr_ids().as_ref(), Sees::of(&c)))
            .unwrap_or_default(),
    ))
}

/// Delete a recording's files and its row, starred or not.
pub(crate) async fn delete_recording(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    use scanner_store::retention::DeleteError;
    let c = s.caller(&headers).await?;
    c.require_write(perm::RECORDINGS_DELETE, &headers)?;
    let s2 = s.clone();
    let (freq, freed) = blocking(move || {
        let ix = s2.index()?;
        let freq = ix.get(id).map_err(db_err)?.map(|r| r.freq_hz);
        match scanner_store::retention::delete_recording(&s2.recordings, &ix, id) {
            Ok(n) => Ok((freq.unwrap_or_default(), n)),
            Err(DeleteError::NotFound) => {
                Err(ApiError(StatusCode::NOT_FOUND, "no such recording".into()))
            }
            Err(e @ DeleteError::Recording) => {
                Err(ApiError(StatusCode::CONFLICT, e.to_string().into()))
            }
            Err(DeleteError::Index(e)) => Err(db_err(e)),
        }
    })
    .await?;
    if let Some(u) = &s.storage {
        u.released(freed);
    }
    if let Some(auth) = &s.auth {
        auth.audit(
            now_ns(),
            &c.actor(),
            "recording_deleted",
            &format!("#{id} {:.4} MHz", freq / 1e6),
            &client,
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The recording's audio, with single-range support so browsers can seek.
pub(crate) async fn get_audio(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
    UrlQuery(p): UrlQuery<AudioParams>,
) -> Result<Response, ApiError> {
    let caller = s.caller(&headers).await?;
    caller.require(perm::RECORDINGS_PLAY)?;
    if s.egress_level(caller.class) == egress::Level::Spent {
        return Err(budget_spent());
    }
    let want_amb = p.format.as_deref() == Some("amb");
    let want_opus = match p.format.as_deref() {
        None | Some("amb") => None,
        Some("wav") => Some(false),
        Some("opus") => Some(true),
        Some(_) => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "format is wav, opus or amb".into(),
            ));
        }
    };
    let root = s.recordings.clone();
    let row = blocking(move || s.index()?.get(id).map_err(db_err)).await?;
    let Some(row) = row.filter(|r| r.status == "complete") else {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such recording".into()));
    };
    let amb = scanner_store::recorder::amb_path(&row.wav_path);
    let (path, mime) = match (want_opus, row.opus_path.as_deref()) {
        _ if want_amb => {
            if row.amb_bytes.is_none() {
                return Err(ApiError(StatusCode::NOT_FOUND, "no voice frames".into()));
            }
            (amb.as_str(), "application/octet-stream")
        }
        (Some(false), _) | (None, None) => (row.wav_path.as_str(), "audio/wav"),
        (Some(true) | None, Some(p)) => (p, "audio/ogg; codecs=opus"),
        (Some(true), None) => {
            return Err(ApiError(StatusCode::NOT_FOUND, "no Opus copy".into()));
        }
    };
    // Paths in the index are relative and written by the recorder; refuse
    // anything that could step outside the recordings folder.
    let rel = std::path::Path::new(path);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such recording".into()));
    }
    let data = tokio::fs::read(root.join(rel))
        .await
        .map_err(|_| ApiError(StatusCode::NOT_FOUND, "audio file missing".into()))?;
    let total = data.len();
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_range(v, total));
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    // A finished recording never changes, but who may fetch it can, so
    // only the viewer's own browser keeps it, and not for long.
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    match range {
        Some((a, b)) => {
            let v = format!("bytes {a}-{b}/{total}");
            resp_headers.insert(header::CONTENT_RANGE, HeaderValue::from_str(&v).unwrap());
            Ok((
                StatusCode::PARTIAL_CONTENT,
                resp_headers,
                data[a..=b].to_vec(),
            )
                .into_response())
        }
        None => Ok((StatusCode::OK, resp_headers, data).into_response()),
    }
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n`, one range only.
pub(crate) fn parse_range(v: &str, total: usize) -> Option<(usize, usize)> {
    let spec = v.strip_prefix("bytes=")?;
    if spec.contains(',') || total == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: usize = n.parse().ok()?;
            (total.saturating_sub(n), total - 1)
        }
        (a, "") => (a.parse().ok()?, total - 1),
        (a, b) => (a.parse().ok()?, b.parse::<usize>().ok()?.min(total - 1)),
    };
    (start <= end && start < total).then_some((start, end))
}
