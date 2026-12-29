//! Web API built into the scanner binary (PLAN.md 3.5a).
//!
//! The browser UI ([`ui`]) and `/api/v1`, each route behind a permission
//! (see [`perm`]). "Needs" is the permission; visitors have those of the
//! `anonymous` group.
//!
//! | Route | Needs |
//! |---|---|
//! | `GET /api/v1/news` | anyone: this scanner's version, and what's new by release (see [`news`]) |
//! | `GET /api/v1/status` | `live.view` |
//! | `GET /api/v1/recordings` | `recordings.view`; tones, digits and transcripts are left out without `tones.view`, `dtmf.view` and `transcripts.view` |
//! | `GET /api/v1/recordings/timeline` | same as the list, same filters: compact `[id, freq_hz, start_ms, secs, count]` rows for the timeline (`limit` default 2000, `merge` seconds to run calls together), and a `cursor` (Unix ms): rows from there on are all a browser that cached these must fetch again (`since`) |
//! | `GET /api/v1/qsos` | same as the list, same filters: the recordings grouped into QSOs (see [`scanner_store::qso`]) that start in a window (`before` Unix seconds, `hours` default 12), lone overs only with `orphans=true`, `gap` seconds between overs (default 60); `next_before` pages back |
//! | `GET /api/v1/nets` | `nets.view`: nets written down, with each time they were due in the last weeks (`sessions`), and conversations that look like one (see [`scanner_store::nets`]) |
//! | `GET /api/v1/nets/sessions` | `nets.view`: what was heard each time a net was due, newest first, with its recordings for those with `recordings.view`: a net's `id`, or a schedule (`days`, `start_min`, `minutes`, `freqs` in Hz, `talkgroup`); `before` and `since` Unix seconds, `limit` default 5 |
//! | `POST /api/v1/nets`, `PUT`/`DELETE /api/v1/nets/{id}` | `nets.edit` (+ CSRF): write down a net, or that something isn't one (`is_net` false); `auto_transcribe` transcribes it as it comes in, and setting it up takes `transcripts.request` too |
//! | `GET /api/v1/transcripts?ids=1,2` | `transcripts.view`: those recordings' transcripts (`status`, `text`, `segments`) |
//! | `POST /api/v1/transcripts` | `transcripts.request` (+ CSRF): `{"ids": [..], "follow": bool}` asks for speech to text (see [`transcribe`]); `follow` carries on along each one's QSO |
//! | `POST /api/v1/qsos/{id}/summary` | `summaries.request` (+ CSRF): `{"ids": [..]}`, one recording per over: a chat model's overview of their transcripts, kept with the QSO (`summary` in the list) |
//! | `GET /api/v1/recordings/{id}/srt` | `transcripts.view`: the transcript as a SubRip file |
//! | `GET /api/v1/nets/conversations` | `nets.view` and `recordings.view`: talk long enough to be a net, whether or not one is written down (`since`, `until` Unix seconds; `freq` Hz for one channel, `without` to leave one out; `limit` of them with their recordings) |
//! | `GET /api/v1/recordings/{id}` | same as the list |
//! | `/api/v1/sites...`, `/api/v1/admin/sites...` | the other scanners used through this one (see [`hub`]) |
//! | `PATCH /api/v1/recordings/{id}` | `recordings.star` (+ CSRF): `{"starred": bool}`; starred recordings are kept by retention |
//! | `DELETE /api/v1/recordings/{id}` | `recordings.delete` (+ CSRF): delete the recording's files and its row |
//! | `GET /api/v1/recordings/{id}/audio` | `recordings.play`: the Opus copy, or the WAV with `?format=wav` or when there's no copy |
//! | `GET /api/v1/data` | `data.view`, `packets.view`, `winlink.view` or `ft8.view`, each for its own part: everything decoded, newest first, with APRS packets, other packets and FT8 messages counted together between the rest (see [`data`]; `freq_min`, `freq_max`, `since`, `until`, `q` text, `kind=picture` or `session` for those alone, `modem` the start of a mode's name, `before` Unix ns from the last answer's `next_before`, `limit`) |
//! | `GET /api/v1/data/timeline` | same: what was heard when, by kind (`since`, `until` Unix seconds, default the last day) |
//! | `GET /api/v1/data/{id}` | `data.view`: one entry, with all a session's stations sent (of one that passed mail, with `winlink.view`) |
//! | `GET /api/v1/data/{id}/image` | `data.view`: a picture, as PNG |
//! | `GET /api/v1/data/queue` | `data.view`: how far the decoder is behind |
//! | `GET /api/v1/packets` | `packets.view`: decoded AX.25 frames, newest first (`freq_min`, `freq_max`, `since`, `until`, `q` text, `ui=true` for those sent without a connection (APRS) or `false` for the others, `modem` for those sent with `packet`, `Modem73` or `VARA FM`, `before_id`, `after_id`, `limit`) |
//! | `GET /api/v1/packets/timeline` | same as the list, same filters: rows like the recordings timeline's |
//! | `GET /api/v1/winlink` | `winlink.view`: Winlink sessions heard, newest first, with the start of each message (`freq_min`, `freq_max`, `since`, `until`, `q` text, `empty` for those without mail too, `modem` as for packets, `before_id`, `limit`) |
//! | `GET /api/v1/winlink/messages/{mid}` | same: one message, whole |
//! | `GET /api/v1/ft8` | `ft8.view`: decoded FT8 messages, newest first (`before_id`, `limit`, `since`, `until`, `call`: from or to this callsign) |
//! | `GET /api/v1/channels` | `channels.view`; `live.view`, `recordings.view`, `nets.view`, `packets.view`, `ft8.view` or `data.view` for the list without lockouts |
//! | `GET /api/v1/node` | `node.view`: the AllStarLink node now (keyed, links), its overs and links over the last two weeks with totals, names for the nodes in them, and `nodes`, all there are (see [`node`]); 404 without `serve --node` (`node`: its number, else the first; `limit` overs, `day0` Unix ms of the caller's midnight, `history=false` for the node now alone) |
//! | `GET /api/v1/node/commands` | anyone: the commands you may give the node (`node`), see [`node::commands`] |
//! | `POST /api/v1/node/commands/{id}` | signed in, with `node.run.<id>` (+ CSRF): `{"arg": "2560"}` for one that takes a number (`node`) |
//! | `GET /api/v1/storage` | `admin.storage`: disk usage, budget, free space and what retention deleted |
//! | `GET /api/v1/egress` | `admin.traffic`: bytes sent per class this month and earlier ones (see [`egress`]) |
//! | `PATCH /api/v1/channels/{freq_hz}` | `channels.edit` (+ CSRF): `{"locked_out": bool, "priority": bool}`, either or both |
//! | `DELETE /api/v1/channels/{freq_hz}/override` | `channels.edit` (+ CSRF): back to the channel list |
//! | `GET /api/v1/channels/entries` | `channels.view`: the channel list itself (see [`channel_list`]): `entries`, each with its `id`, `version` and `entry` as config files write it plus a `kind` (`channel`, `repeater`, `lockout`); how many `comments` each frequency has |
//! | `POST /api/v1/channels/entries` | `channels.label` for a plain named channel, `channels.edit` for any (+ CSRF): add an entry |
//! | `PUT /api/v1/channels/entries/{id}` | `channels.label` to change names, tones and notes, `channels.edit` for the rest (+ CSRF): `{"entry": {..}, "version": ".."}`; 409 if it was changed since that version |
//! | `DELETE /api/v1/channels/entries/{id}` | `channels.edit` (+ CSRF) |
//! | `GET /api/v1/channels/history` | `channels.label` or `channels.edit`: changes to the list, newest first (`freqs` in Hz, `before` a change's id, `limit`) |
//! | `POST /api/v1/channels/history/{id}/undo` | what the opposite change takes (+ CSRF) |
//! | `GET /api/v1/channels/comments?freqs=` | `channels.view` |
//! | `POST /api/v1/channels/comments` | `channels.comment` (+ CSRF): `{"freq_hz", "text"}` |
//! | `DELETE /api/v1/channels/comments/{id}` | `channels.comment` for your own, `channels.edit` for anyone's (+ CSRF) |
//! | `GET /api/v1/channels/export` | `channels.view`: the list as a config file (TOML) |
//! | `POST /api/v1/channels/import` | `channels.edit` (+ CSRF): load one (`mode` `add`, `update` or `replace`; `dry_run=true` says what would change) |
//! | `GET /api/v1/live` (WebSocket) | `live.view`, `recordings.view`, `packets.view`, `ft8.view` or `data.view`, each for its own part; see [`live`] |
//! | `GET /api/v1/audio` (WebSocket) | `live.listen`; see [`audio`] |
//! | `GET /`, `/assets/*` | anyone: the browser UI (see [`ui`]) |
//!
//! DMR recordings carry `src_user` (the calling radio's registration:
//! `callsign`, `name`, `city`, `state`, `country`), `talkgroup` (`name`,
//! `source`) and, for private calls, `dst_user`, when `dmr_ids.sqlite` knows
//! them (see [`scanner_store::dmr_ids`]). The list's `callsign` filter also
//! finds DMR calls from the radio ids registered to that callsign.
//!
//! Accounts (see [`auth`] and [`accounts`]):
//!
//! | Route | Needs |
//! |---|---|
//! | `POST /api/v1/auth/login` | anyone (rate limited); sets the session cookie |
//! | `POST /api/v1/auth/logout` | session + CSRF header |
//! | `GET /api/v1/auth/session` | anyone: who am I and what may I do, plus the CSRF token |
//! | `POST /api/v1/auth/register` | anyone, while sign-ups are on (rate limited): `{"username", "password", "callsign", "note"}`, and `"turnstile"` (the token) where that is set up |
//! | `POST /api/v1/auth/password` | session + CSRF header + current password |
//! | `PUT /api/v1/auth/news-seen` | session + CSRF header: `{"date":"YYYY-MM-DD"}`, What's new read up to then |
//! | `GET /api/v1/auth/tokens` | `account.tokens`: your own; `admin.tokens`: everyone's |
//! | `POST /api/v1/auth/tokens` | `account.tokens` (+ CSRF): `{"name", "expires_days", "scope": [..]}`, can do no more than you |
//! | `DELETE /api/v1/auth/tokens/{id}` | `account.tokens` for your own, `admin.tokens` for anyone's (+ CSRF) |
//! | `GET`/`POST`/`PUT`/`DELETE /api/v1/auth/codes` | session with `node.codes` (+ CSRF): your one-time codes for commands over the air: see, start setting up (`password`), confirm (`code`), remove |
//! | `POST /api/v1/auth/codes/backup` | the same: a fresh list of backup codes (`password`) |
//! | `GET /api/v1/admin/access` | `admin.users`: users, groups, the permissions there are and the sign-up settings |
//! | `POST /api/v1/admin/users`, `PATCH`/`DELETE .../users/{id}`, `PUT .../users/{id}/password` | `admin.users` (+ CSRF) |
//! | `DELETE /api/v1/admin/users/{id}/codes` | `admin.users` (+ CSRF): someone's one-time codes stop working |
//! | `POST /api/v1/admin/groups`, `PATCH`/`DELETE .../groups/{name}` | `admin.users` (+ CSRF) |
//! | `PUT /api/v1/admin/registration` | `admin.users` (+ CSRF): who can sign up, into which groups, how many |
//! | `GET /api/v1/admin/acl` | `admin.users`: the access file (TOML) |
//! | `POST /api/v1/admin/acl` | everything (+ CSRF): load one; `?dry_run=true` says what would change |
//! | `GET /api/v1/admin/audit` | `admin.audit`: logins and changes, newest first (`limit`) |
//!
//! A caller is signed in by either a browser session (an `HttpOnly`, `SameSite=Strict`,
//! `Secure` cookie) or an API token (`Authorization: Bearer scn_...`).
//! Requests that change something and are authenticated by the cookie must
//! also send the session's CSRF token in `X-CSRF-Token`.
//!
//! The DSP thread publishes a [`LiveStatus`] snapshot into a [`StatusHandle`];
//! recordings come from the SQLite index, opened per request on a blocking
//! thread so the async runtime never waits on disk.

mod access;
pub mod accounts;
pub mod assistant;
pub mod audio;
pub mod auth;
pub mod egress;
pub mod live;
pub mod mistral;
pub mod node;
pub mod otp;
pub mod perm;
pub mod transcribe;
pub mod turnstile;
pub mod ui;

pub mod channel_list;
mod channels;
mod data;
pub mod hub;
mod nets;
pub mod news;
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
use axum::routing::{any, delete, get, post, put};
use axum::{Json, Router};
use perm::Perms;
use scanner_store::dmr_ids::{DmrIds, Talkgroup, User as DmrUser};
use scanner_store::settings::{Override, Settings};
use scanner_store::{Index, PacketQuery, Query, Row, Span, merge_spans};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use access::*;
use channel_list::*;
use channels::*;
use data::*;
pub use nets::NetCache;
use nets::*;
use node::control::*;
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

/// What anonymous visitors may do on a new install: live status on,
/// recordings and audio off (PLAN.md 3.5a). It fills the `anonymous` group
/// once (see [`accounts`]); after that the group is what counts.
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

impl Public {
    pub fn perms(self) -> Perms {
        let live: &[&str] = &[perm::LIVE_VIEW, perm::CHANNELS_VIEW, perm::NODE_VIEW];
        let recordings: &[&str] = &[
            perm::RECORDINGS_VIEW,
            perm::NETS_VIEW,
            perm::TONES_VIEW,
            perm::DTMF_VIEW,
            perm::TRANSCRIPTS_VIEW,
            perm::DATA_VIEW,
            perm::PACKETS_VIEW,
            perm::WINLINK_VIEW,
            perm::FT8_VIEW,
        ];
        let audio: &[&str] = &[perm::RECORDINGS_PLAY, perm::LIVE_LISTEN];
        [
            (self.live, live),
            (self.recordings, recordings),
            (self.audio, audio),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .flat_map(|(_, keys)| keys.iter().copied())
        .collect()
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
    /// The channel's name; where several repeaters share it, the one whose
    /// tone it carries, once that is heard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Snapshot of the running scanner, published by the DSP thread.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LiveStatus {
    /// Only an AllStarLink node here, so nothing is scanned.
    pub no_radio: bool,
    pub source: String,
    pub sample_rate: f64,
    pub center_freq_hz: f64,
    pub profile: String,
    pub slots: usize,
    pub uptime_s: f64,
    /// The version of the program.
    pub version: String,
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
    /// What visitors may do when there are no accounts (`auth` is `None`).
    pub public: Public,
    /// Accounts, sessions and tokens; `None` means nobody can log in.
    pub auth: Option<Arc<AuthStore>>,
    pub limiter: Arc<Mutex<LoginLimiter>>,
    /// Sign-ups per client address.
    pub sign_ups: Arc<Mutex<access::SignUpLimiter>>,
    /// Checks that whoever signs up is a person; `None` when not set up.
    pub turnstile: Option<Arc<turnstile::Turnstile>>,
    /// Password hashing is made to be slow: only this many at once, so
    /// strangers can't starve the DSP threads.
    pub hashing: Arc<tokio::sync::Semaphore>,
    /// The header a reverse proxy on this machine puts the visitor's address
    /// in, such as `CF-Connecting-IP`. Believed only from loopback.
    pub client_ip_header: Option<header::HeaderName>,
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
    /// The band profile, whose channels, repeaters and lockouts are the ones
    /// in `settings`; `None` means the list can't be edited.
    pub band: Option<Arc<scanner_core::config::Profile>>,
    /// Held while the channel list is changed, so that changes reach the
    /// scanner in the order they were saved.
    pub list_edits: Arc<tokio::sync::Mutex<()>>,
    /// Goes up when the channels change, so that open pages fetch them again.
    pub channels_rev: Arc<std::sync::atomic::AtomicU64>,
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
    /// The AllStarLink nodes this scanner looks after.
    pub nodes: Vec<Arc<node::Node>>,
    /// The recordings as the Nets page reads them.
    pub nets: Arc<NetCache>,
    /// Where the scanner is: nets keep local time, and the machine's clock
    /// may be set to another zone.
    pub time_zone: jiff::tz::TimeZone,
    /// One-time codes being set up.
    pub pending_codes: node::control::PendingCodes,
    /// Requests come from a part of the scanner itself, with this group's
    /// permissions, and not from the network.
    pub acting: Option<&'static str>,
    /// Where this state's API is, for the addresses in its answers:
    /// `/api/v1`, or `/api/v1/sites/<name>` for the copy of a site's index.
    pub base: Arc<str>,
    /// Folder of the DMR id lists.
    pub dmr_ids: PathBuf,
    /// For a copy of a site's index: up to when (Unix ms) it is complete.
    pub synced: Option<Arc<std::sync::atomic::AtomicI64>>,
    /// The sites this scanner is the hub of; `None` if it can't be one.
    pub hub: Option<hub::HubHandle>,
    /// The hub this scanner is a site of, as an address to show.
    pub hub_address: Option<Arc<str>>,
    /// The version of this program and the releases before it.
    pub build: Arc<news::Build>,
    /// Requests come from the hub, which says who is asking.
    pub(crate) linked: bool,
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
    /// The channel list changed: watch these slots, then reply.
    Plan {
        plan: Vec<scanner_core::config::Slot>,
        done: tokio::sync::oneshot::Sender<()>,
    },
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
        if let Some(auth) = &auth
            && let Err(e) = auth.seed_anonymous(&public.perms())
        {
            eprintln!("accounts: {e}");
        }
        AppState {
            status,
            base: "/api/v1".into(),
            dmr_ids: recordings.clone(),
            synced: None,
            hub: None,
            hub_address: None,
            build: Default::default(),
            linked: false,
            recordings,
            public,
            auth,
            limiter: Default::default(),
            sign_ups: Default::default(),
            turnstile: None,
            hashing: Arc::new(tokio::sync::Semaphore::new(1)),
            client_ip_header: None,
            secure_cookies: true,
            spectrum: Default::default(),
            channels: Default::default(),
            settings: None,
            control: None,
            band: None,
            list_edits: Default::default(),
            // Another number after each start.
            channels_rev: Arc::new((now_ns() as u64 / 1_000_000).into()),
            audio: None,
            storage: None,
            egress: None,
            packets: packet_feed(),
            stored: stored_feed(),
            transcriber: None,
            nodes: Vec::new(),
            nets: Default::default(),
            time_zone: jiff::tz::TimeZone::system(),
            pending_codes: Default::default(),
            acting: None,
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
    /// A part of the scanner itself (see [`AppState::acting`]).
    Program(&'static str),
    /// Someone using this site through the hub.
    Hub(String),
}

#[derive(Debug, Clone)]
struct Caller {
    perms: Perms,
    class: egress::Class,
    via: Via,
}

impl Caller {
    fn actor(&self) -> String {
        match &self.via {
            Via::Session { session, .. } => session.username.clone(),
            Via::Token(t) => format!("token:{}", t.name),
            Via::Program(name) => (*name).into(),
            Via::Hub(who) => who.clone(),
            _ => "-".into(),
        }
    }

    /// Someone with an account, or their script.
    fn signed_in(&self) -> bool {
        match &self.via {
            Via::Session { .. } | Via::Token(_) => true,
            Via::Hub(who) => who != "-",
            _ => false,
        }
    }

    fn has(&self, key: &str) -> bool {
        self.perms.has(key)
    }

    /// Guard: the caller has the permission `key`.
    fn require(&self, key: &str) -> Result<(), ApiError> {
        self.require_any(&[key])
    }

    /// Guard: the caller has at least one of these permissions.
    fn require_any(&self, keys: &[&str]) -> Result<(), ApiError> {
        if self.perms.has_any(keys) {
            return Ok(());
        }
        Err(match self.via {
            Via::Nothing => ApiError(StatusCode::UNAUTHORIZED, "login required".into()),
            Via::Rejected => ApiError(StatusCode::FORBIDDEN, "not allowed".into()),
            _ => ApiError(
                StatusCode::FORBIDDEN,
                format!("this needs the permission {}", keys.join(" or ")).into(),
            ),
        })
    }

    /// Guard for requests that change something: the permission `key`, and
    /// when the session cookie is what authenticates, its CSRF token in the
    /// header.
    fn require_write(&self, key: &str, headers: &HeaderMap) -> Result<(), ApiError> {
        self.require(key)?;
        self.require_csrf(headers)
    }

    fn require_csrf(&self, headers: &HeaderMap) -> Result<(), ApiError> {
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

impl FromRequestParts<AppState> for Client {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|c| c.0.ip());
        let told = s
            .client_ip_header
            .as_ref()
            .filter(|_| peer.is_some_and(|p| p.is_loopback()))
            .and_then(|h| parts.headers.get(h))
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<std::net::IpAddr>().ok());
        Ok(Client(
            told.or(peer)
                .map_or_else(|| "unknown".into(), |ip| ip.to_string()),
        ))
    }
}

impl Client {
    /// What to count this client under when limiting it: an IPv6 customer
    /// has a whole /64 to pick addresses from.
    fn limit_key(&self) -> String {
        match self.0.parse::<std::net::Ipv6Addr>() {
            Ok(ip) if ip.to_ipv4_mapped().is_none() => {
                let s = ip.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
            _ => self.0.clone(),
        }
    }
}

impl AppState {
    /// Who is calling, and what they may do. A bearer token wins over a
    /// cookie.
    async fn caller(&self, headers: &HeaderMap) -> Result<Caller, ApiError> {
        if self.linked {
            return Ok(hub::site::caller(headers));
        }
        let token = bearer(headers);
        let Some(auth) = self.auth.clone() else {
            return Ok(Caller {
                perms: self.public.perms(),
                class: egress::Class::Limited,
                via: if token.is_some() {
                    Via::Rejected
                } else {
                    Via::Nothing
                },
            });
        };
        if let Some(group) = self.acting {
            return blocking(move || {
                Ok(Caller {
                    perms: auth.group_perms(group).map_err(auth_err)?,
                    class: egress::Class::Exempt,
                    via: Via::Program(group),
                })
            })
            .await;
        }
        let cookie = session_cookie(headers);
        blocking(move || {
            let now = now_ns();
            let (via, user) = if let Some(tok) = token {
                match auth.token(&tok, now).map_err(auth_err)? {
                    Some(t) => {
                        let owner = t.owner_id;
                        (Via::Token(t), owner)
                    }
                    None => (Via::Rejected, None),
                }
            } else {
                match cookie
                    .map(|secret| {
                        auth.session(&secret, now)
                            .map(|s| s.map(|session| Via::Session { secret, session }))
                    })
                    .transpose()
                    .map_err(auth_err)?
                    .flatten()
                {
                    Some(via) => {
                        let user = match &via {
                            Via::Session { session, .. } => Some(session.user_id),
                            _ => None,
                        };
                        (via, user)
                    }
                    None => (Via::Nothing, None),
                }
            };
            let mut perms = match &via {
                // A token from the command line, tied to nobody.
                Via::Token(t) if t.owner_id.is_none() => Perms::all(),
                _ => auth.permissions(user).map_err(auth_err)?,
            };
            // Someone's scripts have the data allowance they have.
            let class = if perms.has(perm::BUDGET_EXEMPT) {
                egress::Class::Exempt
            } else {
                egress::Class::Limited
            };
            if let Via::Token(Token {
                scope: Some(scope), ..
            }) = &via
            {
                perms = perms.and(&scope.iter().cloned().collect());
            }
            Ok(Caller { perms, class, via })
        })
        .await
    }

    fn egress_level(&self, class: egress::Class) -> egress::Level {
        self.egress
            .as_ref()
            .map_or(egress::Level::Ok, |e| e.level(class))
    }

    /// A counter for one connection by `class`.
    fn meter(&self, class: egress::Class) -> egress::Meter {
        match &self.egress {
            Some(e) => e.meter(class),
            None => egress::Meter::none(class),
        }
    }

    /// Note a change in the activity log.
    fn audit(&self, c: &Caller, action: &str, detail: &str, client: &Client) {
        if let Some(auth) = &self.auth {
            auth.audit(now_ns(), &c.actor(), action, detail, &client.0);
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
        DmrIds::open_reader(&self.dmr_ids.join(scanner_store::dmr_ids::FILE)).ok()
    }
}

/// A setting that doesn't belong on the command line, such as a key: from
/// the environment, else from `<dir>/.env` (`KEY=value` lines, `export` and
/// quotes allowed).
pub fn var_from_env(dir: &Path, name: &str) -> Option<String> {
    if let Ok(k) = std::env::var(name)
        && !k.trim().is_empty()
    {
        return Some(k.trim().to_string());
    }
    let text = std::fs::read_to_string(dir.join(".env")).ok()?;
    text.lines().find_map(|l| {
        let l = l.trim();
        let l = l.strip_prefix("export ").unwrap_or(l);
        let v = l.strip_prefix(name)?.trim_start().strip_prefix('=')?.trim();
        let v = v.trim_matches(|c| c == '"' || c == '\'');
        (!v.is_empty()).then(|| v.to_string())
    })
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
    r.route("/site/{name}/", get(ui::site_page))
        .route("/api/v1/news", get(news::whats_new))
        .route("/api/v1/status", get(status))
        .route("/api/v1/channels", get(channels))
        .route("/api/v1/storage", get(storage))
        .route("/api/v1/egress", get(egress_report))
        .route(
            "/api/v1/channels/{freq_hz}",
            axum::routing::patch(edit_channel),
        )
        .route("/api/v1/channels/{freq_hz}/override", delete(reset_channel))
        .route(
            "/api/v1/channels/entries",
            get(list_entries).post(add_entry),
        )
        .route(
            "/api/v1/channels/entries/{id}",
            put(edit_entry).delete(delete_entry),
        )
        .route("/api/v1/channels/history", get(channel_history))
        .route("/api/v1/channels/history/{id}/undo", post(undo_change))
        .route(
            "/api/v1/channels/comments",
            get(list_comments).post(add_comment),
        )
        .route("/api/v1/channels/comments/{id}", delete(delete_comment))
        .route("/api/v1/channels/export", get(export_channels))
        .route(
            "/api/v1/channels/import",
            post(import_channels).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route("/api/v1/live", get(live::live_ws))
        .route("/api/v1/audio", get(audio::audio_ws))
        .route("/api/v1/recordings", get(list_recordings))
        .route("/api/v1/recordings/timeline", get(recordings_timeline))
        .route("/api/v1/qsos", get(list_qsos))
        .route("/api/v1/nets", get(list_nets).post(add_net))
        .route("/api/v1/nets/sessions", get(net_sessions))
        .route("/api/v1/nets/conversations", get(conversations))
        .route("/api/v1/nets/{id}", put(edit_net).delete(delete_net))
        .route("/api/v1/qsos/{id}/summary", post(summarize_qso))
        .route(
            "/api/v1/transcripts",
            get(list_transcripts).post(request_transcripts),
        )
        .route("/api/v1/recordings/{id}/srt", get(get_srt))
        .route("/api/v1/data", get(list_data))
        .route("/api/v1/data/timeline", get(data_timeline))
        .route("/api/v1/data/queue", get(data_queue))
        .route("/api/v1/data/{id}", get(get_data))
        .route("/api/v1/data/{id}/image", get(data_image))
        .route("/api/v1/packets", get(list_packets))
        .route("/api/v1/packets/timeline", get(packets_timeline))
        .route("/api/v1/winlink", get(list_winlink))
        .route("/api/v1/winlink/messages/{mid}", get(winlink_message))
        .route("/api/v1/ft8", get(list_ft8))
        .route("/api/v1/node", get(node::monitor::node_status))
        .route("/api/v1/node/commands", get(list_commands))
        .route("/api/v1/node/commands/{id}", post(give_command))
        .route(
            "/api/v1/recordings/{id}",
            get(get_recording)
                .patch(edit_recording)
                .delete(delete_recording),
        )
        .route("/api/v1/recordings/{id}/audio", get(get_audio))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/register", post(sign_up))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/session", get(session_info))
        .route("/api/v1/auth/password", post(change_password))
        .route("/api/v1/auth/news-seen", put(set_news_seen))
        .route("/api/v1/auth/tokens", get(list_tokens).post(create_token))
        .route("/api/v1/auth/tokens/{id}", delete(revoke_token))
        .route(
            "/api/v1/auth/codes",
            get(my_codes)
                .post(start_codes)
                .put(confirm_codes)
                .delete(remove_my_codes),
        )
        .route("/api/v1/auth/codes/backup", post(fresh_backup_codes))
        .route("/api/v1/admin/access", get(access))
        .route("/api/v1/admin/users/{id}/codes", delete(remove_codes))
        .route("/api/v1/admin/users", post(create_user))
        .route(
            "/api/v1/admin/users/{id}",
            axum::routing::patch(edit_user).delete(delete_user),
        )
        .route("/api/v1/admin/users/{id}/password", put(reset_password))
        .route("/api/v1/admin/groups", post(create_group))
        .route(
            "/api/v1/admin/groups/{name}",
            axum::routing::patch(edit_group).delete(delete_group),
        )
        .route("/api/v1/admin/registration", put(set_registration))
        .route(
            "/api/v1/admin/acl",
            get(export_acl)
                .post(import_acl)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route("/api/v1/admin/audit", get(audit_log))
        .route("/api/v1/admin/sites", post(hub::add_site))
        .route("/api/v1/admin/sites/{site}", delete(hub::remove_site))
        .route("/api/v1/sites", get(hub::list_sites))
        .route("/api/v1/sites/recordings", get(hub::all_recordings))
        .route("/api/v1/sites/{site}/{*path}", any(hub::at_site))
        .route("/api/v1/link", get(hub::connect))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            hub::site::accounts_are_the_hubs,
        ))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(axum::middleware::from_fn_with_state(
            ui::csp(state.turnstile.is_some()),
            ui::security_headers,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            count_egress,
        ))
        .with_state(state)
}

/// Count each HTTP response against its caller's class. WebSockets count
/// their own messages (see [`egress::Sock`]).
async fn count_egress(
    State(s): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(eg) = s.egress.clone() else {
        return next.run(req).await;
    };
    // Only a real login can be exempt, so a made-up cookie can't move
    // traffic off the budget. (Visitors never are; asking the database
    // about each of their requests would be a waste.)
    let creds =
        s.linked || bearer(req.headers()).is_some() || session_cookie(req.headers()).is_some();
    let class = if creds {
        s.caller(req.headers())
            .await
            .map_or(egress::Class::Limited, |c| c.class)
    } else {
        egress::Class::Limited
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
        eg.add(class, body + head as u64);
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

/// Run the API on its own thread, connected to a hub if this is a site with a small tokio runtime, so the DSP
/// threads stay plain std threads.
pub fn spawn(
    addr: std::net::SocketAddr,
    mut state: AppState,
    site_of: Option<hub::site::HubAddress>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    state.hub_address = site_of.as_ref().map(|h| h.shown.as_str().into());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("web")
        .enable_all()
        .build()?;
    let listener = rt.block_on(tokio::net::TcpListener::bind(addr))?;
    for a in state.nodes.iter().filter_map(|n| n.assistant.as_ref()) {
        a.connect(&state, rt.handle().clone());
    }
    if !state.nodes.is_empty() {
        node::local::listen(&state.recordings, state.nodes.clone())?;
    }
    std::thread::Builder::new()
        .name("web-main".into())
        .spawn(move || {
            rt.block_on(async move {
                if let Some(h) = site_of {
                    tokio::spawn(hub::site::stay_connected(state.clone(), h));
                }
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
