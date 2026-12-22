//! Disk and bandwidth use, for whoever runs the scanner.

use super::*;

/// Data sent this month and in earlier ones.
pub(crate) async fn egress_report(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::ADMIN_TRAFFIC)?;
    let current = s.egress.as_ref().map(|e| e.status());
    let settings = s.settings.clone();
    let history = blocking(move || {
        Ok(match settings {
            Some(st) => st.egress(12).map_err(settings_err)?,
            None => Vec::new(),
        })
    })
    .await?;
    Ok(Json(serde_json::json!({
        "current": current,
        "history": history,
    })))
}

/// Disk usage of the recordings, and the retention budget when there is one.
pub(crate) async fn storage(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.caller(&headers).await?.require(perm::ADMIN_STORAGE)?;
    let retention = s.storage.as_ref().map(|u| u.snapshot());
    let (used, oldest) = blocking(move || {
        let ix = s.index()?;
        Ok((
            ix.usage_bytes().map_err(db_err)?,
            ix.oldest_complete_ns().map_err(db_err)?,
        ))
    })
    .await?;
    Ok(Json(serde_json::json!({
        "used_bytes": used,
        "oldest_ns": oldest,
        "retention": retention,
    })))
}
