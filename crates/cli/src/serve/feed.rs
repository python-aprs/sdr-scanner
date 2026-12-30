//! A radio next to the scanner's antenna, such as an AllStarLink node,
//! telling the scanner what it hears and when it transmits (`--feed`).
//!
//! While the node transmits it overloads the scanner's receiver, so the
//! scanner pauses (see [`Scanner::set_paused`]) and takes that channel from
//! the node instead: the node streams what it receives and what it sends,
//! and each over is recorded and played live like any other. While a node is
//! connected the scanner doesn't record the node's channel off the air, or
//! every over would be there twice.
//!
//! The protocol is one TCP connection, client to scanner. First a line,
//!
//! ```text
//! SCANFEED1 <frequency in Hz>\n
//! ```
//!
//! then frames, little-endian:
//!
//! | Bytes | |
//! |---|---|
//! | 1 | flags: bit 0 the node is receiving a signal, bit 1 it is transmitting |
//! | 1 | 0 |
//! | 2 | number of samples, at most [`MAX_SAMPLES`]; may be 0 |
//! | 2 each | 8 kHz mono signed 16-bit audio |
//!
//! Send a frame at once when the flags change, and one at least every
//! second: after [`SILENCE`] without one the connection is closed, so a node
//! that hangs can't leave the scanner paused. There is no login, so keep the
//! address on loopback.
//!
//! The node's audio also goes to a packet decoder, on its own thread, so packets on
//! the node's channel are stored like those decoded off the air. A packet
//! burst is muted from its preamble, as [`AutoDetect`] does for the
//! scanner's own channels, and an over that is only packet is not recorded
//! as audio.
//!
//! [`AutoDetect`]: scanner_core::demod::AutoDetect

use anyhow::{Context, Result};
use scanner_core::afsk::PreambleDetector;
use scanner_core::config::{Mode, Slot, SlotOrigin, same_freq};
use scanner_core::demod::KEEP_FM_SECS;
use scanner_core::scanner::packets::{Heard, PacketWorker};
use scanner_core::scanner::{LiveAudio, Output, Packet, Scanner, TxEnd, TxStart};
use scanner_core::units::Hz;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, SystemTime};

const MAGIC: &str = "SCANFEED1";
const RATE: u32 = 8000;
/// Most samples in one frame (1 s).
const MAX_SAMPLES: usize = RATE as usize;
/// A connection that sends nothing for this long is closed.
const SILENCE: Duration = Duration::from_secs(3);
/// Stay paused this long after the node unkeys, while the receiver and the
/// samples already buffered recover.
const TX_HOLD: Duration = Duration::from_millis(300);
const RECEIVING: u8 = 1;
const TRANSMITTING: u8 = 2;
/// Half-width of the range not recorded off the air while a node sends it.
const OWN_HALF_HZ: f64 = 7.5e3;
/// Audio muted back from a packet preamble: the flags heard before it was
/// recognized.
const PREAMBLE_LEAD_IN_SECS: f64 = 0.1;
/// A packet burst stays muted this long after its last preamble,
/// unless the over ends first. A full-length AX.25 frame at 1200 baud is
/// about 2.5 s; should voice ever pass for a preamble, this is all of it
/// that is lost.
const BURST_MAX_SECS: f64 = 3.0;

/// Frames of node audio remembered for the times of packets in them: far
/// more than are ever waiting to be read.
const MAX_FRAMES: usize = 1000;

#[derive(Debug)]
enum Msg {
    Connected {
        freq: f64,
    },
    Frame {
        at: SystemTime,
        flags: u8,
        samples: Vec<f32>,
    },
    Gone,
}

/// An over being taken from the node.
struct Over {
    id: u64,
    /// `TRANSMITTING` or `RECEIVING`.
    kind: u8,
    start: SystemTime,
    start_sample: u64,
    /// Audio held until the over reaches the minimum length.
    pending: Vec<f32>,
    samples: u64,
    /// Samples not muted as packet.
    heard: u64,
    /// Packet with too little else to keep as audio: no longer recorded or
    /// played.
    packet: bool,
    /// In a packet burst.
    muting: bool,
    open: bool,
    /// Announced to live listeners.
    live: bool,
    record: bool,
}

pub struct Feed {
    rx: Receiver<Msg>,
    freq: Option<f64>,
    transmitting: bool,
    /// Paused until then after an unkey.
    hold_until: Option<SystemTime>,
    over: Option<Over>,
    live: Vec<LiveAudio>,
    packets: Packets,
    /// The listed channels, for the node's channel where the scanner's
    /// radio doesn't reach it (or there is none).
    plan: Vec<Slot>,
    /// Overs recorded.
    pub recorded: u64,
}

/// Packet decoding of the node's audio.
struct Packets {
    /// Hears where bursts start; `worker` reads them.
    preamble: PreambleDetector,
    worker: PacketWorker,
    /// Samples given to both, and the preambles heard so far.
    n: u64,
    preambles: u64,
    /// The node's frames `worker` may still find packets in: `n` at the end
    /// of each, when that was, and the slot.
    frames: VecDeque<(u64, SystemTime, Slot)>,
    /// While a packet burst is muted: `n` at its last preamble.
    burst: Option<u64>,
}

impl Feed {
    /// Listen on `addr`, or give a feed that never has anything.
    pub fn start(addr: Option<SocketAddr>, plan: &[Slot]) -> Result<Feed> {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(addr) = addr {
            let listener =
                TcpListener::bind(addr).with_context(|| format!("feed: listening on {addr}"))?;
            std::thread::Builder::new()
                .name("feed".into())
                .spawn(move || accept(listener, tx))?;
            eprintln!("node feed on {addr}");
        }
        Ok(Feed::new(rx, plan.to_vec()))
    }

    fn new(rx: Receiver<Msg>, plan: Vec<Slot>) -> Feed {
        Feed {
            rx,
            freq: None,
            transmitting: false,
            hold_until: None,
            over: None,
            live: Vec::new(),
            packets: Packets {
                preamble: PreambleDetector::new(RATE as f64),
                worker: PacketWorker::new(),
                n: 0,
                preambles: 0,
                frames: VecDeque::new(),
                burst: None,
            },
            plan,
            recorded: 0,
        }
    }

    /// The channel list was edited.
    pub fn set_plan(&mut self, plan: &[Slot]) {
        self.plan = plan.to_vec();
    }

    /// Handle what the node sent since the last call: pause or resume
    /// `scanner`, and put the node's overs into `out`.
    pub fn run(&mut self, scanner: &mut Scanner, min_len: f64, live: bool, out: &mut Vec<Output>) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Connected { freq } => {
                    eprintln!("node feed connected: {}", Hz(freq));
                    self.freq = Some(freq);
                }
                Msg::Frame { at, flags, samples } => {
                    self.frame(scanner, at, flags, samples, min_len, live, out)
                }
                Msg::Gone => {
                    eprintln!("node feed disconnected");
                    self.unkey(SystemTime::now());
                    self.end_over(out);
                    self.freq = None;
                }
            }
        }
        let heard = self.packets.worker.take();
        self.packets.put(heard, out);
        // Every time, as the scanner is a new one after the radio reopens.
        let own = self.freq.map(|f| (f - OWN_HALF_HZ, f + OWN_HALF_HZ));
        scanner.set_elsewhere(own, out);
        scanner.set_paused(self.paused(SystemTime::now()), out);
    }

    fn paused(&self, now: SystemTime) -> bool {
        self.transmitting || self.hold_until.is_some_and(|t| now < t)
    }

    fn unkey(&mut self, at: SystemTime) {
        if std::mem::take(&mut self.transmitting) {
            self.hold_until = Some(at + TX_HOLD);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &mut self,
        scanner: &mut Scanner,
        at: SystemTime,
        flags: u8,
        samples: Vec<f32>,
        min_len: f64,
        live: bool,
        out: &mut Vec<Output>,
    ) {
        let Some(freq) = self.freq else { return };
        // Simplex: while it transmits, what it sends is what is on the air.
        let kind = if flags & TRANSMITTING != 0 {
            TRANSMITTING
        } else {
            flags & RECEIVING
        };
        if kind == TRANSMITTING {
            self.transmitting = true;
        } else {
            self.unkey(at);
        }
        if self.over.as_ref().is_some_and(|o| o.kind != kind) {
            self.end_over(out);
        }
        if kind == 0 {
            return;
        }
        let slot = slot(scanner, &self.plan, freq);
        let over = self.over.get_or_insert_with(|| {
            let id = scanner.next_id();
            scanner.set_next_id(id + 1);
            let lead = Duration::from_secs_f64(samples.len() as f64 / RATE as f64);
            Over {
                id,
                kind,
                start: at.checked_sub(lead).unwrap_or(at),
                start_sample: scanner.stats().samples,
                pending: Vec::new(),
                samples: 0,
                heard: 0,
                packet: false,
                muting: false,
                open: false,
                live: false,
                record: !slot.locked_out && !scanner.is_locked_out(freq),
            }
        });
        // Packets come out whether or not the channel is recorded, as on an
        // afsk1200 slot (which never records audio).
        let burst = self.packets.push(&slot, at, &samples);
        if !over.record || samples.is_empty() {
            return;
        }
        over.samples += samples.len() as u64;
        let mut samples = samples;
        if burst {
            over.mute(&mut samples, &mut self.live, out);
        } else {
            over.muting = false;
            over.heard += samples.len() as u64;
        }
        if over.packet {
            return;
        }
        if live {
            if !over.live {
                over.live = true;
                self.live.push(LiveAudio::Start {
                    id: over.id,
                    freq,
                    priority: slot.priority,
                    audio_rate: RATE,
                });
            }
            self.live.push(LiveAudio::Audio {
                id: over.id,
                samples: samples.clone(),
            });
        } else if std::mem::take(&mut over.live) {
            // Nobody listens any more.
            self.live.push(LiveAudio::End { id: over.id });
        }
        over.pending.extend(samples);
        if !over.open && over.heard as f64 >= min_len * RATE as f64 {
            over.open = true;
            out.push(Output::Open(TxStart {
                id: over.id,
                slot,
                start_sample: over.start_sample,
                start_time: over.start,
                audio_rate: RATE,
            }));
        }
        if over.open {
            out.push(Output::Audio {
                id: over.id,
                samples: std::mem::take(&mut over.pending),
            });
        }
    }

    /// End the over in progress, if there is one.
    pub fn end_over(&mut self, out: &mut Vec<Output>) {
        self.packets.burst = None;
        let Some(o) = self.over.take() else { return };
        if o.live {
            self.live.push(LiveAudio::End { id: o.id });
        }
        if o.open {
            self.recorded += 1;
            let secs = o.samples as f64 / RATE as f64;
            out.push(Output::Close(TxEnd {
                id: o.id,
                end_sample: o.start_sample,
                signal_secs: secs,
                // Not measured: stored as NULL and shown as a dash.
                peak_snr_db: f32::NAN,
                mean_snr_db: f32::NAN,
                tone: None,
                digital: None,
            }));
        }
    }

    /// The scanner is stopping: end the over, and wait for its packets.
    pub fn finish(&mut self, out: &mut Vec<Output>) {
        self.end_over(out);
        let heard = self.packets.worker.finish();
        self.packets.put(heard, out);
    }

    /// Live audio since the last call.
    pub fn take_live(&mut self) -> Vec<LiveAudio> {
        std::mem::take(&mut self.live)
    }

    /// The over on the air now: frequency and seconds so far.
    pub fn active(&self) -> Option<(f64, f64)> {
        let o = self.over.as_ref().filter(|o| o.record)?;
        Some((self.freq?, o.samples as f64 / RATE as f64))
    }
}

impl Packets {
    /// Have `samples` (received at `at`) read for packets, and say whether
    /// they are part of a packet burst.
    fn push(&mut self, slot: &Slot, at: SystemTime, samples: &[f32]) -> bool {
        self.preamble.push(samples);
        self.worker.push(0, RATE as f64, samples.to_vec());
        self.n += samples.len() as u64;
        self.frames.push_back((self.n, at, slot.clone()));
        if self.frames.len() > MAX_FRAMES {
            self.frames.pop_front();
        }
        if self.preamble.preambles > self.preambles {
            self.preambles = self.preamble.preambles;
            self.burst = Some(self.n);
        }
        if self
            .burst
            .is_some_and(|b| self.n - b >= (BURST_MAX_SECS * RATE as f64) as u64)
        {
            self.burst = None;
        }
        self.burst.is_some()
    }

    /// Put the packets the worker read into `out`.
    fn put(&mut self, heard: Vec<(u64, Heard)>, out: &mut Vec<Output>) {
        for (_, h) in heard {
            let Heard::Frame { frame, at_sample } = h else {
                continue;
            };
            let Some((n, at, slot)) = self
                .frames
                .iter()
                .find(|f| f.0 >= at_sample)
                .or(self.frames.back())
            else {
                continue;
            };
            let ago = Duration::from_secs_f64(n.saturating_sub(at_sample) as f64 / RATE as f64);
            out.push(Output::Packet(Packet {
                slot: Slot {
                    mode: Mode::Afsk1200,
                    ..slot.clone()
                },
                time: at.checked_sub(ago).unwrap_or(*at),
                frame,
            }));
        }
    }
}

impl Over {
    /// Mute `samples`, part of a packet burst. On the burst's first block,
    /// also mute the lead-in still held back; if there is too little else
    /// in the over to keep, stop recording and playing it.
    fn mute(&mut self, samples: &mut [f32], live: &mut Vec<LiveAudio>, out: &mut Vec<Output>) {
        samples.fill(0.0);
        if self.packet || std::mem::replace(&mut self.muting, true) {
            return;
        }
        let lead = (PREAMBLE_LEAD_IN_SECS * RATE as f64) as usize;
        let from = self.pending.len().saturating_sub(lead);
        self.heard = self
            .heard
            .saturating_sub((self.pending.len() - from) as u64);
        self.pending[from..].fill(0.0);
        if (self.heard as f64) < KEEP_FM_SECS * RATE as f64 {
            self.packet = true;
            self.pending.clear();
            if std::mem::take(&mut self.live) {
                live.push(LiveAudio::End { id: self.id });
            }
            if std::mem::take(&mut self.open) {
                out.push(Output::Discard { id: self.id });
            }
        }
    }
}

/// The watched slot at `freq`, or the one in `plan`, or a plain FM one if
/// there is none.
fn slot(scanner: &Scanner, plan: &[Slot], freq: f64) -> Slot {
    let d = scanner.detector();
    let watched = d.slot_at(freq).map(|i| &d.slots()[i].slot);
    let mut s = match watched.or_else(|| plan.iter().find(|s| same_freq(s.freq, freq))) {
        Some(s) => s.clone(),
        None => Slot {
            freq,
            bandwidth: 16e3,
            deviation: 5e3,
            mode: Mode::Nbfm,
            priority: false,
            locked_out: false,
            record: true,
            transcribe: false,
            wide_audio: false,
            decode: true,
            name: None,
            origin: SlotOrigin::Listed,
            pair: None,
            sites: Vec::new(),
        },
    };
    s.mode = Mode::Nbfm;
    s
}

/// Serve one node at a time; another waits until the first is gone.
fn accept(listener: TcpListener, tx: Sender<Msg>) {
    for s in listener.incoming().flatten() {
        let mut connected = false;
        if let Err(e) = read_node(s, &tx, &mut connected) {
            eprintln!("node feed: {e}");
        }
        if connected && tx.send(Msg::Gone).is_err() {
            return;
        }
    }
}

fn read_node(s: TcpStream, tx: &Sender<Msg>, connected: &mut bool) -> std::io::Result<()> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_owned());
    s.set_read_timeout(Some(SILENCE))?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.by_ref().take(64).read_line(&mut line)?;
    let freq = line
        .trim_end()
        .strip_prefix(MAGIC)
        .and_then(|f| f.trim().parse::<f64>().ok())
        .filter(|f| f.is_finite() && *f > 0.0)
        .ok_or_else(|| bad("expected \"SCANFEED1 <frequency in Hz>\""))?;
    *connected = true;
    let _ = tx.send(Msg::Connected { freq });
    loop {
        let mut head = [0u8; 4];
        match r.read_exact(&mut head) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            other => other?,
        }
        let n = u16::from_le_bytes([head[2], head[3]]) as usize;
        if n > MAX_SAMPLES {
            return Err(bad("frame too long"));
        }
        let mut raw = vec![0u8; n * 2];
        r.read_exact(&mut raw)?;
        let samples = raw
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        let _ = tx.send(Msg::Frame {
            at: SystemTime::now(),
            flags: head[0],
            samples,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scanner_core::scanner::ScannerConfig;
    use std::io::Write;

    const FREQ: f64 = 144.96e6;

    fn scanner() -> Scanner {
        Scanner::new(
            ScannerConfig::default(),
            2e6,
            FREQ,
            SystemTime::UNIX_EPOCH,
            &[slot_at(FREQ)],
        )
    }

    fn slot_at(freq: f64) -> Slot {
        Slot {
            freq,
            bandwidth: 16e3,
            deviation: 5e3,
            mode: Mode::Nbfm,
            priority: false,
            locked_out: false,
            record: true,
            transcribe: false,
            wide_audio: false,
            decode: true,
            name: Some("Node".into()),
            origin: SlotOrigin::Listed,
            pair: None,
            sites: Vec::new(),
        }
    }

    fn feed() -> (Sender<Msg>, Feed) {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Msg::Connected { freq: FREQ }).unwrap();
        (tx, Feed::new(rx, Vec::new()))
    }

    fn send(tx: &Sender<Msg>, flags: u8, n: usize) {
        tx.send(Msg::Frame {
            at: SystemTime::now(),
            flags,
            samples: vec![0.1; n],
        })
        .unwrap();
    }

    fn secs_of(out: &[Output]) -> Vec<f64> {
        out.iter()
            .filter_map(|o| match o {
                Output::Close(e) => Some(e.signal_secs),
                _ => None,
            })
            .collect()
    }

    /// A site with only a node: nothing is scanned, and the node's channel
    /// has the name the profile gives it.
    #[test]
    fn without_a_radio() {
        let start = SystemTime::now();
        let mut s = Scanner::new(ScannerConfig::default(), 48e3, 146e6, start, &[]);
        let (tx, mut f) = feed();
        f.plan = vec![slot_at(FREQ)];
        let mut out = Vec::new();
        send(&tx, RECEIVING, 8000);
        send(&tx, 0, 0);
        f.run(&mut s, 0.5, false, &mut out);
        s.push(&[Default::default(); 1024], &mut out);
        assert_eq!(secs_of(&out), [1.0]);
        assert_eq!(f.recorded, 1);
        assert!(
            out.iter()
                .any(|o| matches!(o, Output::Open(t) if t.slot.name.as_deref() == Some("Node")))
        );
    }

    #[test]
    fn records_each_over_and_pauses_only_while_the_node_transmits() {
        let (tx, mut f) = feed();
        let (mut s, mut out) = (scanner(), Vec::new());
        send(&tx, RECEIVING, 8000);
        f.run(&mut s, 0.3, false, &mut out);
        assert!(!s.paused());
        assert!(s.is_elsewhere(FREQ), "not also recorded off the air");
        assert_eq!(f.active(), Some((FREQ, 1.0)));
        // Straight from receiving to transmitting: two overs.
        send(&tx, TRANSMITTING, 4000);
        f.run(&mut s, 0.3, false, &mut out);
        assert!(s.paused());
        send(&tx, 0, 0);
        f.run(&mut s, 0.3, false, &mut out);
        assert!(s.paused(), "holds while the receiver recovers");
        std::thread::sleep(TX_HOLD);
        f.run(&mut s, 0.3, false, &mut out);
        assert!(!s.paused());
        assert_eq!(secs_of(&out), [1.0, 0.5]);
        assert!(f.take_live().is_empty(), "nobody listening");
    }

    #[test]
    fn a_node_that_goes_away_ends_its_over_and_the_pause() {
        let (tx, mut f) = feed();
        let (mut s, mut out) = (scanner(), Vec::new());
        send(&tx, TRANSMITTING, 8000);
        f.run(&mut s, 0.3, true, &mut out);
        assert!(s.paused());
        tx.send(Msg::Gone).unwrap();
        f.run(&mut s, 0.3, true, &mut out);
        std::thread::sleep(TX_HOLD);
        f.run(&mut s, 0.3, true, &mut out);
        assert!(!s.paused() && !s.is_elsewhere(FREQ));
        assert_eq!(secs_of(&out), [1.0]);
        let live = f.take_live();
        assert!(matches!(live[0], LiveAudio::Start { .. }));
        assert!(matches!(live.last(), Some(LiveAudio::End { .. })));
    }

    #[test]
    fn short_overs_and_locked_out_channels_are_not_recorded() {
        let (tx, mut f) = feed();
        let (mut s, mut out) = (scanner(), Vec::new());
        send(&tx, RECEIVING, 800);
        send(&tx, 0, 0);
        f.run(&mut s, 0.3, false, &mut out);
        assert!(out.is_empty());
        s.set_slot_flags(FREQ, true, false, &mut out);
        send(&tx, TRANSMITTING, 8000);
        f.run(&mut s, 0.3, false, &mut out);
        assert!(out.is_empty() && f.active().is_none());
        assert!(s.paused(), "still pauses for the transmitter");
    }

    fn addr(call: &str, ssid: u8, last: bool) -> Vec<u8> {
        let mut v: Vec<u8> = format!("{call:<6}").bytes().map(|c| c << 1).collect();
        v.push(0x60 | (ssid << 1) | last as u8);
        v
    }

    /// A UI frame as 8 kHz AFSK1200 audio: 30 flags of preamble, then the
    /// frame, stuffed, with its FCS, NRZI coded.
    fn afsk(info: &str) -> Vec<f32> {
        let mut frame = addr("WLNK", 0, false);
        frame.extend(addr("KF7HVM", 9, true));
        frame.extend([0x03, 0xf0]);
        frame.extend(info.bytes());
        frame.extend(scanner_core::afsk::fcs(&frame).to_le_bytes());
        let flag = |bits: &mut Vec<bool>| (0..8).for_each(|i| bits.push((0x7e >> i) & 1 == 1));
        let mut bits = Vec::new();
        (0..30).for_each(|_| flag(&mut bits));
        let mut ones = 0;
        for b in frame {
            for i in 0..8 {
                let bit = (b >> i) & 1 == 1;
                bits.push(bit);
                ones = if bit { ones + 1 } else { 0 };
                if ones == 5 {
                    bits.push(false);
                    ones = 0;
                }
            }
        }
        (0..3).for_each(|_| flag(&mut bits));
        let (mut mark, mut ph, mut out) = (true, 0.0f64, Vec::new());
        let spb = RATE as f64 / 1200.0;
        for (k, b) in bits.into_iter().enumerate() {
            mark ^= !b;
            let f = if mark { 1200.0 } else { 2200.0 };
            while (out.len() as f64) < (k + 1) as f64 * spb {
                ph += std::f64::consts::TAU * f / RATE as f64;
                out.push(0.5 * ph.sin() as f32);
            }
        }
        out
    }

    /// Send `audio` in 100 ms frames, as scanner-feed.py does.
    fn send_audio(tx: &Sender<Msg>, flags: u8, audio: &[f32]) {
        for c in audio.chunks(800) {
            tx.send(Msg::Frame {
                at: SystemTime::now(),
                flags,
                samples: c.to_vec(),
            })
            .unwrap();
        }
    }

    fn packets(out: &[Output]) -> Vec<String> {
        out.iter()
            .filter_map(|o| match o {
                Output::Packet(p) => {
                    assert_eq!((p.slot.freq, p.slot.mode), (FREQ, Mode::Afsk1200));
                    Some(p.frame.tnc2())
                }
                _ => None,
            })
            .collect()
    }

    fn live_audio(live: &[LiveAudio]) -> Vec<f32> {
        live.iter()
            .flat_map(|l| match l {
                LiveAudio::Audio { samples, .. } => samples.clone(),
                _ => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn decodes_packets_and_does_not_record_or_play_them() {
        let (tx, mut f) = feed();
        let (mut s, mut out) = (scanner(), Vec::new());
        let mut audio = vec![0.0; 1600];
        audio.extend(afsk("hello"));
        audio.extend(vec![0.0; 800]);
        send_audio(&tx, RECEIVING, &audio);
        send(&tx, 0, 0);
        // And what the node sends.
        send_audio(&tx, TRANSMITTING, &afsk("there"));
        send(&tx, 0, 0);
        f.run(&mut s, 0.3, true, &mut out);
        f.finish(&mut out);
        assert_eq!(
            packets(&out),
            ["KF7HVM-9>WLNK:hello", "KF7HVM-9>WLNK:there"]
        );
        assert!(
            !out.iter()
                .any(|o| matches!(o, Output::Open(_) | Output::Close(_))),
            "not recorded as audio"
        );
        let live = f.take_live();
        let tones = live_audio(&live).iter().filter(|x| **x != 0.0).count();
        assert!(tones <= 800, "{tones} samples of packet played");
        assert!(matches!(live.last(), Some(LiveAudio::End { .. })));
    }

    #[test]
    fn listeners_can_join_and_leave_an_over() {
        let (tx, mut f) = feed();
        let (mut s, mut out) = (scanner(), Vec::new());
        let voice: Vec<f32> = (0..4000).map(|i| 0.3 * (i as f32 * 0.3).sin()).collect();
        let mut turn = |live| {
            send_audio(&tx, RECEIVING, &voice);
            f.run(&mut s, 0.3, live, &mut out);
            f.take_live()
        };
        assert!(turn(false).is_empty());
        for _ in 0..2 {
            let joined = turn(true);
            assert!(matches!(joined[0], LiveAudio::Start { .. }));
            assert_eq!(live_audio(&joined).len(), voice.len());
            let left = turn(false);
            assert!(matches!(left[..], [LiveAudio::End { .. }]));
        }
    }

    #[test]
    fn mutes_a_packet_after_voice_and_keeps_the_voice() {
        let (tx, mut f) = feed();
        let (mut s, mut out) = (scanner(), Vec::new());
        let voice: Vec<f32> = (0..16000).map(|i| 0.3 * (i as f32 * 0.3).sin()).collect();
        let mut audio = voice.clone();
        let packet_at = audio.len();
        audio.extend(afsk("after voice"));
        send_audio(&tx, RECEIVING, &audio);
        send(&tx, 0, 0);
        f.run(&mut s, 0.3, true, &mut out);
        f.finish(&mut out);
        assert_eq!(packets(&out), ["KF7HVM-9>WLNK:after voice"]);
        assert_eq!(secs_of(&out), [audio.len() as f64 / RATE as f64]);
        let recorded: Vec<f32> = out
            .iter()
            .flat_map(|o| match o {
                Output::Audio { samples, .. } => samples.clone(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(recorded.len(), audio.len());
        assert_eq!(recorded[..1000], voice[..1000]);
        // The preamble is recognized within a frame or two of audio.
        let tail = &recorded[packet_at + 1600..];
        assert!(tail.iter().all(|x| *x == 0.0), "packet muted");
        assert_eq!(live_audio(&f.take_live()), recorded);
    }

    #[test]
    fn reads_the_wire_format() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || accept(l, tx));
        TcpStream::connect(addr)
            .unwrap()
            .write_all(b"GET / HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut c = TcpStream::connect(addr).unwrap();
        c.write_all(b"SCANFEED1 144960000\n\x02\x00\x02\x00\x00\x40\x00\xc0")
            .unwrap();
        drop(c);
        assert!(matches!(rx.recv().unwrap(), Msg::Connected { freq } if freq == FREQ));
        let Msg::Frame { flags, samples, .. } = rx.recv().unwrap() else {
            panic!("expected a frame");
        };
        assert_eq!((flags, samples), (TRANSMITTING, vec![0.5, -0.5]));
        assert!(matches!(rx.recv().unwrap(), Msg::Gone));
    }
}
