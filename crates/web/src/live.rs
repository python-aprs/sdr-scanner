//! Live data for the web UI: the spectrum the DSP thread publishes, the
//! channel list, and the `/api/v1/live` WebSocket that streams both with the
//! status snapshot.
//!
//! Wire format (server to client):
//!
//! - Text `{"type":"hello", ...}` once, then `{"type":"status", ...}` (the
//!   [`LiveStatus`](crate::LiveStatus) fields) about once a second. Callers
//!   who can't see the Live tab but can see another that updates live get
//!   no status and no spectrum, only `{"type":"budget","level":"ok"}`.
//! - Text `{"type":"packet", ...}` (the `/api/v1/packets` row fields) as
//!   each AX.25 frame is decoded, to callers allowed to see packets
//!   (`"packets": true` in the hello) while not paused.
//! - Text `{"type":"stored","recordings":12,"packets":34,"ft8":5}` at most
//!   once a second, naming the newest row of each kind the recorder has
//!   stored since the last one (kinds with nothing new are left out), to
//!   callers allowed to see that kind, paused or not: the Recordings,
//!   Packets and FT8 pages fetch what's new when it comes.
//! - Binary spectrum frames, little-endian: `u8` kind (1), three reserved
//!   bytes, `f64` start Hz, `f64` stop Hz, `f32` dB of value 0, `f32` dB per
//!   step of 255, then one `u8` per bin from start to stop.
//!
//! Client to server: text `{"type":"config","rate":2,"paused":false}`. The
//! spectrum rate is 1 to 5 frames a second (default 2); a paused client (a
//! hidden tab) gets status only, so it costs almost nothing.

use crate::egress::Level;
use crate::perm::{self, Perms};
use crate::{ApiError, AppState, Caller, Via};
use axum::extract::State;
use axum::extract::ws::{
    Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use scanner_store::Stored;
use scanner_store::index::PacketRow;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::broadcast;

/// The latest display spectrum.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Spectrum {
    /// Increases with each new frame.
    pub seq: u64,
    pub start_hz: f64,
    pub stop_hz: f64,
    /// dB per display bin, start to stop.
    pub db: Vec<f32>,
}

pub type SpectrumHandle = Arc<RwLock<Spectrum>>;

/// One watched frequency, as the channel list shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChannelInfo {
    pub freq_hz: f64,
    pub name: Option<String>,
    /// "channel", "repeater_output", "repeater_input", "grid", or "lockout"
    /// for a locked-out frequency that isn't a watched slot.
    pub kind: &'static str,
    pub mode: String,
    pub bandwidth_hz: f64,
    pub priority: bool,
    /// Shown on the spectrum but never opened.
    pub locked_out: bool,
    /// False if it is only played live.
    pub record: bool,
    /// Each recording is transcribed.
    pub transcribe: bool,
    /// Recorded with wide audio (`wide_audio` of its entry).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wide_audio: bool,
    /// Its recordings are left out of the decode queue (`decode = false` in
    /// the config file).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_decode: bool,
    /// For a repeater, the frequency of its other half (input or output)
    /// when that is watched too.
    pub pair_hz: Option<f64>,
    /// Lockout or priority differs from the channel list because of an edit
    /// (undo with `DELETE /api/v1/channels/{freq_hz}/override`).
    pub overridden: bool,
    /// Locked out automatically as a steady carrier, until an admin
    /// reviews it (an edit or Reset clears this).
    pub spur: bool,
    /// For an output several repeaters share (and its input): each one
    /// with its tone. Recordings are named after the one whose tone they
    /// carried. Left out when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<ChannelSite>,
}

/// One of the repeaters sharing a channel.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ChannelSite {
    pub name: String,
    /// `103.5` (CTCSS) or `D023N` (DCS), as recordings' `tone` is written.
    pub tone: Option<String>,
}

/// `updated_by` on a lockout the spur detector made.
pub const SPUR_DETECTOR: &str = "spur detector";

pub type ChannelsHandle = Arc<RwLock<Vec<ChannelInfo>>>;

/// Display bins per spectrum frame.
pub const SPECTRUM_BINS: usize = 1024;
const HEADER_LEN: usize = 28;
const MAX_RATE: u32 = 5;
const DEFAULT_RATE: u32 = 2;
/// How often a connection re-checks what it may see.
const RECHECK: Duration = Duration::from_secs(30);

/// Encode a spectrum frame (see the module docs).
pub fn encode_spectrum(s: &Spectrum) -> Vec<u8> {
    let (lo, hi) =
        s.db.iter()
            .filter(|v| v.is_finite())
            .fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    let (lo, hi) = if lo <= hi { (lo, hi) } else { (0.0, 0.0) };
    // At least 20 dB of range so a flat band doesn't amplify noise.
    let span = (hi - lo).max(20.0);
    let step = span / 255.0;
    let mut out = Vec::with_capacity(HEADER_LEN + s.db.len());
    out.extend_from_slice(&[1, 0, 0, 0]);
    out.extend_from_slice(&s.start_hz.to_le_bytes());
    out.extend_from_slice(&s.stop_hz.to_le_bytes());
    out.extend_from_slice(&lo.to_le_bytes());
    out.extend_from_slice(&step.to_le_bytes());
    out.extend(s.db.iter().map(|&v| {
        if v.is_finite() {
            ((v - lo) / step).round().clamp(0.0, 255.0) as u8
        } else {
            0
        }
    }));
    out
}

/// Refuse a WebSocket opened by a page on another site. Browsers send
/// cookies with cross-site WebSocket handshakes unless SameSite stops them,
/// so this is a second lock on the same door.
pub(crate) fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        // Not a browser (scripts, tests): nothing to check.
        return true;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let authority = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("")
        .trim_end_matches('/');
    !host.is_empty() && authority.eq_ignore_ascii_case(host)
}

#[derive(Deserialize)]
struct ClientMsg {
    #[serde(rename = "type")]
    kind: String,
    rate: Option<u32>,
    paused: Option<bool>,
}

/// Any of these is a reason to connect.
const SHOWN: &[&str] = &[
    perm::LIVE_VIEW,
    perm::RECORDINGS_VIEW,
    perm::PACKETS_VIEW,
    perm::FT8_VIEW,
    perm::DATA_VIEW,
];

fn may_see(perms: &Perms, r: &Stored) -> bool {
    perms.has(match r {
        Stored::Recording(_) => perm::RECORDINGS_VIEW,
        Stored::Packet(_) => perm::PACKETS_VIEW,
        Stored::Ft8(_) => perm::FT8_VIEW,
        Stored::Data(_) => perm::DATA_VIEW,
    })
}

pub(crate) async fn live_ws(
    State(s): State<AppState>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let caller = s.caller(&headers).await?;
    caller.require_any(SHOWN)?;
    if !same_origin(&headers) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "cross-site WebSocket refused".into(),
        ));
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return Ok(e.into_response()),
    };
    Ok(ws
        .max_message_size(4096)
        .on_upgrade(move |sock| async move {
            if let Err(e) = run(sock, s, headers, caller).await {
                // A closed tab is the usual reason; nothing to report.
                let _ = e;
            }
        }))
}

async fn run(
    sock: WebSocket,
    s: AppState,
    headers: HeaderMap,
    caller: Caller,
) -> Result<(), axum::Error> {
    let mut sock = crate::egress::Sock::new(sock, s.meter(caller.class));
    let perms = caller.perms;
    // Packets are shown to whoever may read the packet list.
    let mut packets = perms.has(perm::PACKETS_VIEW).then(|| s.packets.subscribe());
    let mut stored = Some(s.stored.subscribe());
    let mut news = News::default();
    // Pages at the hub read its copy, which gets the row a moment later.
    let hold = match caller.via {
        Via::Hub(_) => Duration::from_secs(3),
        _ => Duration::ZERO,
    };
    let hello = serde_json::json!({
        "type": "hello",
        "bins": SPECTRUM_BINS,
        "max_rate": MAX_RATE,
        "rate": DEFAULT_RATE,
        "packets": packets.is_some(),
    });
    sock.send(Message::Text(hello.to_string().into())).await?;
    let mut rate = DEFAULT_RATE;
    let mut paused = false;
    let mut last_seq = u64::MAX;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let start = tokio::time::Instant::now();
    let mut next_spectrum = start;
    let mut next_status = start;
    let mut next_check = start + RECHECK;
    loop {
        tokio::select! {
            msg = sock.recv() => {
                let Some(msg) = msg else { return Ok(()) };
                match msg? {
                    Message::Text(t) => {
                        if let Ok(m) = serde_json::from_str::<ClientMsg>(&t)
                            && m.kind == "config"
                        {
                            if let Some(r) = m.rate {
                                rate = r.clamp(1, MAX_RATE);
                            }
                            if let Some(p) = m.paused {
                                paused = p;
                            }
                        }
                    }
                    Message::Close(_) => return Ok(()),
                    Message::Binary(_) => {
                        let _ = sock.send(Message::Close(None)).await;
                        return Ok(());
                    }
                    _ => {}
                }
            }
            pkt = next_packet(&mut packets) => match pkt {
                Ok(p) => {
                    if !paused && sock.meter.level() != Level::Spent {
                        let mut v = serde_json::to_value(&*p).unwrap_or_default();
                        v["type"] = "packet".into();
                        sock.send(Message::Text(v.to_string().into())).await?;
                    }
                }
                // A slow client misses some; the Packets page has them all.
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => packets = None,
            },
            row = next_stored(&mut stored) => match row {
                Ok(r) if may_see(&perms, &r) => news.add(r),
                Ok(_) => {}
                // Missed some: the next one names a later row anyway.
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => stored = None,
            },
            _ = tick.tick() => {
                let now = tokio::time::Instant::now();
                if now >= next_check {
                    next_check = now + RECHECK;
                    let new = s.caller(&headers).await.map(|c| c.perms).unwrap_or_default();
                    // Something changed (a logout, a group edited): the
                    // page reconnects and shows what it now may.
                    if new != perms {
                        let _ = sock.send(Message::Close(None)).await;
                        return Ok(());
                    }
                }
                if now >= next_status {
                    next_status = now + Duration::from_secs(1);
                    let level = sock.meter.level();
                    let v = if perms.has(perm::LIVE_VIEW) {
                        let snap = s.status.read().map(|g| g.clone()).unwrap_or_default();
                        let mut v = serde_json::to_value(&snap).unwrap_or_default();
                        v["type"] = "status".into();
                        v["channels_rev"] = s.channels_rev.load(Relaxed).into();
                        v["budget"] = serde_json::to_value(level).unwrap_or_default();
                        v
                    } else {
                        serde_json::json!({ "type": "budget", "level": level })
                    };
                    sock.send(Message::Text(v.to_string().into())).await?;
                    if let Some(v) = news.take(hold)
                        && sock.meter.level() != Level::Spent
                    {
                        sock.send(Message::Text(v.to_string().into())).await?;
                    }
                }
                // Near the data budget, those it holds for get one frame a
                // second; once it is spent, none.
                let level = sock.meter.level();
                if !paused
                    && level != Level::Spent
                    && now >= next_spectrum
                    && perms.has(perm::LIVE_VIEW)
                {
                    let rate = if level == Level::Low { 1 } else { rate };
                    next_spectrum = now + Duration::from_millis(1000 / rate as u64);
                    let frame = s
                        .spectrum
                        .read()
                        .ok()
                        .filter(|g| g.seq != last_seq && !g.db.is_empty())
                        .map(|g| {
                            last_seq = g.seq;
                            encode_spectrum(&g)
                        });
                    if let Some(f) = frame {
                        sock.send(Message::Binary(f.into())).await?;
                    }
                }
            }
        }
    }
}

/// Rows stored since the last `stored` message, and when each came.
#[derive(Default)]
struct News(Vec<(tokio::time::Instant, Stored)>);

impl News {
    fn add(&mut self, r: Stored) {
        self.0.push((tokio::time::Instant::now(), r));
    }

    /// The `stored` message, naming the newest of each kind among what came
    /// at least `hold` ago; `None` without any.
    fn take(&mut self, hold: Duration) -> Option<serde_json::Value> {
        let n = self.0.partition_point(|(at, _)| at.elapsed() >= hold);
        if n == 0 {
            return None;
        }
        let mut v = serde_json::json!({ "type": "stored" });
        for (_, r) in self.0.drain(..n) {
            let (kind, id) = match r {
                Stored::Recording(id) => ("recordings", id),
                Stored::Packet(id) => ("packets", id),
                Stored::Ft8(id) => ("ft8", id),
                Stored::Data(id) => ("data", id),
            };
            v[kind] = v[kind].as_i64().map_or(id, |o| o.max(id)).into();
        }
        Some(v)
    }
}

/// The next stored row, or never when this client gets none.
async fn next_stored(
    rx: &mut Option<broadcast::Receiver<Stored>>,
) -> Result<Stored, broadcast::error::RecvError> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// The next decoded packet, or never when this client gets none.
async fn next_packet(
    rx: &mut Option<broadcast::Receiver<Arc<PacketRow>>>,
) -> Result<Arc<PacketRow>, broadcast::error::RecvError> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_news_names_the_newest_of_each_kind() {
        let (mut n, now) = (News::default(), Duration::ZERO);
        assert!(n.take(now).is_none());
        n.add(Stored::Packet(5));
        n.add(Stored::Recording(9));
        n.add(Stored::Packet(7));
        n.add(Stored::Packet(6));
        assert!(n.take(Duration::from_secs(60)).is_none(), "held back");
        let v = n.take(now).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "stored", "recordings": 9, "packets": 7})
        );
        assert!(n.take(now).is_none(), "taken");
    }

    #[test]
    fn spectrum_frames_round_trip_within_a_step() {
        let s = Spectrum {
            seq: 1,
            start_hz: 144e6,
            stop_hz: 148e6,
            db: vec![-100.0, -60.0, -99.5, f32::NAN, -80.0],
        };
        let f = encode_spectrum(&s);
        assert_eq!(f.len(), HEADER_LEN + 5);
        assert_eq!(f[0], 1);
        let start = f64::from_le_bytes(f[4..12].try_into().unwrap());
        let stop = f64::from_le_bytes(f[12..20].try_into().unwrap());
        let lo = f32::from_le_bytes(f[20..24].try_into().unwrap());
        let step = f32::from_le_bytes(f[24..28].try_into().unwrap());
        assert_eq!((start, stop), (144e6, 148e6));
        assert_eq!(lo, -100.0);
        assert!((step - 40.0 / 255.0).abs() < 1e-6);
        for (i, want) in [(0, -100.0), (1, -60.0), (2, -99.5), (4, -80.0)] {
            let got = lo + f[HEADER_LEN + i] as f32 * step;
            assert!(
                (got - want).abs() <= step / 2.0 + 1e-4,
                "{i}: {got} vs {want}"
            );
        }
        assert_eq!(f[HEADER_LEN + 3], 0, "NaN encodes as the floor");
    }

    #[test]
    fn websocket_origin_must_match_host() {
        let h = |origin: Option<&str>, host: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::HOST, host.parse().unwrap());
            if let Some(o) = origin {
                m.insert(header::ORIGIN, o.parse().unwrap());
            }
            same_origin(&m)
        };
        assert!(h(None, "scanner.local:8080"));
        assert!(h(Some("http://scanner.local:8080"), "scanner.local:8080"));
        assert!(h(Some("https://Scanner.example"), "scanner.example"));
        assert!(!h(Some("https://evil.example"), "scanner.example"));
        assert!(!h(Some("https://scanner.example.evil"), "scanner.example"));
        assert!(!h(Some("null"), "scanner.example"));
    }
}
