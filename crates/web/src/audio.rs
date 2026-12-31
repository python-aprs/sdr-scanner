//! Live listening: the DSP thread's live audio, encoded to Opus only while
//! someone listens, and streamed over the `/api/v1/audio` WebSocket.
//!
//! Wire format (server to client):
//!
//! - Text `{"type":"start","id":7,"freq_hz":146520000.0,"priority":false}`
//!   when a transmission this listener gets begins, and `{"type":"end","id":7}`
//!   when it ends.
//! - Text `{"type":"ping"}` now and then while audio is sent (see below).
//! - Binary audio frames, little-endian: `u8` kind (2), `u24` when the frame
//!   was made, in 10 ms since the `hello` (it wraps; `"clock":true` in the
//!   hello says it is there), `u32` transmission id, `u32` frame sequence
//!   number, then one Opus packet of 40 ms (mono, at the transmission's audio rate, 8 kHz by
//!   default; about 12 kb/s).
//!
//! Client to server: text
//! `{"type":"listen","mode":"best","pins":[146520000],"mutes":[146940000]}`.
//! Pins and mutes are channel frequencies (a transmission within 3 kHz
//! matches); the page keeps them per tab. Modes:
//!
//! - `selected`: only pinned channels.
//! - `best`: one transmission at a time, the strongest that isn't muted
//!   (pins don't matter here).
//! - `all`: everything that isn't muted, mixed by the browser.
//! - `off`: nothing.
//!
//! A client that sends `"acks":true` with it answers each `ping` with
//! `{"type":"pong"}`. One that stops answering is asleep or gone, so the
//! connection is dropped rather than filled with audio that would all play
//! late; the page connects again when it wakes.
//!
//! Older pages' `follow` means `best`, and `freqs` with `"freqs": [...]`
//! means `selected` with those pins.
//! Squelched channels send nothing, so silence costs no bandwidth.

use crate::egress::Sock;
use crate::perm;
use crate::{ApiError, AppState, Caller};
use axum::extract::State;
use axum::extract::ws::{
    Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use scanner_core::scanner::LiveAudio;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// Opus frame length.
pub const FRAME_MS: usize = 40;
/// Opus bitrate for 8 kHz narrowband voice.
pub const BITRATE: i32 = 12_000;
const HEADER_LEN: usize = 12;
const RECHECK: Duration = Duration::from_secs(30);
/// How often a listener getting audio is asked whether it is still there.
const PING_EVERY: Duration = Duration::from_secs(2);
/// A listener that hasn't answered (or taken a frame) for this long is gone.
const ANSWER: Duration = Duration::from_secs(10);
/// Audio older than this isn't sent.
const STALE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum HubMsg {
    Start {
        id: u64,
        freq: f64,
        priority: bool,
    },
    Frame {
        id: u64,
        seq: u32,
        at: Instant,
        packet: Vec<u8>,
    },
    End {
        id: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Stream {
    freq: f64,
    priority: bool,
    /// Order of arrival (first come first, among equals in "best" mode).
    order: u64,
}

/// Fan-out point between the encoder thread and the listeners.
pub struct AudioHub {
    listeners: AtomicUsize,
    tx: broadcast::Sender<Arc<HubMsg>>,
    active: Mutex<HashMap<u64, Stream>>,
    next_order: AtomicUsize,
}

impl AudioHub {
    pub fn new() -> Arc<Self> {
        Arc::new(AudioHub {
            listeners: AtomicUsize::new(0),
            tx: broadcast::channel(512).0,
            active: Mutex::new(HashMap::new()),
            next_order: AtomicUsize::new(0),
        })
    }

    /// Whether anyone is listening (the DSP thread produces live audio only
    /// then).
    pub fn wanted(&self) -> bool {
        self.listeners.load(Ordering::Relaxed) > 0
    }

    fn publish(&self, m: HubMsg) {
        {
            let mut a = self.active.lock().unwrap_or_else(|p| p.into_inner());
            match &m {
                HubMsg::Start { id, freq, priority } => {
                    let order = self.next_order.fetch_add(1, Ordering::Relaxed) as u64;
                    a.insert(
                        *id,
                        Stream {
                            freq: *freq,
                            priority: *priority,
                            order,
                        },
                    );
                }
                HubMsg::End { id } => {
                    a.remove(id);
                }
                HubMsg::Frame { .. } => {}
            }
        }
        // No receivers is fine.
        let _ = self.tx.send(Arc::new(m));
    }

    /// Start the encoder thread. Send it the DSP thread's live audio.
    pub fn spawn_encoder(
        self: &Arc<Self>,
    ) -> std::io::Result<std::sync::mpsc::Sender<Vec<LiveAudio>>> {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<LiveAudio>>();
        let hub = self.clone();
        std::thread::Builder::new()
            .name("live-audio".into())
            .spawn(move || {
                let mut enc = Encoders::default();
                while let Ok(batch) = rx.recv() {
                    for item in batch {
                        enc.handle(item, &mut |m| hub.publish(m));
                    }
                }
            })?;
        Ok(tx)
    }
}

struct Encoding {
    enc: opus::Encoder,
    frame: usize,
    buf: Vec<f32>,
    seq: u32,
}

/// One Opus encoder per transmission.
#[derive(Default)]
pub struct Encoders {
    open: HashMap<u64, Encoding>,
}

impl Encoders {
    pub fn handle(&mut self, item: LiveAudio, out: &mut impl FnMut(HubMsg)) {
        match item {
            LiveAudio::Start {
                id,
                freq,
                priority,
                audio_rate,
            } => {
                let Ok(mut enc) =
                    opus::Encoder::new(audio_rate, opus::Channels::Mono, opus::Application::Voip)
                else {
                    // Not an Opus rate (8, 12, 16, 24 or 48 kHz): not offered live.
                    return;
                };
                let _ = enc.set_bitrate(opus::Bitrate::Bits(BITRATE));
                self.open.insert(
                    id,
                    Encoding {
                        enc,
                        frame: audio_rate as usize * FRAME_MS / 1000,
                        buf: Vec::new(),
                        seq: 0,
                    },
                );
                out(HubMsg::Start { id, freq, priority });
            }
            LiveAudio::Audio { id, samples } => {
                if let Some(e) = self.open.get_mut(&id) {
                    e.buf.extend_from_slice(&samples);
                    e.drain(id, false, out);
                }
            }
            LiveAudio::End { id } => {
                if let Some(mut e) = self.open.remove(&id) {
                    e.drain(id, true, out);
                    out(HubMsg::End { id });
                }
            }
        }
    }
}

impl Encoding {
    fn drain(&mut self, id: u64, last: bool, out: &mut impl FnMut(HubMsg)) {
        if last && !self.buf.is_empty() {
            let pad = self.frame - self.buf.len() % self.frame;
            if pad < self.frame {
                self.buf.extend(std::iter::repeat_n(0.0, pad));
            }
        }
        let mut packet = [0u8; 1500];
        let mut used = 0;
        while self.buf.len() - used >= self.frame {
            if let Ok(n) = self
                .enc
                .encode_float(&self.buf[used..used + self.frame], &mut packet)
            {
                out(HubMsg::Frame {
                    id,
                    seq: self.seq,
                    at: Instant::now(),
                    packet: packet[..n].to_vec(),
                });
            }
            self.seq = self.seq.wrapping_add(1);
            used += self.frame;
        }
        self.buf.drain(..used);
    }
}

/// Encode an audio frame message (see the module docs).
pub fn encode_frame(id: u64, seq: u32, since_hello: Duration, packet: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_LEN + packet.len());
    v.push(2);
    v.extend_from_slice(&((since_hello.as_millis() / 10) as u32).to_le_bytes()[..3]);
    v.extend_from_slice(&(id as u32).to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(packet);
    v
}

/// Pins and mutes match a transmission on the same channel: within this.
const MATCH_HZ: f64 = 3e3;
/// "best" moves to another transmission only when it is this much stronger
/// than the one playing, so two similar signals don't trade places.
const BEST_MARGIN_DB: f32 = 3.0;
/// How often "best" looks at signal strengths again.
const BEST_EVERY: Duration = Duration::from_millis(500);
/// Most pins or mutes one listener may send.
const MAX_LIST: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Off,
    Selected,
    Best,
    All,
}

#[derive(Deserialize)]
struct ClientMsg {
    #[serde(rename = "type")]
    kind: String,
    mode: Option<String>,
    pins: Option<Vec<f64>>,
    mutes: Option<Vec<f64>>,
    /// The pins, as pages before "selected" sent them (mode "freqs").
    freqs: Option<Vec<f64>>,
    /// It answers pings.
    #[serde(default)]
    acks: bool,
}

/// Whether a listener is still there, by its answers to pings.
struct Presence {
    /// It said it answers (pages before that never do).
    acks: bool,
    last_ping: Instant,
    waiting: bool,
}

impl Presence {
    fn gone(&self, now: Instant) -> bool {
        self.acks && self.waiting && now.duration_since(self.last_ping) > ANSWER
    }

    /// Whether to send a ping now; the caller then does.
    fn ping(&mut self, now: Instant) -> bool {
        let due = self.acks && !self.waiting && now.duration_since(self.last_ping) >= PING_EVERY;
        if due {
            self.last_ping = now;
            self.waiting = true;
        }
        due
    }
}

fn near(list: &[f64], freq: f64) -> bool {
    list.iter().any(|&x| (x - freq).abs() <= MATCH_HZ)
}

/// Which transmissions one listener gets.
struct Selector {
    mode: Mode,
    /// Channels this listener always hears (mode "selected").
    pins: Vec<f64>,
    /// Channels this listener never hears.
    mutes: Vec<f64>,
    /// Streams this listener has been told about (sent "start").
    sending: Vec<u64>,
    /// The stream "best" is playing.
    best: Option<u64>,
}

impl Selector {
    fn new() -> Self {
        Selector {
            mode: Mode::Off,
            pins: Vec::new(),
            mutes: Vec::new(),
            sending: Vec::new(),
            best: None,
        }
    }

    fn set(&mut self, m: ClientMsg) {
        let list = |v: Option<Vec<f64>>| -> Vec<f64> {
            v.unwrap_or_default()
                .into_iter()
                .filter(|f| f.is_finite())
                .take(MAX_LIST)
                .collect()
        };
        let mut pins = list(m.pins);
        self.mode = match m.mode.as_deref() {
            Some("selected") => Mode::Selected,
            Some("best") | Some("follow") => Mode::Best,
            Some("all") => Mode::All,
            Some("freqs") => {
                pins = list(m.freqs);
                Mode::Selected
            }
            _ => Mode::Off,
        };
        self.pins = pins;
        self.mutes = list(m.mutes);
    }

    /// Whether this listener could hear anything (the DSP thread makes live
    /// audio only while someone could).
    fn listening(&self) -> bool {
        match self.mode {
            Mode::Off => false,
            Mode::Selected => !self.pins.is_empty(),
            Mode::Best | Mode::All => true,
        }
    }

    /// The streams this listener should get now. `snr` gives the current
    /// signal strength on a frequency, if the status has it yet.
    fn want(
        &mut self,
        active: &HashMap<u64, Stream>,
        snr: impl Fn(f64) -> Option<f32>,
    ) -> Vec<u64> {
        let pick = |f: &dyn Fn(&Stream) -> bool| -> Vec<u64> {
            active
                .iter()
                .filter(|(_, s)| f(s))
                .map(|(id, _)| *id)
                .collect()
        };
        match self.mode {
            Mode::Off => {
                self.best = None;
                Vec::new()
            }
            Mode::Selected => {
                self.best = None;
                pick(&|s| near(&self.pins, s.freq) && !near(&self.mutes, s.freq))
            }
            Mode::All => {
                self.best = None;
                pick(&|s| !near(&self.mutes, s.freq))
            }
            Mode::Best => {
                self.best = best_pick(active, &snr, &self.mutes, self.best);
                self.best.into_iter().collect()
            }
        }
    }
}

/// The transmission "best" should play: the strongest one that isn't
/// muted (the earliest, among equals and ones not yet measured). It stays
/// with `current` unless another beats it by [`BEST_MARGIN_DB`].
fn best_pick(
    active: &HashMap<u64, Stream>,
    snr: &impl Fn(f64) -> Option<f32>,
    mutes: &[f64],
    current: Option<u64>,
) -> Option<u64> {
    let level = |s: &Stream| snr(s.freq).unwrap_or(f32::NEG_INFINITY);
    let top = active
        .iter()
        .filter(|(_, s)| !near(mutes, s.freq))
        .max_by(|a, b| {
            level(a.1)
                .total_cmp(&level(b.1))
                .then(b.1.order.cmp(&a.1.order))
        });
    let cur = current.and_then(|c| {
        active
            .get(&c)
            .filter(|s| !near(mutes, s.freq))
            .map(|s| (c, s))
    });
    match (cur, top) {
        (Some((c, cs)), Some((t, ts))) if *t != c && level(ts) > level(cs) + BEST_MARGIN_DB => {
            Some(*t)
        }
        (Some((c, _)), _) => Some(c),
        (None, top) => top.map(|(id, _)| *id),
    }
}

struct ListenerGuard<'a> {
    hub: &'a AudioHub,
    counted: bool,
}

impl ListenerGuard<'_> {
    fn set(&mut self, on: bool) {
        if on != self.counted {
            if on {
                self.hub.listeners.fetch_add(1, Ordering::Relaxed);
            } else {
                self.hub.listeners.fetch_sub(1, Ordering::Relaxed);
            }
            self.counted = on;
        }
    }
}

impl Drop for ListenerGuard<'_> {
    fn drop(&mut self) {
        self.set(false);
    }
}

pub(crate) async fn audio_ws(
    State(s): State<AppState>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let caller = s.caller(&headers).await?;
    caller.require(perm::LIVE_LISTEN)?;
    if s.egress_level(caller.class) == crate::egress::Level::Spent {
        return Err(crate::budget_spent());
    }
    if !crate::live::same_origin(&headers) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "cross-site WebSocket refused".into(),
        ));
    }
    let Some(hub) = s.audio.clone() else {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "live audio is not available on this scanner".into(),
        ));
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return Ok(e.into_response()),
    };
    Ok(ws
        .max_message_size(16 * 1024)
        .on_upgrade(move |sock| async move {
            let _ = run(sock, s, hub, headers, caller).await;
        }))
}

async fn run(
    sock: WebSocket,
    s: AppState,
    hub: Arc<AudioHub>,
    headers: HeaderMap,
    caller: Caller,
) -> Result<(), axum::Error> {
    let mut sock = Sock::new(sock, s.meter(caller.class));
    let mut rx = hub.tx.subscribe();
    let mut guard = ListenerGuard {
        hub: &hub,
        counted: false,
    };
    let mut sel = Selector::new();
    let mut check = tokio::time::interval(RECHECK);
    check.tick().await;
    let mut best_tick = tokio::time::interval(BEST_EVERY);
    best_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let opened = Instant::now();
    let mut presence = Presence {
        acks: false,
        last_ping: opened,
        waiting: false,
    };
    sock.send(Message::Text(
        serde_json::json!({"type": "hello", "frame_ms": FRAME_MS, "clock": true})
            .to_string()
            .into(),
    ))
    .await?;
    loop {
        tokio::select! {
            msg = sock.recv() => {
                let Some(msg) = msg else { return Ok(()) };
                match msg? {
                    Message::Text(t) => {
                        let Ok(m) = serde_json::from_str::<ClientMsg>(&t) else { continue };
                        if m.kind == "pong" {
                            presence.waiting = false;
                        }
                        if m.kind != "listen" {
                            continue;
                        }
                        presence.acks = m.acks;
                        sel.set(m);
                        guard.set(sel.listening());
                        // Re-evaluate what this listener gets right away.
                        reconcile(&mut sock, &mut sel, &hub, &s).await?;
                    }
                    Message::Close(_) => return Ok(()),
                    _ => {}
                }
            }
            m = rx.recv() => {
                let m = match m {
                    Ok(m) => m,
                    // Fell behind: skip what was missed, which may include
                    // starts and ends.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        reconcile(&mut sock, &mut sel, &hub, &s).await?;
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                };
                match &*m {
                    HubMsg::Start { .. } | HubMsg::End { .. } => {
                        reconcile(&mut sock, &mut sel, &hub, &s).await?;
                    }
                    HubMsg::Frame { id, seq, at, packet } => {
                        if sel.sending.contains(id) && at.elapsed() < STALE {
                            if sock.meter.level() == crate::egress::Level::Spent {
                                // Out of data for the month: say so and stop.
                                let v = serde_json::json!({"type": "budget", "level": "spent"});
                                let _ = sock.send(Message::Text(v.to_string().into())).await;
                                let _ = sock.send(Message::Close(None)).await;
                                return Ok(());
                            }
                            let now = Instant::now();
                            if presence.gone(now) {
                                return Ok(());
                            }
                            let since = at.saturating_duration_since(opened);
                            let frame = Message::Binary(encode_frame(*id, *seq, since, packet).into());
                            match tokio::time::timeout(ANSWER, sock.send(frame)).await {
                                Ok(sent) => sent?,
                                Err(_) => return Ok(()),
                            }
                            if presence.ping(now) {
                                sock.send(Message::Text(r#"{"type":"ping"}"#.into())).await?;
                            }
                        }
                    }
                }
            }
            _ = best_tick.tick() => {
                // Signal strengths change while transmissions go on.
                if sel.mode == Mode::Best {
                    reconcile(&mut sock, &mut sel, &hub, &s).await?;
                }
            }
            _ = check.tick() => {
                // Logged out, or no longer allowed.
                if !s.caller(&headers).await.is_ok_and(|c| c.has(perm::LIVE_LISTEN)) {
                    let _ = sock.send(Message::Close(None)).await;
                    return Ok(());
                }
            }
        }
    }
}

/// Bring what this listener gets in line with what is on the air: "end"
/// for streams it should no longer get, "start" (in order of arrival) for
/// new ones.
async fn reconcile(
    sock: &mut Sock,
    sel: &mut Selector,
    hub: &AudioHub,
    s: &AppState,
) -> Result<(), axum::Error> {
    let active = hub.active.lock().map(|a| a.clone()).unwrap_or_default();
    let levels: Vec<(f64, f32)> = if sel.mode == Mode::Best && active.len() > 1 {
        s.status
            .read()
            .map(|g| g.active.iter().map(|a| (a.freq_hz, a.snr_db)).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let snr = |f: f64| {
        levels
            .iter()
            .filter(|(x, _)| (x - f).abs() <= MATCH_HZ)
            .map(|(_, v)| *v)
            .reduce(f32::max)
    };
    let want = sel.want(&active, snr);
    for id in sel.sending.clone() {
        if !want.contains(&id) {
            send_end(sock, id).await?;
        }
    }
    sel.sending.retain(|id| want.contains(id));
    let mut new: Vec<(u64, Stream)> = want
        .into_iter()
        .filter(|id| !sel.sending.contains(id))
        .filter_map(|id| active.get(&id).map(|st| (id, *st)))
        .collect();
    new.sort_by_key(|(_, st)| st.order);
    for (id, st) in new {
        send_start(sock, id, &st).await?;
        sel.sending.push(id);
    }
    Ok(())
}

async fn send_start(sock: &mut Sock, id: u64, st: &Stream) -> Result<(), axum::Error> {
    let v = serde_json::json!({
        "type": "start", "id": id as u32, "freq_hz": st.freq, "priority": st.priority,
    });
    sock.send(Message::Text(v.to_string().into())).await
}

async fn send_end(sock: &mut Sock, id: u64) -> Result<(), axum::Error> {
    let v = serde_json::json!({"type": "end", "id": id as u32});
    sock.send(Message::Text(v.to_string().into())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoders_frame_audio_and_flush_at_the_end() {
        let mut e = Encoders::default();
        let mut got = Vec::new();
        e.handle(
            LiveAudio::Start {
                id: 3,
                freq: 146.52e6,
                priority: false,
                audio_rate: 8000,
            },
            &mut |m| got.push(m),
        );
        // 0.5 s of a 1 kHz tone in uneven pieces.
        let tone: Vec<f32> = (0..4000)
            .map(|i| 0.5 * (i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 8000.0).sin())
            .collect();
        for piece in tone.chunks(777) {
            e.handle(
                LiveAudio::Audio {
                    id: 3,
                    samples: piece.to_vec(),
                },
                &mut |m| got.push(m),
            );
        }
        e.handle(LiveAudio::End { id: 3 }, &mut |m| got.push(m));
        assert!(matches!(got[0], HubMsg::Start { id: 3, .. }));
        assert!(matches!(got.last(), Some(HubMsg::End { id: 3 })));
        let frames: Vec<&Vec<u8>> = got
            .iter()
            .filter_map(|m| match m {
                HubMsg::Frame { packet, .. } => Some(packet),
                _ => None,
            })
            .collect();
        // 500 ms in 40 ms frames, the last one padded.
        assert_eq!(frames.len(), 13);
        let bytes: usize = frames.iter().map(|p| p.len()).sum();
        // ~12 kb/s: about 750 bytes for half a second (allow slack).
        assert!(bytes < 1200, "{bytes} bytes");
        // Decodes back to a tone.
        let mut dec = opus::Decoder::new(8000, opus::Channels::Mono).unwrap();
        let mut pcm = vec![0f32; 320];
        let mut energy = 0.0;
        for p in &frames[2..10] {
            let n = dec.decode_float(p, &mut pcm, false).unwrap();
            assert_eq!(n, 320);
            energy += pcm.iter().map(|v| v * v).sum::<f32>();
        }
        assert!(energy / (8.0 * 320.0) > 0.05, "decoded energy {energy}");
        // Audio for an unknown or unsupported stream is ignored.
        got.clear();
        e.handle(
            LiveAudio::Start {
                id: 4,
                freq: 1.0,
                priority: false,
                audio_rate: 11025,
            },
            &mut |m| got.push(m),
        );
        e.handle(
            LiveAudio::Audio {
                id: 4,
                samples: vec![0.0; 1000],
            },
            &mut |m| got.push(m),
        );
        assert!(got.is_empty());
    }

    fn streams(list: &[(u64, f64, u64)]) -> HashMap<u64, Stream> {
        list.iter()
            .map(|&(id, freq, order)| {
                (
                    id,
                    Stream {
                        freq,
                        priority: false,
                        order,
                    },
                )
            })
            .collect()
    }

    fn listen(sel: &mut Selector, json: &str) {
        sel.set(serde_json::from_str(json).unwrap());
    }

    #[test]
    fn best_takes_the_strongest_unmuted_and_holds_against_small_gains() {
        let a = streams(&[(1, 146.52e6, 5), (2, 146.84e6, 3), (3, 146.94e6, 9)]);
        let levels = |f: f64| match f as u64 {
            146_520_000 => Some(20.0),
            146_840_000 => Some(10.0),
            _ => None,
        };
        assert_eq!(best_pick(&HashMap::new(), &levels, &[], None), None);
        assert_eq!(best_pick(&a, &levels, &[], None), Some(1));
        // Muted (within 3 kHz) never plays, even when strongest.
        assert_eq!(best_pick(&a, &levels, &[146.521e6], None), Some(2));
        // Holds the one playing unless another is 3 dB stronger.
        let close = |f: f64| match f as u64 {
            146_520_000 => Some(12.0),
            146_840_000 => Some(10.0),
            _ => None,
        };
        assert_eq!(best_pick(&a, &close, &[], Some(2)), Some(2));
        assert_eq!(best_pick(&a, &levels, &[], Some(2)), Some(1));
        // Nothing measured yet: the earliest.
        assert_eq!(best_pick(&a, &|_| None, &[], None), Some(2));
        // The one playing ended or got muted: move on.
        assert_eq!(best_pick(&a, &levels, &[], Some(7)), Some(1));
        assert_eq!(best_pick(&a, &levels, &[146.52e6], Some(1)), Some(2));
    }

    #[test]
    fn selected_plays_pins_and_all_skips_mutes() {
        let a = streams(&[(1, 146.52e6, 1), (2, 146.84e6, 2), (3, 146.94e6, 3)]);
        let mut sel = Selector::new();
        assert!(!sel.listening());
        listen(
            &mut sel,
            r#"{"type":"listen","mode":"selected","pins":[],"mutes":[146940000]}"#,
        );
        assert!(!sel.listening(), "selected with no pins hears nothing");
        listen(
            &mut sel,
            r#"{"type":"listen","mode":"selected","pins":[146521000],"mutes":[146940000]}"#,
        );
        assert!(sel.listening());
        assert_eq!(sel.want(&a, |_| None), vec![1]);
        listen(
            &mut sel,
            r#"{"type":"listen","mode":"all","pins":[146520000],"mutes":[146940000]}"#,
        );
        let mut got = sel.want(&a, |_| None);
        got.sort();
        assert_eq!(got, vec![1, 2]);
        // Best ignores pins.
        listen(
            &mut sel,
            r#"{"type":"listen","mode":"best","pins":[146520000],"mutes":[]}"#,
        );
        let snr = |f: f64| {
            Some(if f > 146.8e6 && f < 146.9e6 {
                30.0
            } else {
                5.0
            })
        };
        assert_eq!(sel.want(&a, snr), vec![2]);
        // Older pages.
        listen(
            &mut sel,
            r#"{"type":"listen","mode":"freqs","freqs":[146940000]}"#,
        );
        assert_eq!(sel.mode, Mode::Selected);
        assert_eq!(sel.want(&a, |_| None), vec![3]);
        listen(&mut sel, r#"{"type":"listen","mode":"follow"}"#);
        assert_eq!(sel.mode, Mode::Best);
        listen(
            &mut sel,
            r#"{"type":"listen","mode":"off","pins":[146520000]}"#,
        );
        assert!(!sel.listening());
        assert!(sel.want(&a, |_| None).is_empty());
    }

    #[test]
    fn a_listener_that_stops_answering_is_gone() {
        let t = Instant::now();
        let s = |n| t + Duration::from_secs(n);
        let mut p = Presence {
            acks: true,
            last_ping: t,
            waiting: false,
        };
        assert!(!p.ping(s(1)));
        assert!(p.ping(s(2)));
        assert!(!p.ping(s(5)), "one at a time");
        assert!(!p.gone(s(12)));
        assert!(p.gone(s(13)));
        p.waiting = false;
        assert!(!p.gone(s(3600)), "answered, then silence on the air");
        // Pages that never said they answer are left alone.
        p.acks = false;
        assert!(!p.ping(s(4000)));
        p.waiting = true;
        assert!(!p.gone(s(4000)));
    }

    #[test]
    fn frames_carry_time_id_and_sequence() {
        let f = encode_frame(7, 42, Duration::from_millis(5_130), &[9, 8, 7]);
        assert_eq!(&f[..4], &[2, 1, 2, 0], "kind, then 513 in 24 bits");
        assert_eq!(u32::from_le_bytes(f[4..8].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(f[8..12].try_into().unwrap()), 42);
        assert_eq!(&f[12..], &[9, 8, 7]);
    }
}
