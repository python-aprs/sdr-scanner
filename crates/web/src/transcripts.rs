//! Transcripts: asking for them, and reading them as JSON or SubRip.

use super::*;
use scanner_store::transcripts::srt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptRequest {
    ids: Vec<i64>,
    /// Carry on along the QSO: transcribe each new over that joins it.
    #[serde(default)]
    follow: bool,
}

/// Ask for recordings' transcripts (each costs an API call).
pub(crate) async fn request_transcripts(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(req): Json<TranscriptRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::TRANSCRIPTS_REQUEST, &headers)?;
    let Some(t) = s.transcriber.clone() else {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "transcription isn't set up on this scanner (no MISTRAL_API_KEY)".into(),
        ));
    };
    if req.ids.is_empty() || req.ids.len() > 2000 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "1 to 2000 ids".into()));
    }
    let n = req.ids.len();
    let first = req.ids[0];
    let s2 = s.clone();
    let queued = blocking(move || {
        s2.index()?
            .request_transcripts(&req.ids, req.follow, now_ns())
            .map_err(db_err)
    })
    .await?;
    t.wake();
    if let Some(auth) = &s.auth {
        auth.audit(
            now_ns(),
            &c.actor(),
            "transcripts_requested",
            &format!(
                "#{first} and {} more{}",
                n - 1,
                if req.follow { ", following" } else { "" }
            ),
            &client,
        );
    }
    Ok(Json(serde_json::json!({ "queued": queued })))
}

#[derive(Deserialize)]
pub(crate) struct TranscriptIds {
    /// Comma-separated recording ids.
    ids: String,
}

/// Transcripts of these recordings (ones never asked for are left out):
/// `status`, `text`, `segments` (`start`/`end` seconds into the recording).
pub(crate) async fn list_transcripts(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<TranscriptIds>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::TRANSCRIPTS_VIEW)?;
    let ids: Vec<i64> = p
        .ids
        .split(',')
        .filter_map(|x| x.trim().parse().ok())
        .take(2000)
        .collect();
    let items = blocking(move || s.index()?.transcripts(&ids).map_err(db_err)).await?;
    Ok(Json(serde_json::json!({ "items": items })))
}

/// One recording's transcript as a SubRip (`.srt`) file.
pub(crate) async fn get_srt(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<Response, ApiError> {
    s.caller(&headers).await?.require(perm::TRANSCRIPTS_VIEW)?;
    let t = blocking(move || s.index()?.transcripts(&[id]).map_err(db_err)).await?;
    let Some(t) = t.into_iter().find(|t| t.status == "done") else {
        return Err(ApiError(StatusCode::NOT_FOUND, "no transcript".into()));
    };
    let mut h = HeaderMap::new();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-subrip; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"recording-{id}.srt\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok((h, srt(&t.segments, 0.0, 1)).into_response())
}
