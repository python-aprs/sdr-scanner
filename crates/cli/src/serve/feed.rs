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
//! The node's audio also goes through an AFSK1200 decoder, as a packet
//! slot's would: AX.25 frames heard or sent on the node's channel (a
//! Winlink gateway on the node, say) come out as packets. An over in which
//! a frame decoded is packet traffic, so its audio recording is thrown away
//! rather than kept as FM, as on an `auto` slot.

use anyhow::{Context, Result};
use scanner_core::afsk::AfskDecoder;
use scanner_core::config::{Mode, Slot, SlotOrigin};
use scanner_core::scanner::{LiveAudio, Output, Packet, Scanner, TxEnd, TxStart};
use scanner_core::units::Hz;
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
    open: bool,
    /// Announced to live listeners.
    live: bool,
    record: bool,
    /// AX.25 frames decoded in it: packet traffic, not kept as audio.
    packets: u32,
}

pub struct Feed {
    rx: Receiver<Msg>,
    freq: Option<f64>,
    transmitting: bool,
    /// Paused until then after an unkey.
    hold_until: Option<SystemTime>,
    over: Option<Over>,
    live: Vec<LiveAudio>,
    /// Packets in the node's audio, received and sent.
    afsk: AfskDecoder,
}

impl Feed {
    /// Listen on `addr`, or give a feed that never has anything.
    pub fn start(addr: Option<SocketAddr>) -> Result<Feed> {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(addr) = addr {
            let listener =
                TcpListener::bind(addr).with_context(|| format!("feed: listening on {addr}"))?;
            std::thread::Builder::new()
                .name("feed".into())
                .spawn(move || accept(listener, tx))?;
            eprintln!("node feed on {addr}");
        }
        Ok(Feed::new(rx))
    }

    fn new(rx: Receiver<Msg>) -> Feed {
        Feed {
            rx,
            freq: None,
            transmitting: false,
            hold_until: None,
            over: None,
            live: Vec::new(),
            afsk: AfskDecoder::new(RATE as f64),
        }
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
        let slot = slot(scanner, freq);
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
                open: false,
                live: false,
                record: slot.record && !scanner.is_locked_out(freq),
                packets: 0,
            }
        });
        // Packets come out whether or not the channel is recorded, as on an
        // afsk1200 slot (which never records audio).
        self.afsk.push(&samples);
        for d in self.afsk.take() {
            over.packets += 1;
            out.push(Output::Packet(Packet {
                slot: Slot {
                    mode: Mode::Afsk1200,
                    ..slot.clone()
                },
                time: at,
                frame: d.frame,
            }));
        }
        if !over.record || samples.is_empty() {
            return;
        }
        over.samples += samples.len() as u64;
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
        }
        over.pending.extend(samples);
        if !over.open && over.samples as f64 >= min_len * RATE as f64 {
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
        let Some(o) = self.over.take() else { return };
        if o.live {
            self.live.push(LiveAudio::End { id: o.id });
        }
        if o.open && o.packets > 0 {
            out.push(Output::Discard { id: o.id });
        } else if o.open {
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

/// The watched slot at `freq`, or a plain FM one if there is none.
fn slot(scanner: &Scanner, freq: f64) -> Slot {
    let d = scanner.detector();
    let mut s = match d.slot_at(freq) {
        Some(i) => d.slots()[i].slot.clone(),
        None => Slot {
            freq,
            bandwidth: 16e3,
            deviation: 5e3,
            mode: Mode::Nbfm,
            priority: false,
            record: true,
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
            record: true,
            name: Some("Node".into()),
            origin: SlotOrigin::Listed,
            pair: None,
            sites: Vec::new(),
        }
    }

    fn feed() -> (Sender<Msg>, Feed) {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Msg::Connected { freq: FREQ }).unwrap();
        (tx, Feed::new(rx))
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
        s.set_slot_flags(FREQ, false, false, &mut out);
        send(&tx, TRANSMITTING, 8000);
        f.run(&mut s, 0.3, false, &mut out);
        assert!(out.is_empty() && f.active().is_none());
        assert!(s.paused(), "still pauses for the transmitter");
    }

    /// An AX.25 UI frame from N0CALL to APRS as 8 kHz AFSK1200 audio,
    /// with a flag preamble and tail.
    fn packet_audio(info: &[u8]) -> Vec<f32> {
        let mut frame: Vec<u8> = Vec::new();
        for (call, last) in [("APRS", false), ("N0CALL", true)] {
            frame.extend(format!("{call:<6}").bytes().map(|c| c << 1));
            frame.push(0x60 | last as u8);
        }
        frame.extend([0x03, 0xf0]);
        frame.extend_from_slice(info);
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
        (0..10).for_each(|_| flag(&mut bits));
        // NRZI: a 0 changes tone. Phase-continuous 1200 / 2200 Hz.
        let (mut mark, mut ph, mut out) = (true, 0.0f64, Vec::new());
        let spb = RATE as f64 / 1200.0;
        for (k, b) in bits.into_iter().enumerate() {
            mark ^= !b;
            let f = if mark { 1200.0 } else { 2200.0 };
            let end = ((k + 1) as f64 * spb).round() as usize;
            while out.len() < end {
                ph += std::f64::consts::TAU * f / RATE as f64;
                out.push(0.3 * ph.sin() as f32);
            }
        }
        out
    }

    fn send_audio(tx: &Sender<Msg>, flags: u8, audio: &[f32]) {
        for chunk in audio.chunks(800) {
            tx.send(Msg::Frame {
                at: SystemTime::now(),
                flags,
                samples: chunk.to_vec(),
            })
            .unwrap();
        }
    }

    #[test]
    fn decodes_packets_and_drops_their_audio() {
        let (tx, mut f) = feed();
        let (mut s, mut out) = (scanner(), Vec::new());
        // A packet heard, then one sent: each is its own over.
        for (flags, info) in [(RECEIVING, b">heard"), (TRANSMITTING, b">sent!")] {
            send_audio(&tx, flags, &packet_audio(info));
            send(&tx, 0, 0);
            f.run(&mut s, 0.3, false, &mut out);
        }
        let packets: Vec<_> = out
            .iter()
            .filter_map(|o| match o {
                Output::Packet(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(packets.len(), 2, "{packets:?}");
        assert_eq!(packets[0].frame.tnc2(), "N0CALL>APRS:>heard");
        assert_eq!(packets[1].frame.tnc2(), "N0CALL>APRS:>sent!");
        assert_eq!(packets[0].slot.mode, Mode::Afsk1200);
        assert_eq!(packets[0].slot.freq, FREQ);
        let opened = out.iter().filter(|o| matches!(o, Output::Open(_))).count();
        let discarded = out
            .iter()
            .filter(|o| matches!(o, Output::Discard { .. }))
            .count();
        assert_eq!(
            (opened, discarded),
            (2, 2),
            "packet overs are not kept as audio"
        );
        assert!(secs_of(&out).is_empty());
        // Voice after them is still recorded.
        send(&tx, RECEIVING, 8000);
        send(&tx, 0, 0);
        f.run(&mut s, 0.3, false, &mut out);
        assert_eq!(secs_of(&out), [1.0]);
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
