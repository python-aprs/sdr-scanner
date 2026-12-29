//! Live status, the watched channels, and lockouts and priorities set with
//! one click. Editing the channel list itself is in [`crate::channel_list`].

use super::*;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelEdit {
    locked_out: Option<bool>,
    priority: Option<bool>,
}

pub(crate) fn settings_err(e: scanner_store::settings::SettingsError) -> ApiError {
    if let scanner_store::settings::SettingsError::Conflict(_) = e {
        return ApiError(StatusCode::CONFLICT, e.to_string().into());
    }
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "settings database error".into(),
    )
}

impl AppState {
    pub(crate) fn settings(&self) -> Result<Arc<Settings>, ApiError> {
        self.settings.clone().ok_or(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "channel settings can't be changed on this scanner".into(),
        ))
    }

    /// Hand the full override list to the DSP thread and wait until it has
    /// applied it (so the next channel list reflects the change).
    async fn apply_overrides(&self, settings: Arc<Settings>) -> Result<(), ApiError> {
        let list = blocking(move || settings.overrides().map_err(settings_err)).await?;
        self.tell_scanner(|done| Control::Overrides { list, done })
            .await
    }

    /// Send the DSP thread a command and wait until it has done it.
    pub(crate) async fn tell_scanner(
        &self,
        command: impl FnOnce(tokio::sync::oneshot::Sender<()>) -> Control,
    ) -> Result<(), ApiError> {
        self.channels_rev.fetch_add(1, Relaxed);
        let Some(tx) = &self.control else {
            return Ok(());
        };
        let (done, rx) = tokio::sync::oneshot::channel();
        tx.send(command(done)).map_err(|_| {
            ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "the scanner has stopped".into(),
            )
        })?;
        let r = tokio::time::timeout(std::time::Duration::from_secs(3), rx).await;
        // Whoever fetched the channels while this was going on has old ones.
        self.channels_rev.fetch_add(1, Relaxed);
        match r {
            Ok(Ok(())) => Ok(()),
            _ => Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "saved, but the scanner didn't confirm it in time".into(),
            )),
        }
    }

    pub(crate) fn channel_at(&self, freq_hz: i64) -> Option<ChannelInfo> {
        self.channels.read().ok().and_then(|g| {
            g.iter()
                .find(|c| scanner_core::config::same_freq(c.freq_hz, freq_hz as f64))
                .cloned()
        })
    }
}

/// Lock out a frequency or make it a priority channel, or undo either.
/// Priority needs a watched channel there; a lockout can go anywhere in the
/// capture (an off-grid signal or a birdie) and then covers +/- 5 kHz.
pub(crate) async fn edit_channel(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    UrlPath(freq_hz): UrlPath<i64>,
    Json(req): Json<ChannelEdit>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::CHANNELS_EDIT, &headers)?;
    let settings = s.settings()?;
    if req.locked_out.is_none() && req.priority.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "send locked_out and/or priority".into(),
        ));
    }
    let watched = s.channel_at(freq_hz).filter(|c| c.kind != "lockout");
    if req.priority.is_some() && watched.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "priority can only be set on a watched channel".into(),
        ));
    }
    let snap = s.status.read().map(|g| g.clone()).unwrap_or_default();
    let half = snap.sample_rate * 0.45;
    if watched.is_none()
        && snap.sample_rate > 0.0
        && (freq_hz as f64 - snap.center_freq_hz).abs() > half
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "that frequency is outside what the radio receives".into(),
        ));
    }
    let actor = c.actor();
    let (st, a2) = (settings.clone(), actor.clone());
    let o = blocking(move || {
        st.set(freq_hz, req.locked_out, req.priority, now_ns(), &a2)
            .map_err(settings_err)
    })
    .await?;
    if let Some(auth) = &s.auth {
        let what = [
            req.locked_out
                .map(|l| if l { "locked out" } else { "unlocked" }),
            req.priority
                .map(|p| if p { "priority on" } else { "priority off" }),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        auth.audit(
            now_ns(),
            &actor,
            "channel_changed",
            &format!("{:.4} MHz {what}", freq_hz as f64 / 1e6),
            &client,
        );
    }
    s.apply_overrides(settings).await?;
    Ok(Json(serde_json::json!({
        "override": o,
        "channel": s.channel_at(freq_hz),
    })))
}

pub(crate) async fn reset_channel(
    State(s): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    UrlPath(freq_hz): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::CHANNELS_EDIT, &headers)?;
    let settings = s.settings()?;
    let st = settings.clone();
    if !blocking(move || st.clear(freq_hz).map_err(settings_err)).await? {
        return Err(ApiError(StatusCode::NOT_FOUND, "no override there".into()));
    }
    if let Some(auth) = &s.auth {
        auth.audit(
            now_ns(),
            &c.actor(),
            "channel_reset",
            &format!("{:.4} MHz", freq_hz as f64 / 1e6),
            &client,
        );
    }
    s.apply_overrides(settings).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn channels(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChannelInfo>>, ApiError> {
    let c = s.caller(&headers).await?;
    // The other pages name frequencies from this list.
    c.require_any(&[
        perm::CHANNELS_VIEW,
        perm::LIVE_VIEW,
        perm::RECORDINGS_VIEW,
        perm::NETS_VIEW,
        perm::PACKETS_VIEW,
        perm::FT8_VIEW,
        perm::DATA_VIEW,
    ])?;
    let mut list = s.channels.read().map(|g| g.clone()).unwrap_or_default();
    if !c.has(perm::CHANNELS_VIEW) {
        list.retain(|ch| ch.kind != "lockout");
        for ch in &mut list {
            ch.overridden = false;
            ch.spur = false;
            ch.sites.clear();
        }
    }
    if !c.signed_in() {
        channel_list::hide_repeaterbook(&s, &mut list).await?;
    }
    Ok(Json(list))
}

pub(crate) async fn status(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<LiveStatus>, ApiError> {
    s.caller(&headers).await?.require(perm::LIVE_VIEW)?;
    let snap = s.status.read().map(|g| g.clone()).unwrap_or_default();
    Ok(Json(snap))
}
