//! The assistant's end of a USRP channel (Asterisk's chan_usrp): UDP packets
//! of 20 ms of 8 kHz audio, with the key state. Radio is half duplex and
//! says when someone unkeys, so what is heard comes as whole overs.

use std::collections::VecDeque;
use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const RATE: usize = 8000;
/// Samples in a packet.
const FRAME: usize = 160;
const TICK: Duration = Duration::from_millis(20);
const HEADER: usize = 32;

/// Unkeyed this long, an over has ended (fades drop the key).
const OVER_GAP: Duration = Duration::from_millis(700);
/// Seconds of one over kept.
const MAX_OVER: usize = 180;
/// The channel is quiet this long before we transmit.
const CLEAR: Duration = Duration::from_millis(500);
/// Someone else is keyed this long before we stop talking.
const BARGE: Duration = Duration::from_millis(600);
/// Packets of silence first, while the transmitter and links key up.
const LEAD: usize = 20;
/// Seconds in one transmission.
pub const MAX_TX: f64 = 25.0;
/// The node's transmit watchdog stops Asterisk over 50 s or 8 keyups between
/// looks, a minute apart. Leave room for IDs and other people: seconds we
/// transmit in any minute, and times we start to.
const AIRTIME: f64 = 38.0;
const KEYUPS: usize = 5;

type Frame = [i16; FRAME];

#[derive(Default)]
struct State {
    tx: VecDeque<Frame>,
    /// More audio is coming for this transmission.
    more: bool,
    sending: bool,
    /// Packets of it sent.
    sent: usize,
    /// Someone talked over us.
    cut: bool,
    /// Nothing more is to be said.
    off: bool,
    /// Something is left to transmit.
    busy: bool,
    rx: Vec<i16>,
    /// When the over being heard began, and when it was last keyed.
    rx_start: Option<Instant>,
    heard: Option<Instant>,
    seq: u32,
    /// Our transmissions: start and seconds.
    log: VecDeque<(Instant, f64)>,
}

/// The channel: [`Link::say`] transmits; overs heard come from the receiver
/// [`Link::open`] gives.
pub struct Link {
    sock: UdpSocket,
    node: String,
    state: Mutex<State>,
    /// Nothing left to transmit.
    idle: Condvar,
    stop: AtomicBool,
    /// Overs heard that nobody has taken yet.
    pending: AtomicUsize,
}

impl Link {
    pub fn open(listen: &str, node: &str) -> io::Result<(Arc<Link>, Receiver<Vec<i16>>)> {
        let link = Arc::new(Link {
            sock: UdpSocket::bind(listen)?,
            node: node.into(),
            state: Default::default(),
            idle: Condvar::new(),
            stop: AtomicBool::new(false),
            pending: AtomicUsize::new(0),
        });
        let (overs, heard) = channel();
        let me = link.clone();
        std::thread::Builder::new()
            .name("assistant-air".into())
            .spawn(move || me.run(overs))?;
        Ok((link, heard))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Someone is talking (or has been cut off by a fade).
    pub fn busy(&self) -> bool {
        let start = self.state().rx_start;
        start.is_some_and(|t| t.elapsed() > BARGE)
    }

    /// Someone is talking, or an over is waiting to be dealt with.
    pub fn waiting(&self) -> bool {
        self.busy() || self.pending.load(Ordering::Relaxed) > 0
    }

    /// The over that came from the receiver is being dealt with.
    pub fn taken(&self) {
        self.pending.fetch_sub(1, Ordering::Relaxed);
    }

    /// Queue audio; `more` keeps the transmitter keyed until the next call.
    /// False if someone talked over this transmission.
    pub fn say(&self, pcm: &[i16], more: bool) -> bool {
        self.state().say(pcm, more)
    }

    /// Wait until everything queued has gone out. False if it was cut off.
    pub fn played(&self) -> bool {
        self.played_within(Duration::from_secs_f64(MAX_TX + 120.0))
    }

    /// The same, but give up after `limit`: the watchdog's room can take a
    /// minute to come.
    pub fn played_within(&self, limit: Duration) -> bool {
        let s = self.state();
        let (mut s, late) = self
            .idle
            .wait_timeout_while(s, limit, |s| s.busy)
            .unwrap_or_else(|e| e.into_inner());
        if late.timed_out() {
            s.hush();
        }
        !s.cut
    }

    /// Stop talking.
    pub fn hush(&self) {
        self.state().hush();
    }

    /// Stop talking, and say nothing more until [`Link::allow`].
    pub fn silence(&self) {
        let mut s = self.state();
        s.off = true;
        s.hush();
    }

    pub fn allow(&self) {
        self.state().off = false;
    }

    /// Told to be silent.
    pub fn silenced(&self) -> bool {
        self.state().off
    }

    pub fn close(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn run(&self, overs: Sender<Vec<i16>>) {
        let mut tick = Instant::now();
        let mut buf = [0u8; 2048];
        while !self.stop.load(Ordering::Relaxed) {
            // Hear what comes until the next tick.
            let left = tick.saturating_duration_since(Instant::now());
            let _ = self
                .sock
                .set_read_timeout(Some(left.max(Duration::from_millis(1))));
            if let Ok(n) = self.sock.recv(&mut buf) {
                self.state().receive(&buf[..n], Instant::now());
            }
            let now = Instant::now();
            if now < tick {
                continue;
            }
            // Far behind (the machine was busy): skip ahead rather than burst.
            tick = if now - tick > 5 * TICK { now } else { tick } + TICK;
            let mut s = self.state();
            if let Some(over) = s.end_over(now) {
                self.pending.fetch_add(1, Ordering::Relaxed);
                let _ = overs.send(over);
            }
            let packet = s.transmit(now);
            if !s.busy {
                self.idle.notify_all();
            }
            drop(s);
            if let Some(p) = packet
                && let Err(e) = self.sock.send_to(&p, &self.node)
            {
                eprintln!("assistant: sending to the node: {e}");
            }
        }
    }
}

impl State {
    fn say(&mut self, pcm: &[i16], more: bool) -> bool {
        if self.off {
            return false;
        }
        if !self.busy {
            self.cut = false;
            if !pcm.is_empty() {
                self.tx.extend([[0; FRAME]; LEAD]);
            }
        }
        if !self.cut {
            self.tx.extend(pcm.chunks(FRAME).map(|c| {
                let mut f = [0; FRAME];
                f[..c.len()].copy_from_slice(c);
                f
            }));
        }
        self.more = more && !self.cut;
        self.busy |= !self.tx.is_empty();
        !self.cut
    }

    fn hush(&mut self) {
        self.tx.clear();
        self.more = false;
        self.cut = true;
    }

    fn receive(&mut self, pkt: &[u8], now: Instant) {
        let word = |i: usize| u32::from_be_bytes(pkt[4 * i..4 * i + 4].try_into().unwrap());
        // Voice while keyed; the rest is unkeying, or text.
        if pkt.len() != HEADER + 2 * FRAME || &pkt[..4] != b"USRP" || word(3) == 0 || word(5) != 0 {
            return;
        }
        self.heard = Some(now);
        self.rx_start.get_or_insert(now);
        if self.rx.len() < MAX_OVER * RATE {
            let audio = pkt[HEADER..].chunks_exact(2);
            self.rx
                .extend(audio.map(|b| i16::from_le_bytes([b[0], b[1]])));
        }
    }

    /// The over that has just ended, if one has.
    fn end_over(&mut self, now: Instant) -> Option<Vec<i16>> {
        let start = self.rx_start?;
        if (self.sending || !self.tx.is_empty()) && now - start > BARGE {
            self.hush();
        }
        if now - self.heard? <= OVER_GAP {
            return None;
        }
        self.rx_start = None;
        Some(std::mem::take(&mut self.rx))
    }

    /// Whether the transmit watchdog has room for what is queued.
    fn allowed(&mut self, now: Instant) -> bool {
        let over = |&(start, secs): &(Instant, f64)| (now - start).as_secs_f64() - secs > 60.0;
        while self.log.front().is_some_and(over) {
            self.log.pop_front();
        }
        let used: f64 = self.log.iter().map(|(_, secs)| secs).sum();
        let need = if self.more {
            MAX_TX
        } else {
            (self.tx.len() as f64 * TICK.as_secs_f64()).min(MAX_TX)
        };
        self.log.len() < KEYUPS && used + need <= AIRTIME
    }

    /// The packet to send this tick.
    fn transmit(&mut self, now: Instant) -> Option<Vec<u8>> {
        if !self.sending {
            let quiet = self.rx_start.is_none() && self.heard.is_none_or(|t| now - t > CLEAR);
            if self.tx.is_empty() || !quiet || !self.allowed(now) {
                if self.tx.is_empty() && !self.more {
                    self.busy = false;
                }
                return None;
            }
            self.sending = true;
            self.sent = 0;
            self.log.push_back((now, 0.0));
        }
        if self.sent as f64 * TICK.as_secs_f64() > MAX_TX {
            self.tx.clear();
            self.more = false;
        }
        let keyed = !self.tx.is_empty() || self.more;
        let mut p = Vec::with_capacity(HEADER + 2 * FRAME);
        p.extend(b"USRP");
        for w in [self.seq, 0, keyed.into(), 0, 0, 0, 0] {
            p.extend(w.to_be_bytes());
        }
        self.seq = self.seq.wrapping_add(1);
        if keyed {
            let f = self.tx.pop_front().unwrap_or([0; FRAME]);
            p.extend(f.iter().flat_map(|s| s.to_le_bytes()));
            self.sent += 1;
            if let Some(l) = self.log.back_mut() {
                l.1 = self.sent as f64 * TICK.as_secs_f64();
            }
        } else {
            self.sending = false;
            self.busy = false;
        }
        Some(p)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The node's end of the channel.
    pub struct Radio {
        sock: UdpSocket,
        to: String,
    }

    impl Radio {
        /// And the addresses for [`Link::open`].
        pub fn new() -> (Radio, String, String) {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            let free = UdpSocket::bind("127.0.0.1:0").unwrap();
            let to = free.local_addr().unwrap().to_string();
            let me = sock.local_addr().unwrap().to_string();
            (
                Radio {
                    sock,
                    to: to.clone(),
                },
                to,
                me,
            )
        }

        pub fn key(&self, secs: f64) {
            let mut p = vec![0u8; HEADER + 2 * FRAME];
            p[..4].copy_from_slice(b"USRP");
            p[15] = 1;
            for i in 0..FRAME {
                let s = ((i as f64 * 0.3).sin() * 8000.0) as i16;
                p[HEADER + 2 * i..][..2].copy_from_slice(&s.to_le_bytes());
            }
            for _ in 0..(secs / 0.02) as usize {
                self.sock.send_to(&p, &self.to).unwrap();
                std::thread::sleep(TICK);
            }
            p.truncate(HEADER);
            p[15] = 0;
            self.sock.send_to(&p, &self.to).unwrap();
        }

        /// Seconds of the next transmission, 0 if there is none in `wait`.
        pub fn listen(&self, wait: f64) -> f64 {
            let end = Instant::now() + Duration::from_secs_f64(wait);
            let (mut n, mut buf) = (0, [0u8; 2048]);
            while Instant::now() < end {
                if self.sock.recv(&mut buf).is_err() {
                    continue;
                }
                if buf[15] == 1 {
                    n += 1;
                } else if n > 0 {
                    break;
                }
            }
            n as f64 * 0.02
        }
    }

    #[test]
    fn leaves_room_under_the_transmit_watchdog() {
        let mut s = State::default();
        let start = Instant::now();
        let mut now = start;
        let mut keyed = 0;
        while now < start + Duration::from_secs(60) {
            // It always has more to say.
            if !s.busy {
                s.say(&[0; RATE * 20], false);
            }
            s.transmit(now);
            keyed += usize::from(s.sending);
            now += TICK;
        }
        let secs = keyed as f64 * 0.02;
        assert!(19.0 < secs && secs <= AIRTIME, "{secs}");
        while now < start + Duration::from_secs(110) {
            s.transmit(now);
            now += TICK;
        }
        assert!(!s.busy, "what had to wait goes out later");
    }

    #[test]
    fn stops_when_talked_over() {
        let (radio, listen, node) = Radio::new();
        let (link, overs) = Link::open(&listen, &node).unwrap();
        link.say(&[0; RATE * 10], false);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                radio.key(1.5);
            });
            assert!(!link.played());
        });
        let over = overs.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(over.len() > RATE && over.iter().any(|s| *s > 7000));
        assert!(radio.listen(1.0) < 3.0);
        link.close();
    }
}
