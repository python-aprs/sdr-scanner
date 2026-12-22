//! Web API built into the scanner binary (PLAN.md 3.5a).
//!
//! The browser UI ([`ui`]) and `/api/v1` with role guards.
//!
//! | Route | Needs |
//! |---|---|
//! | `GET /api/v1/status` | anonymous if `public.live` (default on), else admin |
//! | `GET /api/v1/recordings` | anonymous if `public.recordings` (default off), else admin |
//! | `GET /api/v1/recordings/timeline` | same as the list, same filters: compact `[id, freq_hz, start_ms, secs, count]` rows for the timeline (`limit` default 2000, `merge` seconds to run calls together), and a `cursor` (Unix ms): rows from there on are all a browser that cached these must fetch again (`since`) |
//! | `GET /api/v1/qsos` | same as the list, same filters: the recordings grouped into QSOs (see [`scanner_store::qso`]) that start in a window (`before` Unix seconds, `hours` default 12), lone overs only with `orphans=true`, `gap` seconds between overs (default 60); `next_before` pages back |
//! | `GET /api/v1/nets` | same as the list: nets written down, with each time they were due in the last weeks (`sessions`), and conversations that look like one (see [`scanner_store::nets`]) |
//! | `GET /api/v1/nets/sessions` | same: what was heard each time a net was due, with its recordings, newest first: a net's `id`, or a schedule (`days`, `start_min`, `minutes`, `freqs` in Hz, `talkgroup`); `before` and `since` Unix seconds, `limit` default 5 |
//! | `POST /api/v1/nets`, `PUT`/`DELETE /api/v1/nets/{id}` | admin (+ CSRF): write down a net, or that something isn't one (`is_net` false); `auto_transcribe` transcribes it as it comes in |
//! | `GET /api/v1/transcripts?ids=1,2` | same as the list: those recordings' transcripts (`status`, `text`, `segments`) |
//! | `POST /api/v1/transcripts` | admin (+ CSRF): `{"ids": [..], "follow": bool}` asks for speech to text (see [`transcribe`]); `follow` carries on along each one's QSO |
//! | `POST /api/v1/qsos/{id}/summary` | admin (+ CSRF): `{"ids": [..]}`, one recording per over: a chat model's overview of their transcripts, kept with the QSO (`summary` in the list) |
//! | `GET /api/v1/recordings/{id}/srt` | same as the list: the transcript as a SubRip file |
//! | `GET /api/v1/recordings/{id}` | same as the list |
//! | `PATCH /api/v1/recordings/{id}` | admin (+ CSRF): `{"starred": bool}`; starred recordings are kept by retention |
//! | `DELETE /api/v1/recordings/{id}` | admin (+ CSRF): delete the recording's files and its row |
//! | `GET /api/v1/recordings/{id}/audio` | anonymous if `public.audio` (default off), else admin: the Opus copy, or the WAV with `?format=wav` or when there's no copy |
//! | `GET /api/v1/packets` | same as the recordings list: decoded AX.25 frames, newest first (`freq_min`, `freq_max`, `since`, `until`, `q` text, `before_id`, `after_id`, `limit`) |
//! | `GET /api/v1/packets/timeline` | same as the list, same filters: rows like the recordings timeline's |
//! | `GET /api/v1/winlink` | same as the packets list: Winlink sessions heard, newest first, with the start of each message (`freq_min`, `freq_max`, `since`, `until`, `q` text, `empty` for those without mail too, `before_id`, `limit`) |
//! | `GET /api/v1/winlink/messages/{mid}` | same: one message, whole |
//! | `GET /api/v1/ft8` | same as the recordings list: decoded FT8 messages, newest first (`before_id`, `limit`, `call`: from or to this callsign) |
//! | `GET /api/v1/channels` | same as status |
//! | `GET /api/v1/node` | same as status: the AllStarLink node now (keyed, links), its overs and links over the last two weeks with totals, and names for the nodes in them (see [`node`]); 404 without `serve --node` (`limit` overs, `day0` Unix ms of the caller's midnight, `history=false` for the node now alone) |
//! | `GET /api/v1/storage` | admin: disk usage, budget, free space and what retention deleted |
//! | `GET /api/v1/egress` | admin: bytes sent per role this month and earlier ones (see [`egress`]) |
//! | `PATCH /api/v1/channels/{freq_hz}` | admin (+ CSRF): `{"locked_out": bool, "priority": bool}`, either or both |
//! | `DELETE /api/v1/channels/{freq_hz}/override` | admin (+ CSRF): back to the config file |
//! | `GET /api/v1/live` (WebSocket) | same as status; see [`live`] |
//! | `GET /api/v1/audio` (WebSocket) | same as recording audio; see [`audio`] |
//! | `GET /`, `/assets/*` | anyone: the browser UI (see [`ui`]) |
//!
//! DMR recordings carry `src_user` (the calling radio's registration:
//! `callsign`, `name`, `city`, `state`, `country`), `talkgroup` (`name`,
//! `source`) and, for private calls, `dst_user`, when `dmr_ids.sqlite` knows
//! them (see [`scanner_store::dmr_ids`]). The list's `callsign` filter also
//! finds DMR calls from the radio ids registered to that callsign.
//!
//! Accounts (see [`auth`]):
//!
//! | Route | Needs |
//! |---|---|
//! | `POST /api/v1/auth/login` | anyone (rate limited); sets the session cookie |
//! | `POST /api/v1/auth/logout` | session + CSRF header |
//! | `GET /api/v1/auth/session` | anyone: who am I, plus the CSRF token |
//! | `POST /api/v1/auth/password` | session + CSRF header + current password |
//! | `PUT /api/v1/auth/news-seen` | session + CSRF header: `{"date":"YYYY-MM-DD"}`, What's new read up to then |
//! | `GET /api/v1/auth/tokens` | admin |
//! | `POST /api/v1/auth/tokens` | admin (+ CSRF header when using a session) |
//! | `DELETE /api/v1/auth/tokens/{id}` | admin (+ CSRF header when using a session) |
//!
//! Admin is either a browser session (an `HttpOnly`, `SameSite=Strict`,
//! `Secure` cookie) or an API token (`Authorization: Bearer scn_...`).
//! Requests that change something and are authenticated by the cookie must
//! also send the session's CSRF token in `X-CSRF-Token`.
//!
//! The DSP thread publishes a [`LiveStatus`] snapshot into a [`StatusHandle`];
//! recordings come from the SQLite index, opened per request on a blocking
//! thread so the async runtime never waits on disk.

pub mod audio;
pub mod auth;
pub mod egress;
pub mod live;
pub mod node;
pub mod transcribe;
pub mod ui;

mod channels;
mod nets;
mod packets;
mod qsos;
mod recordings;
mod session;
mod transcripts;
mod usage;
mod winlink;

use auth::{AuthStore, LoginLimiter, Session, Token, constant_time_eq, now_ns};
use axum::extract::{
    DefaultBodyLimit, FromRequestParts, Path as UrlPath, Query as UrlQuery, State,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use scanner_store::dmr_ids::{DmrIds, Talkgroup, User as DmrUser};
use scanner_store::settings::{Override, Settings};
use scanner_store::{Index, PacketQuery, Query, Row, Span, merge_spans};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use channels::*;
pub use nets::NetCache;
use nets::*;
use packets::*;
use qsos::*;
use recordings::*;
use session::*;
use transcripts::*;
use usage::*;
use winlink::*;

pub use live::{ChannelInfo, ChannelsHandle, Spectrum, SpectrumHandle};

/// Name of the browser session cookie.
pub const SESSION_COOKIE: &str = "scanner_session";
/// Header carrying the session's CSRF token on state-changing requests.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// Roles recognised by the API. Each route declares the minimum role it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Anonymous,
    Admin,
}

/// What anonymous visitors may do. Fresh-install defaults: live status on,
/// recordings and audio off (PLAN.md 3.5a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Public {
    pub live: bool,
    pub recordings: bool,
    pub audio: bool,
}

impl Default for Public {
    fn default() -> Self {
        Public {
            live: true,
            recordings: false,
            audio: false,
        }
    }
}

/// A transmission being recorded now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActiveChannel {
    pub freq_hz: f64,
    /// NaN (null in the JSON) for a channel a node sends.
    pub snr_db: f32,
    pub secs: f64,
    /// `nbfm`, `dmr`, `usb`, ... (see `scanner_core::config::Mode`).
    pub mode: String,
}

/// Snapshot of the running scanner, published by the DSP thread.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LiveStatus {
    pub source: String,
    pub sample_rate: f64,
    pub center_freq_hz: f64,
    pub profile: String,
    pub slots: usize,
    pub uptime_s: f64,
    /// Share of one core the DSP thread spends scanning.
    pub dsp_load: f64,
    pub samples_dropped: u64,
    pub recorded: u64,
    pub active: Vec<ActiveChannel>,
    /// Not scanning while a node next to the antenna transmits.
    pub paused: bool,
    /// Noise floor per segment across the band (dB per bin).
    pub noise_floor_db: Vec<f32>,
}

pub type StatusHandle = Arc<RwLock<LiveStatus>>;

#[derive(Clone)]
pub struct AppState {
    pub status: StatusHandle,
    /// Recordings folder (holds `index.sqlite`).
    pub recordings: PathBuf,
    pub public: Public,
    /// Accounts, sessions and tokens; `None` means nobody can be admin over
    /// HTTP.
    pub auth: Option<Arc<AuthStore>>,
    pub limiter: Arc<Mutex<LoginLimiter>>,
    /// Mark the session cookie `Secure` (browsers then send it only over
    /// HTTPS, or to localhost). Off only for plain-HTTP setups on a LAN.
    pub secure_cookies: bool,
    /// Display spectrum, published by the DSP thread.
    pub spectrum: SpectrumHandle,
    /// The watched channels.
    pub channels: ChannelsHandle,
    /// Lockout and priority overrides; `None` means they can't be edited.
    pub settings: Option<Arc<Settings>>,
    /// Commands to the DSP thread.
    pub control: Option<ControlSender>,
    /// Live listening; `None` when the scanner offers none.
    pub audio: Option<Arc<audio::AudioHub>>,
    /// Disk budget and usage; `None` when retention is off.
    pub storage: Option<Arc<scanner_store::retention::DiskUsage>>,
    /// Bytes sent per role and month, and the anonymous budget; `None`
    /// counts nothing.
    pub egress: Option<Arc<egress::Egress>>,
    /// Packets as they are decoded, for the Live page (see [`live`]).
    pub packets: PacketFeed,
    /// Rows as the recorder stores them, so open Recordings and Packets
    /// pages can fetch what's new (see [`live`]).
    pub stored: StoredFeed,
    /// Speech to text; `None` when no API key is set up.
    pub transcriber: Option<Arc<transcribe::Transcriber>>,
    /// The AllStarLink node next to the scanner; `None` when there is none.
    pub node: Option<Arc<node::NodeMonitor>>,
    /// The recordings as the Nets page reads them.
    pub nets: Arc<NetCache>,
    /// Where the scanner is: nets keep local time, and the machine's clock
    /// may be set to another zone.
    pub time_zone: jiff::tz::TimeZone,
}

/// What the recorder has just stored. Sending with no one subscribed is fine.
pub type StoredFeed = tokio::sync::broadcast::Sender<scanner_store::Stored>;

/// A stored-row feed; a client that falls behind just gets a later id.
pub fn stored_feed() -> StoredFeed {
    tokio::sync::broadcast::channel(256).0
}

/// Decoded packets, published by the scanner as they arrive. Sending with no
/// one subscribed is fine (the packet is dropped).
pub type PacketFeed = tokio::sync::broadcast::Sender<Arc<scanner_store::index::PacketRow>>;

/// A packet feed with room for a burst of packets per slow client.
pub fn packet_feed() -> PacketFeed {
    tokio::sync::broadcast::channel(64).0
}

/// A command for the running scanner.
#[derive(Debug)]
pub enum Control {
    /// The channel overrides changed: apply this full set, then reply.
    Overrides {
        list: Vec<Override>,
        done: tokio::sync::oneshot::Sender<()>,
    },
}

pub type ControlSender = std::sync::mpsc::Sender<Control>;

impl AppState {
    pub fn new(
        status: StatusHandle,
        recordings: PathBuf,
        public: Public,
        auth: Option<Arc<AuthStore>>,
    ) -> Self {
        AppState {
            status,
            recordings,
            public,
            auth,
            limiter: Default::default(),
            secure_cookies: true,
            spectrum: Default::default(),
            channels: Default::default(),
            settings: None,
            control: None,
            audio: None,
            storage: None,
            egress: None,
            packets: packet_feed(),
            stored: stored_feed(),
            transcriber: None,
            node: None,
            nets: Default::default(),
            time_zone: jiff::tz::TimeZone::system(),
        }
    }
}

/// How the caller authenticated.
#[derive(Debug, Clone)]
enum Via {
    Nothing,
    /// Credentials were sent but are not valid (bad or revoked token).
    Rejected,
    Session {
        secret: String,
        session: Session,
    },
    Token(Token),
}

#[derive(Debug, Clone)]
struct Caller {
    role: Role,
    via: Via,
}

impl Caller {
    fn actor(&self) -> String {
        match &self.via {
            Via::Session { session, .. } => session.username.clone(),
            Via::Token(t) => format!("token:{}", t.name),
            _ => "-".into(),
        }
    }

    /// Guard: the route is open to anonymous callers, or the caller is admin.
    fn require(&self, public: bool) -> Result<(), ApiError> {
        if public || self.role >= Role::Admin {
            Ok(())
        } else if matches!(self.via, Via::Rejected) {
            Err(ApiError(StatusCode::FORBIDDEN, "not allowed".into()))
        } else {
            Err(ApiError(StatusCode::UNAUTHORIZED, "login required".into()))
        }
    }

    /// Guard for requests that change something: admin, and when the
    /// session cookie is what authenticates, its CSRF token in the header.
    fn require_write(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        self.require(false)?;
        if let Via::Session { session, .. } = &self.via {
            check_csrf(session, headers)?;
        }
        Ok(())
    }
}

fn check_csrf(session: &Session, headers: &HeaderMap) -> Result<(), ApiError> {
    let given = headers
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if constant_time_eq(given.as_bytes(), session.csrf.as_bytes()) {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "missing or wrong CSRF token".into(),
        ))
    }
}

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == SESSION_COOKIE)
        .map(|(_, v)| v.to_string())
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v.trim().to_string())
}

/// The client address (for rate limiting and the audit log).
struct Client(String);

impl<S: Send + Sync> FromRequestParts<S> for Client {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Client(
            parts
                .extensions
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|c| c.0.ip().to_string())
                .unwrap_or_else(|| "unknown".into()),
        ))
    }
}

impl AppState {
    /// Who is calling. A bearer token wins over a cookie.
    async fn caller(&self, headers: &HeaderMap) -> Result<Caller, ApiError> {
        let anonymous = |via| Caller {
            role: Role::Anonymous,
            via,
        };
        let Some(auth) = self.auth.clone() else {
            return Ok(anonymous(if headers.contains_key(header::AUTHORIZATION) {
                Via::Rejected
            } else {
                Via::Nothing
            }));
        };
        if let Some(tok) = bearer(headers) {
            let now = now_ns();
            let t = blocking(move || auth.token(&tok, now).map_err(auth_err)).await?;
            return Ok(match t {
                Some(t) => Caller {
                    role: Role::Admin,
                    via: Via::Token(t),
                },
                None => anonymous(Via::Rejected),
            });
        }
        if let Some(secret) = session_cookie(headers) {
            let now = now_ns();
            let s2 = secret.clone();
            let found = blocking(move || auth.session(&s2, now).map_err(auth_err)).await?;
            if let Some(session) = found {
                return Ok(Caller {
                    role: Role::Admin,
                    via: Via::Session { secret, session },
                });
            }
        }
        Ok(anonymous(Via::Nothing))
    }

    fn egress_level(&self, role: Role) -> egress::Level {
        self.egress
            .as_ref()
            .map_or(egress::Level::Ok, |e| e.level(role))
    }

    /// A counter for one connection by `role`.
    fn meter(&self, role: Role) -> egress::Meter {
        match &self.egress {
            Some(e) => e.meter(role),
            None => egress::Meter::none(role),
        }
    }

    fn auth(&self) -> Result<Arc<AuthStore>, ApiError> {
        self.auth.clone().ok_or(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "accounts are not set up on this scanner".into(),
        ))
    }

    fn set_cookie(&self, value: &str, max_age_s: i64) -> HeaderValue {
        let v = format!(
            "{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age_s}{}",
            if self.secure_cookies { "; Secure" } else { "" }
        );
        HeaderValue::from_str(&v).expect("cookie is ASCII")
    }

    fn index(&self) -> Result<Index, ApiError> {
        // The recorder owns the index; reading must not migrate it or mark
        // rows being recorded as interrupted.
        Index::open_reader(&self.recordings.join("index.sqlite"))
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "index unavailable".into()))
    }

    /// The DMR id names, if any lists have been imported (`scanner dmr-ids
    /// import`); without them calls just show their numbers.
    fn dmr_ids(&self) -> Option<DmrIds> {
        DmrIds::open_reader(&self.recordings.join(scanner_store::dmr_ids::FILE)).ok()
    }
}

fn auth_err(e: auth::AuthError) -> ApiError {
    match e {
        auth::AuthError::Invalid(m) => ApiError(StatusCode::BAD_REQUEST, m.into()),
        auth::AuthError::Db(_) | auth::AuthError::Schema(_) => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "auth database error".into(),
        ),
    }
}

#[derive(Debug)]
pub struct ApiError(StatusCode, Cow<'static, str>);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

pub fn router(state: AppState) -> Router {
    let mut r = Router::new();
    for path in ui::paths() {
        r = r.route(path, get(ui::asset));
    }
    r.route("/api/v1/status", get(status))
        .route("/api/v1/channels", get(channels))
        .route("/api/v1/storage", get(storage))
        .route("/api/v1/egress", get(egress_report))
        .route(
            "/api/v1/channels/{freq_hz}",
            axum::routing::patch(edit_channel),
        )
        .route("/api/v1/channels/{freq_hz}/override", delete(reset_channel))
        .route("/api/v1/live", get(live::live_ws))
        .route("/api/v1/audio", get(audio::audio_ws))
        .route("/api/v1/recordings", get(list_recordings))
        .route("/api/v1/recordings/timeline", get(recordings_timeline))
        .route("/api/v1/qsos", get(list_qsos))
        .route("/api/v1/nets", get(list_nets).post(add_net))
        .route("/api/v1/nets/sessions", get(net_sessions))
        .route("/api/v1/nets/{id}", put(edit_net).delete(delete_net))
        .route("/api/v1/qsos/{id}/summary", post(summarize_qso))
        .route(
            "/api/v1/transcripts",
            get(list_transcripts).post(request_transcripts),
        )
        .route("/api/v1/recordings/{id}/srt", get(get_srt))
        .route("/api/v1/packets", get(list_packets))
        .route("/api/v1/packets/timeline", get(packets_timeline))
        .route("/api/v1/winlink", get(list_winlink))
        .route("/api/v1/winlink/messages/{mid}", get(winlink_message))
        .route("/api/v1/ft8", get(list_ft8))
        .route("/api/v1/node", get(node::node_status))
        .route(
            "/api/v1/recordings/{id}",
            get(get_recording)
                .patch(edit_recording)
                .delete(delete_recording),
        )
        .route("/api/v1/recordings/{id}/audio", get(get_audio))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/session", get(session_info))
        .route("/api/v1/auth/password", post(change_password))
        .route("/api/v1/auth/news-seen", put(set_news_seen))
        .route("/api/v1/auth/tokens", get(list_tokens).post(create_token))
        .route("/api/v1/auth/tokens/{id}", delete(revoke_token))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(axum::middleware::from_fn(ui::security_headers))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            count_egress,
        ))
        .with_state(state)
}

/// Count each HTTP response against its caller's role. WebSockets count
/// their own messages (see [`egress::Sock`]).
async fn count_egress(
    State(s): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(eg) = s.egress.clone() else {
        return next.run(req).await;
    };
    // Only a real login counts as admin, so a made-up cookie can't move
    // anonymous traffic off the anonymous budget.
    let creds = bearer(req.headers()).is_some() || session_cookie(req.headers()).is_some();
    let role = if creds {
        s.caller(req.headers())
            .await
            .map_or(Role::Anonymous, |c| c.role)
    } else {
        Role::Anonymous
    };
    let resp = next.run(req).await;
    if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        use axum::body::HttpBody;
        let body = resp.body().size_hint().exact().unwrap_or(0);
        // Status line, header lines and the blank line.
        let head: usize = 17
            + resp
                .headers()
                .iter()
                .map(|(k, v)| k.as_str().len() + v.len() + 4)
                .sum::<usize>();
        eg.add(role, body + head as u64);
    }
    resp
}

fn budget_spent() -> ApiError {
    ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "this scanner's data budget for visitors is used up for the month".into(),
    )
}

fn db_err(_: scanner_store::index::IndexError) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, "index error".into())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "worker failed".into()))?
}

/// Run the API on its own thread with a small tokio runtime, so the DSP
/// threads stay plain std threads.
pub fn spawn(
    addr: std::net::SocketAddr,
    state: AppState,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("web")
        .enable_all()
        .build()?;
    let listener = rt.block_on(tokio::net::TcpListener::bind(addr))?;
    std::thread::Builder::new()
        .name("web-main".into())
        .spawn(move || {
            rt.block_on(async move {
                if let Some(e) = state.egress.clone() {
                    tokio::spawn(async move {
                        let mut t = tokio::time::interval(std::time::Duration::from_secs(10));
                        loop {
                            t.tick().await;
                            let e = e.clone();
                            let _ = tokio::task::spawn_blocking(move || e.flush()).await;
                        }
                    });
                }
                let app =
                    router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
                if let Err(e) = axum::serve(listener, app).await {
                    eprintln!("web server stopped: {e}");
                }
            });
        })
}

#[cfg(test)]
mod tests;
