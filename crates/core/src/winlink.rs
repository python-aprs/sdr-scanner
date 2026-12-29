//! Winlink mail out of connected-mode AX.25 packets.
//!
//! A station and a Winlink gateway (or another station) exchange mail in an
//! AX.25 connection: numbered I frames, acknowledged and sent again when
//! lost. Inside runs the B2F protocol. Each side proposes messages
//! (`FC EM <id> <size> <compressed size> 0`, closed by `F> <checksum>`), the
//! other answers (`FS YN!6250`: yes, no, yes from an offset), and the
//! messages follow as blocks: SOH with the title and offset, STX with up to
//! 256 bytes each, EOT with a checksum. A message is LZHUF-compressed
//! (LZSS with adaptive Huffman coding), which is why it can't be read off
//! the packets. Nothing is encrypted.
//!
//! [`sessions`] undoes all that from what was heard. Listening in has one
//! limit the two stations don't: a frame this receiver missed but the other
//! station got is never sent again, and the compression adapts as it goes,
//! so a message can only be read up to its first missing byte. A transfer
//! resumed in a later connection can fill the hole.

use crate::afsk::Frame;
use std::collections::{BTreeMap, HashMap};

/// Quiet time after which two stations' frames are another connection, even
/// if its opening wasn't heard.
const SESSION_GAP_NS: i64 = 10 * 60 * 1_000_000_000;
/// Largest message taken at its word (compressed, and unpacked). Winlink
/// allows 120 kB compressed.
const MAX_PACKED: usize = 1 << 20;
const MAX_TEXT: usize = 8 << 20;

// ----- AX.25 -----

/// What an AX.25 frame is for, from its control byte (modulo 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Numbered data: its sequence number, and the next one expected back.
    Info {
        ns: u8,
        nr: u8,
    },
    /// Received everything before `nr`.
    Ready(u8),
    /// The same, but send no more for now.
    NotReady(u8),
    /// Send again from `nr`.
    Reject(u8),
    Connect,
    Disconnect,
    /// Connect or disconnect accepted.
    Accept,
    /// Not connected, or refused.
    Refuse,
    /// Unnumbered data (APRS, beacons).
    Unnumbered,
    Other,
}

impl Kind {
    pub fn of(control: u8) -> Kind {
        let nr = control >> 5;
        if control & 1 == 0 {
            return Kind::Info {
                ns: (control >> 1) & 7,
                nr,
            };
        }
        if control & 3 == 1 {
            return match control & 0x0f {
                0x01 => Kind::Ready(nr),
                0x05 => Kind::NotReady(nr),
                0x09 => Kind::Reject(nr),
                _ => Kind::Other,
            };
        }
        match control & 0xef {
            0x2f => Kind::Connect,
            0x43 => Kind::Disconnect,
            0x63 => Kind::Accept,
            0x0f => Kind::Refuse,
            0x03 => Kind::Unnumbered,
            _ => Kind::Other,
        }
    }

    /// A few words for a frame that carries no text of its own; `None` for
    /// one that does.
    pub fn label(self) -> Option<String> {
        Some(match self {
            Kind::Info { .. } | Kind::Unnumbered => return None,
            Kind::Ready(n) => format!("ack, ready for {n}"),
            Kind::NotReady(n) => format!("ack, busy at {n}"),
            Kind::Reject(n) => format!("missed one, resend from {n}"),
            Kind::Connect => "connect".into(),
            Kind::Disconnect => "disconnect".into(),
            Kind::Accept => "accepted".into(),
            Kind::Refuse => "refused, not connected".into(),
            Kind::Other => "control".into(),
        })
    }
}

/// One frame as heard.
#[derive(Debug, Clone)]
pub struct Heard {
    pub id: i64,
    pub time_ns: i64,
    pub freq_hz: f64,
    /// The frame without its FCS.
    pub raw: Vec<u8>,
    /// What it was sent with, when not a packet radio modem: `Modem73`.
    pub modem: Option<String>,
}

/// A connection made with a modem that carries bytes rather than packets
/// (VARA).
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub id: i64,
    pub modem: String,
    pub freq_hz: f64,
    pub start_ns: i64,
    pub end_ns: i64,
    /// Who called whom.
    pub ends: [String; 2],
    /// What was sent, in order: when, by which of `ends`, and the bytes, or
    /// `None` where some are missing.
    pub sent: Vec<(i64, usize, Option<Vec<u8>>)>,
}

/// A numbered frame, as each time it was heard had it. The decoder repairs
/// bit errors, and now and then "repairs" one into a frame that was never
/// sent; what was heard most often wins.
#[derive(Debug)]
struct Numbered {
    time_ns: i64,
    versions: Vec<(Vec<u8>, u32)>,
}

impl Numbered {
    fn add(&mut self, info: &[u8]) {
        match self.versions.iter_mut().find(|v| v.0 == info) {
            Some(v) => v.1 += 1,
            None => self.versions.push((info.to_vec(), 1)),
        }
    }

    fn has(&self, info: &[u8]) -> bool {
        self.versions.iter().any(|v| v.0 == info)
    }

    fn info(&self) -> &[u8] {
        self.versions
            .iter()
            .max_by_key(|v| (v.1, v.0.len()))
            .map_or(&[], |v| &v.0)
    }
}

/// How long after an ack a frame with a number still waiting for its own is
/// the same frame again, whatever it says, and not one eight later.
const ACK_FRESH_NS: i64 = 30 * 1_000_000_000;

/// One direction of a connection, its frames put back in order.
#[derive(Debug, Default)]
struct Direction {
    /// By sequence number, counted on past 7.
    frames: BTreeMap<i64, Numbered>,
    high: Option<i64>,
    /// Everything before this was acknowledged by the other side, which was
    /// last heard from then.
    acked: i64,
    acked_ns: Option<i64>,
}

impl Direction {
    /// Where a frame numbered `ns` goes.
    fn place(&self, ns: u8, time_ns: i64, info: &[u8]) -> i64 {
        let ns = ns as i64;
        let Some(high) = self.high else { return ns };
        // At most seven frames are ever waiting for an ack, so the number
        // fits one place from the oldest of them on.
        let from = self.acked.max(high - 6);
        let mut at = from + (ns - from).rem_euclid(8);
        if self.acked_ns.is_some_and(|t| time_ns - t < ACK_FRESH_NS) {
            return at;
        }
        // Without acks to go by, something else in its place means the
        // numbers have gone round since.
        while self.frames.get(&at).is_some_and(|f| !f.has(info)) {
            at += 8;
        }
        at
    }

    fn data(&mut self, ns: u8, time_ns: i64, info: &[u8]) {
        let at = self.place(ns, time_ns, info);
        if self.high.is_none() {
            self.acked = at;
        }
        self.frames
            .entry(at)
            .or_insert_with(|| Numbered {
                time_ns,
                versions: Vec::new(),
            })
            .add(info);
        self.high = Some(self.high.map_or(at, |h| h.max(at)));
    }

    fn ack(&mut self, nr: u8, time_ns: i64) {
        self.acked_ns = Some(time_ns);
        if let Some(high) = self.high {
            let to = self.acked + (nr as i64 - self.acked).rem_euclid(8);
            if to <= high + 1 {
                self.acked = to;
            }
        }
    }

    /// Whether `info` opens another connection: a gateway's login challenge
    /// or refusal, with something else already in its place. Tells one call
    /// from the next when only the gateway is heard.
    fn starts_over(&self, ns: u8, time_ns: i64, info: &[u8]) -> bool {
        (info.starts_with(b";PQ:") || info.ends_with(b"cannot accept connections at this time\r"))
            && self
                .frames
                .contains_key(&(self.place(ns, time_ns, info) - 8))
    }

    fn missing(&self) -> usize {
        match (self.frames.keys().next(), self.high) {
            (Some(&lo), Some(hi)) => (hi - lo + 1) as usize - self.frames.len(),
            _ => 0,
        }
    }
}

/// A connection between two stations, as frames.
#[derive(Debug)]
struct Connection {
    /// The two stations; the first one called, when that was heard.
    ends: [String; 2],
    called: bool,
    modem: Option<String>,
    freq_hz: f64,
    id: i64,
    start_ns: i64,
    end_ns: i64,
    /// Last of SABM, DISC or UA: an answer to a connect is not a connect
    /// that went unheard.
    pending: Option<Kind>,
    /// What each end sent.
    sent: [Direction; 2],
}

/// Sort frames into connections, in the order they began.
fn connections(heard: &[Heard]) -> Vec<Connection> {
    let mut done = Vec::new();
    let mut open: HashMap<(i64, String, String), Connection> = HashMap::new();
    for p in heard {
        let Some(f) = Frame::parse(&p.raw) else {
            continue;
        };
        let kind = Kind::of(f.control);
        if matches!(kind, Kind::Unnumbered | Kind::Other) {
            continue;
        }
        let (a, b) = if f.source < f.dest {
            (f.source.clone(), f.dest.clone())
        } else {
            (f.dest.clone(), f.source.clone())
        };
        let key = (p.freq_hz.round() as i64, a, b);
        let starts_over = |c: &Connection| match kind {
            Kind::Info { ns, .. } => {
                c.sent[usize::from(c.ends[0] != f.source)].starts_over(ns, p.time_ns, &f.info)
            }
            _ => false,
        };
        let fresh = match open.get(&key) {
            None => true,
            Some(c) => {
                p.time_ns - c.end_ns > SESSION_GAP_NS
                    || kind == Kind::Connect
                    || starts_over(c)
                    // Accepting a connect that wasn't heard.
                    || (kind == Kind::Accept
                        && c.pending.is_none()
                        && c.sent.iter().any(|d| d.high.is_some()))
            }
        };
        if fresh {
            let c = Connection {
                ends: [f.source.clone(), f.dest.clone()],
                called: kind == Kind::Connect,
                modem: p.modem.clone(),
                freq_hz: p.freq_hz,
                id: p.id,
                start_ns: p.time_ns,
                end_ns: p.time_ns,
                pending: None,
                sent: Default::default(),
            };
            done.extend(open.insert(key.clone(), c));
        }
        let Some(c) = open.get_mut(&key) else {
            continue;
        };
        c.end_ns = c.end_ns.max(p.time_ns);
        let me = usize::from(c.ends[0] != f.source);
        match kind {
            Kind::Info { ns, nr } => {
                c.pending = None;
                c.sent[1 - me].ack(nr, p.time_ns);
                c.sent[me].data(ns, p.time_ns, &f.info);
            }
            Kind::Ready(nr) | Kind::NotReady(nr) | Kind::Reject(nr) => {
                c.sent[1 - me].ack(nr, p.time_ns);
            }
            Kind::Connect | Kind::Disconnect => c.pending = Some(kind),
            _ => {}
        }
    }
    done.extend(open.into_values());
    done.sort_by_key(|c| (c.start_ns, c.id));
    done
}

impl Connection {
    /// A stream's pieces stand for numbered frames, and one that is missing
    /// for a number not heard.
    fn of(s: &Stream) -> Connection {
        let mut sent: [Direction; 2] = Default::default();
        for (time_ns, from, bytes) in &s.sent {
            let d = &mut sent[from & 1];
            let at = d.high.map_or(0, |h| h + 1);
            d.high = Some(at);
            if let Some(b) = bytes {
                let mut f = Numbered {
                    time_ns: *time_ns,
                    versions: Vec::new(),
                };
                f.add(b);
                d.frames.insert(at, f);
            }
        }
        Connection {
            ends: s.ends.clone(),
            called: true,
            modem: Some(s.modem.clone()),
            freq_hz: s.freq_hz,
            id: s.id,
            start_ns: s.start_ns,
            end_ns: s.end_ns,
            pending: None,
            sent,
        }
    }
}

// ----- B2F -----

/// A message one side offered.
#[derive(Debug, Clone)]
struct Offer {
    time_ns: i64,
    mid: String,
    size: usize,
    packed: usize,
    /// Which run of proposals it came in (they are answered together).
    batch: usize,
}

/// A run of message bytes, as blocks carried them.
#[derive(Debug)]
struct Run {
    title: String,
    offset: usize,
    bytes: Vec<u8>,
    time_ns: i64,
}

/// What one side of a connection said.
#[derive(Debug, Default)]
struct Side {
    offers: Vec<Offer>,
    /// `FS` answers to the other side's offers.
    answers: Vec<(i64, Vec<bool>)>,
    runs: Vec<Run>,
    /// Titles and senders of waiting mail (`;PM:` lines), by message.
    pending: HashMap<String, (String, String)>,
    /// It named itself a Winlink program (`[WL2K-5.0-B2FWIHJM$]`).
    b2f: bool,
    /// It prompted for the other's turn, as the station called does.
    prompted: bool,
    /// It turned the caller away.
    refused: bool,
}

/// The title and offset of a message's opening block, and its length.
fn opening(b: &[u8]) -> Option<(String, usize, usize)> {
    let n = *b.get(1)? as usize;
    let head = b.get(2..2 + n)?;
    let mut parts = head.split(|&c| c == 0);
    let title = latin1(parts.next()?);
    let offset = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    (b[0] == 1).then_some((title, offset, 2 + n))
}

/// Whether `b` is a message's data cut short, starting a block: the part
/// of it that was heard.
fn cut_block(b: &[u8]) -> &[u8] {
    match b {
        [2, n, rest @ ..] => &rest[..rest.len().min(block_len(*n))],
        _ => &[],
    }
}

fn block_len(n: u8) -> usize {
    if n == 0 { 256 } else { n as usize }
}

impl Side {
    fn read(dir: &Direction) -> Side {
        let mut s = Side::default();
        let mut buf: Vec<u8> = Vec::new();
        let mut batch = 0;
        // In a message's blocks; or lost, until a frame starts something
        // recognizable.
        let mut in_message = false;
        let mut lost = false;
        let mut last: Option<i64> = None;
        for (&at, frame) in &dir.frames {
            let (time_ns, info) = (frame.time_ns, frame.info());
            if last.is_some_and(|l| at != l + 1) {
                if in_message && !lost {
                    let cut = cut_block(&buf).to_vec();
                    if let Some(r) = s.runs.last_mut() {
                        r.bytes.extend(cut);
                    }
                }
                buf.clear();
                lost = true;
            }
            last = Some(at);
            if lost {
                let text = info
                    .iter()
                    .all(|&c| matches!(c, b'\r' | b'\n' | 0x20..0x7f));
                if opening(info).is_none() && !(text && info.ends_with(b"\r")) {
                    continue;
                }
                lost = false;
                in_message = false;
            }
            buf.extend_from_slice(info);
            let mut used = 0;
            loop {
                let b = &buf[used..];
                let Some(&first) = b.first() else { break };
                if !in_message {
                    if first == 1 {
                        match opening(b) {
                            Some((title, offset, n)) => {
                                s.runs.push(Run {
                                    title,
                                    offset,
                                    bytes: Vec::new(),
                                    time_ns,
                                });
                                in_message = true;
                                used += n;
                                continue;
                            }
                            None if b.len() < 2 + *b.get(1).unwrap_or(&255) as usize => break,
                            None => lost = true,
                        }
                        break;
                    }
                    let Some(n) = b.iter().position(|&c| c == b'\r') else {
                        break;
                    };
                    let line = latin1(&b[..n]);
                    s.line(line.trim(), time_ns, &mut batch);
                    used += n + 1;
                    continue;
                }
                match first {
                    2 => {
                        let Some(&n) = b.get(1) else { break };
                        let n = block_len(n);
                        let Some(data) = b.get(2..2 + n) else { break };
                        if let Some(r) = s.runs.last_mut()
                            && r.bytes.len() < MAX_PACKED
                        {
                            r.bytes.extend_from_slice(data);
                        }
                        used += 2 + n;
                    }
                    4 => {
                        if b.len() < 2 {
                            break;
                        }
                        in_message = false;
                        used += 2;
                    }
                    _ => {
                        lost = true;
                        break;
                    }
                }
            }
            if lost {
                buf.clear();
            } else {
                buf.drain(..used);
            }
        }
        if in_message && !lost {
            let cut = cut_block(&buf).to_vec();
            if let Some(r) = s.runs.last_mut() {
                r.bytes.extend(cut);
            }
        }
        s
    }

    fn line(&mut self, line: &str, time_ns: i64, batch: &mut usize) {
        if line.starts_with('[') && line.ends_with("$]") && line.contains("-B2F") {
            self.b2f = true;
        } else if line.ends_with('>') && !line.starts_with("F>") {
            self.prompted = true;
        } else if line.starts_with("F>") {
            *batch += 1;
        } else if let Some(rest) = line.strip_prefix("FC ") {
            let mut w = rest.split_whitespace().skip(1);
            if let (Some(mid), Some(Ok(size)), Some(Ok(packed))) = (
                w.next(),
                w.next().map(str::parse),
                w.next().map(str::parse::<usize>),
            ) && packed <= MAX_PACKED
            {
                self.offers.push(Offer {
                    time_ns,
                    mid: mid.to_string(),
                    size,
                    packed,
                    batch: *batch,
                });
            }
        } else if let Some(rest) = line.strip_prefix("FS ") {
            // One sign per offer; `!` and `A` carry an offset, which the
            // message's opening block says again.
            let yes = rest
                .chars()
                .filter(|c| !c.is_ascii_digit() && !c.is_whitespace())
                .map(|c| matches!(c.to_ascii_uppercase(), 'Y' | '+' | 'H' | '!' | 'A'))
                .collect();
            self.answers.push((time_ns, yes));
        } else if let Some(rest) = line.strip_prefix(";PM: ") {
            // ;PM: <to> <id> <size> <from> <title>
            let w: Vec<&str> = rest.splitn(5, ' ').collect();
            if let [_, mid, _, from, title] = w[..] {
                self.pending
                    .insert(mid.to_string(), (from.to_string(), title.to_string()));
            }
        } else if line.contains("cannot accept connections") {
            self.refused = true;
        }
    }
}

// ----- LZHUF -----

const LOOKAHEAD: usize = 60;
const THRESHOLD: usize = 2;
const CHARS: usize = 256 - THRESHOLD + LOOKAHEAD;
const NODES: usize = CHARS * 2 - 1;
const ROOT: usize = NODES - 1;
const MAX_FREQ: u32 = 0x8000;
/// Code lengths of the upper six bits of a match's position.
const POSITION_BITS: [(u32, usize); 6] = [(3, 1), (4, 3), (5, 8), (6, 12), (7, 24), (8, 16)];

/// The adaptive Huffman tree: leaves are `NODES + symbol` in `son`.
struct Tree {
    freq: [u32; NODES + 1],
    parent: [usize; NODES + CHARS],
    son: [usize; NODES],
}

impl Tree {
    fn new() -> Tree {
        let mut t = Tree {
            freq: [0; NODES + 1],
            parent: [0; NODES + CHARS],
            son: [0; NODES],
        };
        for i in 0..CHARS {
            t.freq[i] = 1;
            t.son[i] = i + NODES;
            t.parent[i + NODES] = i;
        }
        for (k, j) in (CHARS..NODES).enumerate() {
            let i = 2 * k;
            t.freq[j] = t.freq[i] + t.freq[i + 1];
            t.son[j] = i;
            t.parent[i] = j;
            t.parent[i + 1] = j;
        }
        t.freq[NODES] = u32::MAX;
        t
    }

    /// Halve the counts and build the tree anew.
    fn rebuild(&mut self) {
        let mut j = 0;
        for i in 0..NODES {
            if self.son[i] >= NODES {
                self.freq[j] = self.freq[i].div_ceil(2);
                self.son[j] = self.son[i];
                j += 1;
            }
        }
        for (n, j) in (CHARS..NODES).enumerate() {
            let i = 2 * n;
            let f = self.freq[i] + self.freq[i + 1];
            let k = self.freq[..j].partition_point(|&x| x <= f);
            self.freq.copy_within(k..j, k + 1);
            self.son.copy_within(k..j, k + 1);
            self.freq[k] = f;
            self.son[k] = i;
        }
        for i in 0..NODES {
            let k = self.son[i];
            self.parent[k] = i;
            if k < NODES {
                self.parent[k + 1] = i;
            }
        }
    }

    /// Count a symbol, keeping the nodes in order of count.
    fn update(&mut self, symbol: usize) {
        if self.freq[ROOT] == MAX_FREQ {
            self.rebuild();
        }
        let mut c = self.parent[symbol + NODES];
        loop {
            self.freq[c] += 1;
            let k = self.freq[c];
            let mut l = c + 1;
            if k > self.freq[l] {
                while k > self.freq[l + 1] {
                    l += 1;
                }
                self.freq.swap(c, l);
                let (i, j) = (self.son[c], self.son[l]);
                self.parent[i] = l;
                if i < NODES {
                    self.parent[i + 1] = l;
                }
                self.parent[j] = c;
                if j < NODES {
                    self.parent[j + 1] = c;
                }
                self.son.swap(c, l);
                c = l;
            }
            if c == ROOT {
                break;
            }
            c = self.parent[c];
        }
    }
}

/// Unpack up to `len` bytes of LZHUF data, or as many as a cut-off `data`
/// holds.
fn unpack(data: &[u8], len: usize) -> Vec<u8> {
    let mut at = 0usize;
    let mut bit = || {
        let b = data.get(at / 8).map(|b| ((b >> (7 - at % 8)) & 1) as usize);
        at += 1;
        b
    };
    let mut tree = Tree::new();
    let mut out: Vec<u8> = Vec::new();
    // None of the data's bits are left: what's decoded is all there is.
    let mut step = |out: &mut Vec<u8>| -> Option<()> {
        let mut c = tree.son[ROOT];
        while c < NODES {
            c = tree.son[c + bit()?];
        }
        let c = c - NODES;
        tree.update(c);
        if c < 256 {
            out.push(c as u8);
            return Some(());
        }
        // The position's upper six bits: a canonical code.
        let (mut code, mut first, mut index, mut bits) = (0usize, 0usize, 0usize, 0);
        let upper = 'code: {
            for (n, count) in POSITION_BITS {
                while bits < n {
                    code = code * 2 + bit()?;
                    first *= 2;
                    bits += 1;
                }
                if code < first + count {
                    break 'code index + code - first;
                }
                first += count;
                index += count;
            }
            return None;
        };
        let mut lower = 0;
        for _ in 0..6 {
            lower = lower * 2 + bit()?;
        }
        let back = upper * 64 + lower + 1;
        for _ in 0..c - 255 + THRESHOLD {
            // Before the start, the window is spaces.
            let b = out.len().checked_sub(back).map_or(b' ', |i| out[i]);
            out.push(b);
        }
        Some(())
    };
    while out.len() < len && step(&mut out).is_some() {}
    out.truncate(len);
    out
}

/// CRC-16/XMODEM, over a message's length and data.
fn crc(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |crc, &b| {
        (0..8).fold(crc ^ ((b as u16) << 8), |c, _| {
            if c & 0x8000 != 0 {
                (c << 1) ^ 0x1021
            } else {
                c << 1
            }
        })
    })
}

// ----- messages -----

/// ISO 8859-1, what Winlink mail is written in.
fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

fn text(b: &[u8]) -> String {
    // The cut end of a partial message may split a UTF-8 character.
    let s = match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&b[..e.valid_up_to()]).into_owned()
        }
        Err(_) => latin1(b),
    };
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// A file attached to a message.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct Attachment {
    pub name: String,
    pub size: usize,
    /// How much of it was received.
    pub have: usize,
    /// Its content, when that is text (Winlink forms are XML).
    pub text: Option<String>,
}

/// A message, as far as it was received.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct Message {
    pub mid: String,
    /// The title its transfer opened with, or that was announced.
    pub title: String,
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    /// As the message has it, `2026/12/13 16:05` (UTC).
    pub date: String,
    pub body: String,
    pub attachments: Vec<Attachment>,
    /// Compressed size, and how much of it was received: in all, and from
    /// the start up to the first hole (what can be unpacked).
    pub packed: usize,
    pub have: usize,
    pub readable: usize,
    /// Unpacked size, and how much was.
    pub size: usize,
    pub unpacked: usize,
    /// All of it was received and the checksum is right.
    pub complete: bool,
}

impl Message {
    /// Fill in what the unpacked text says.
    fn read(&mut self, raw: &[u8]) {
        self.unpacked = raw.len();
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n");
        let head = latin1(&raw[..end.unwrap_or(raw.len())]);
        let mut lines: Vec<&str> = head.split("\r\n").collect();
        if end.is_none() {
            // The last header may be cut short.
            lines.pop();
        }
        let mut body_len = None;
        for l in lines {
            let Some((k, v)) = l.split_once(':') else {
                continue;
            };
            let v = v.trim();
            match k.to_ascii_lowercase().as_str() {
                "from" => self.from = v.to_string(),
                "to" => self.to.push(v.to_string()),
                "cc" => self.cc.push(v.to_string()),
                "subject" => self.subject = v.to_string(),
                "date" => self.date = v.to_string(),
                "body" => body_len = v.parse::<usize>().ok(),
                "file" => {
                    if let Some((n, name)) = v.split_once(' ')
                        && let Ok(size) = n.parse()
                    {
                        self.attachments.push(Attachment {
                            name: name.trim().to_string(),
                            size,
                            ..Default::default()
                        });
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { return };
        // The body, then each file, with a line break between.
        let mut rest = &raw[end + 4..];
        let n = body_len.unwrap_or(rest.len()).min(rest.len());
        self.body = text(&rest[..n]);
        rest = &rest[n..];
        for a in &mut self.attachments {
            rest = rest.strip_prefix(b"\r\n").unwrap_or(rest);
            let n = a.size.min(rest.len());
            let data = &rest[..n];
            a.have = n;
            let is_text = n > 0
                && data
                    .iter()
                    .all(|&c| c >= 0x20 || matches!(c, b'\r' | b'\n' | b'\t'));
            a.text = is_text.then(|| text(data));
            rest = &rest[n..];
        }
    }
}

/// A message's transfer in one session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Transfer {
    pub mid: String,
    /// When it was offered.
    pub time_ns: i64,
    pub sender: String,
    pub receiver: String,
    /// The receiver didn't want it (it has it already, most often).
    pub declined: bool,
    /// Where in the compressed data it took up an earlier transfer, and how
    /// many bytes were heard here.
    pub offset: usize,
    pub heard: usize,
}

/// One connection between two stations running Winlink.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Session {
    /// The first packet's id, or the [`Stream`]'s.
    pub id: i64,
    /// What it was sent with, when not a packet radio modem.
    pub modem: Option<String>,
    pub freq_hz: f64,
    pub start_ns: i64,
    pub end_ns: i64,
    /// Who called whom.
    pub caller: String,
    pub called: String,
    /// The station called turned the caller away.
    pub refused: bool,
    pub transfers: Vec<Transfer>,
    /// Data packets of the connection, and how many of those weren't heard.
    pub packets: usize,
    pub missed: usize,
}

/// Winlink sessions, oldest first, and their messages by id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mail {
    pub sessions: Vec<Session>,
    pub messages: HashMap<String, Message>,
}

/// The compressed message, pieced together from every transfer of it.
struct Pieces {
    size: usize,
    title: String,
    from: String,
    bytes: Vec<Option<u8>>,
}

/// Find the Winlink sessions in `heard` (in the order it was heard) and in
/// `streams`, and read the messages they passed.
pub fn sessions(heard: &[Heard], streams: &[Stream]) -> Mail {
    let mut mail = Mail::default();
    let mut pieces: HashMap<String, Pieces> = HashMap::new();
    let mut all = connections(heard);
    all.extend(streams.iter().map(Connection::of));
    all.sort_by_key(|c| (c.start_ns, c.id));
    for c in all {
        let sides = [Side::read(&c.sent[0]), Side::read(&c.sent[1])];
        if !sides.iter().any(|s| s.b2f || !s.offers.is_empty()) {
            continue;
        }
        // Not heard calling: the station that prompts was called.
        let caller = if c.called {
            0
        } else {
            usize::from(sides[0].prompted)
        };
        let mut transfers = Vec::new();
        for me in 0..2 {
            let (side, other) = (&sides[me], &sides[1 - me]);
            let mut taken: Vec<Transfer> = Vec::new();
            for (k, o) in side.offers.iter().enumerate() {
                let batch = side.offers.partition_point(|x| x.batch < o.batch);
                let until = side
                    .offers
                    .iter()
                    .find(|x| x.batch > o.batch)
                    .map_or(i64::MAX, |x| x.time_ns);
                let answer = other
                    .answers
                    .iter()
                    .find(|(t, _)| *t >= o.time_ns && *t < until)
                    .and_then(|(_, a)| a.get(k - batch));
                taken.push(Transfer {
                    mid: o.mid.clone(),
                    time_ns: o.time_ns,
                    sender: c.ends[me].clone(),
                    receiver: c.ends[1 - me].clone(),
                    declined: answer == Some(&false),
                    offset: 0,
                    heard: 0,
                });
                let p = pieces.entry(o.mid.clone()).or_insert_with(|| Pieces {
                    size: o.size,
                    title: String::new(),
                    from: String::new(),
                    bytes: vec![None; o.packed],
                });
                if let Some((from, title)) = side.pending.get(&o.mid) {
                    p.from.clone_from(from);
                    p.title.clone_from(title);
                }
            }
            // The messages follow in the order they were offered; one whose
            // opening wasn't heard is skipped by what the next one says it
            // is.
            let mut next = 0;
            for run in &side.runs {
                let named = named(run);
                let found = taken.iter().enumerate().skip(next).position(|(k, t)| {
                    !t.declined
                        && side.offers[k].time_ns <= run.time_ns
                        && named.as_ref().is_none_or(|m| *m == t.mid)
                });
                let Some(k) = found.map(|n| n + next) else {
                    continue;
                };
                next = k + 1;
                let t = &mut taken[k];
                let Some(p) = pieces.get_mut(&t.mid) else {
                    continue;
                };
                p.title.clone_from(&run.title);
                t.offset = run.offset;
                // A resumed message starts with its first six bytes again
                // (checksum and size).
                let again = if run.offset > 0 { 6 } else { 0 };
                for (n, &b) in run.bytes.iter().enumerate() {
                    let at = if n < again { n } else { run.offset + n - again };
                    if let Some(slot) = p.bytes.get_mut(at) {
                        slot.get_or_insert(b);
                        t.heard += usize::from(n >= again);
                    }
                }
            }
            transfers.extend(taken);
        }
        transfers.sort_by_key(|t| t.time_ns);
        mail.sessions.push(Session {
            id: c.id,
            modem: c.modem.clone(),
            freq_hz: c.freq_hz,
            start_ns: c.start_ns,
            end_ns: c.end_ns,
            caller: c.ends[caller].clone(),
            called: c.ends[1 - caller].clone(),
            refused: sides.iter().any(|s| s.refused),
            transfers,
            packets: c.sent.iter().map(|d| d.frames.len() + d.missing()).sum(),
            missed: c.sent.iter().map(Direction::missing).sum(),
        });
    }
    mail.messages = pieces
        .into_iter()
        .map(|(mid, p)| (mid.clone(), assemble(mid, p)))
        .collect();
    mail
}

/// The id a message's own first line gives (`MID: ...`), when its start was
/// heard.
fn named(run: &Run) -> Option<String> {
    if run.offset > 0 {
        return None;
    }
    let start = latin1(&unpack(run.bytes.get(6..)?, 40));
    let (mid, _) = start.strip_prefix("MID: ")?.split_once('\r')?;
    Some(mid.to_string())
}

fn assemble(mid: String, p: Pieces) -> Message {
    let start: Vec<u8> = p.bytes.iter().map_while(|b| *b).collect();
    let mut m = Message {
        mid,
        subject: p.title.clone(),
        title: p.title,
        from: p.from,
        packed: p.bytes.len(),
        have: p.bytes.iter().flatten().count(),
        readable: start.len(),
        size: p.size,
        ..Default::default()
    };
    if let Some((head, data)) = start.split_at_checked(6) {
        let raw = unpack(data, p.size.min(MAX_TEXT));
        m.complete = start.len() == p.bytes.len()
            && raw.len() == p.size
            && crc(&start[2..]) == u16::from_le_bytes([head[0], head[1]]);
        m.read(&raw);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LZHUF-compress `data` with greedy matching, as a message's blocks
    /// carry it.
    fn pack(data: &[u8]) -> Vec<u8> {
        fn put(bits: &mut Vec<bool>, v: usize, n: u32) {
            bits.extend((0..n).rev().map(|i| (v >> i) & 1 == 1));
        }
        fn symbol(tree: &mut Tree, bits: &mut Vec<bool>, c: usize) {
            let mut path = Vec::new();
            let mut k = tree.parent[c + NODES];
            while k != ROOT {
                path.push(k & 1 == 1);
                k = tree.parent[k];
            }
            bits.extend(path.into_iter().rev());
            tree.update(c);
        }
        let mut tree = Tree::new();
        let mut bits = Vec::new();
        let mut i = 0;
        while i < data.len() {
            let mut best = (0, 0);
            for back in 1..=i.min(2048 - LOOKAHEAD) {
                let n = (0..LOOKAHEAD.min(data.len() - i))
                    .take_while(|&n| data[i + n] == data[i + n - back])
                    .count();
                if n > best.0 {
                    best = (n, back);
                }
            }
            let (n, back) = best;
            if n <= THRESHOLD {
                symbol(&mut tree, &mut bits, data[i] as usize);
                i += 1;
                continue;
            }
            symbol(&mut tree, &mut bits, 255 - THRESHOLD + n);
            let (mut code, mut index) = (0, (back - 1) / 64);
            let mut last = 3;
            for (len, count) in POSITION_BITS {
                code <<= len - last;
                last = len;
                if index < count {
                    put(&mut bits, code + index, len);
                    break;
                }
                code += count;
                index -= count;
            }
            put(&mut bits, (back - 1) % 64, 6);
            i += n;
        }
        let mut out = vec![0, 0];
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(bits.chunks(8).map(|b| {
            b.iter()
                .enumerate()
                .fold(0, |v, (i, &x)| v | (x as u8) << (7 - i))
        }));
        let c = crc(&out[2..]).to_le_bytes();
        out[..2].copy_from_slice(&c);
        out
    }

    fn blocks(title: &str, offset: usize, packed: &[u8]) -> Vec<u8> {
        let head = format!("{title}\0{offset}\0");
        let mut out = vec![1, head.len() as u8];
        out.extend(head.bytes());
        let mut data = packed[offset..].to_vec();
        if offset > 0 {
            data.splice(0..0, packed[..6].iter().copied());
        }
        for b in data.chunks(250) {
            out.extend([2, b.len() as u8]);
            out.extend(b);
        }
        let sum = data.iter().fold(0u8, |s, &b| s.wrapping_add(b));
        out.extend([4, sum.wrapping_neg()]);
        out
    }

    /// Two stations talking: frames as heard, with sequence numbers kept.
    struct Air {
        heard: Vec<Heard>,
        ns: [u8; 2],
    }

    const ENDS: [&str; 2] = ["W1AW", "N0CALL"];

    impl Air {
        fn new() -> Air {
            Air {
                heard: Vec::new(),
                ns: [0; 2],
            }
        }
        fn frame(&mut self, from: usize, control: u8, info: &[u8]) {
            let mut raw = Vec::new();
            for (i, call) in [ENDS[1 - from], ENDS[from]].iter().enumerate() {
                raw.extend(format!("{call:<6}").bytes().map(|c| c << 1));
                raw.push(0x60 | i as u8);
            }
            raw.push(control);
            if control & 1 == 0 {
                raw.push(0xf0);
            }
            raw.extend(info);
            let id = self.heard.len() as i64 + 1;
            self.heard.push(Heard {
                id,
                time_ns: id * 1_000_000_000,
                freq_hz: 144.92e6,
                raw,
                modem: None,
            });
        }
        fn connect(&mut self) {
            self.ns = [0; 2];
            self.frame(0, 0x3f, b"");
            self.frame(1, 0x73, b"");
        }
        fn say(&mut self, from: usize, data: &[u8]) {
            for d in data.chunks(128) {
                let nr = self.ns[1 - from];
                self.frame(from, nr << 5 | self.ns[from] << 1, d);
                self.ns[from] = (self.ns[from] + 1) % 8;
                let nr = self.ns[from];
                self.frame(1 - from, nr << 5 | 1, b"");
            }
        }
        fn greet(&mut self) {
            self.connect();
            self.say(1, b"[WL2K-5.0-B2FWIHJM$]\r");
            self.say(1, b"CMS via N0CALL >\r");
            self.say(0, b"[RMS Express-1.8.6.0-B2FHM$]\r\n");
        }
        fn offer(&mut self, mid: &str, text: &[u8], packed: &[u8], answer: &str) {
            let l = format!("FC EM {mid} {} {} 0\r", text.len(), packed.len());
            self.say(0, l.as_bytes());
            self.say(0, b"F> 00\r");
            self.say(1, format!("FS {answer}\r").as_bytes());
        }
    }

    fn letter(mid: &str, lines: usize) -> Vec<u8> {
        let body: String = (0..lines)
            .map(|i| format!("Line {i} says {}.\r\n", i * i * 7919))
            .collect();
        let file = "<?xml version=\"1.0\"?>";
        format!(
            "MID: {mid}\r\nDate: 2026/12/13 16:05\r\nFrom: W1AW\r\nTo: N0CALL\r\nTo: K1ABC\r\n\
             Subject: Hello\r\nBody: {}\r\nFile: {} form.xml\r\n\r\n{body}\r\n{file}\r\n",
            body.len(),
            file.len()
        )
        .into_bytes()
    }

    /// A session passing one message.
    fn example() -> Vec<Heard> {
        let mut air = Air::new();
        let text = letter("AAAABBBBCCCC", 40);
        let packed = pack(&text);
        air.greet();
        air.offer("AAAABBBBCCCC", &text, &packed, "Y");
        air.say(0, &blocks("Hello", 0, &packed));
        air.heard
    }

    #[test]
    fn unpacks_what_it_packs() {
        // Long enough to rebuild the tree (every 32 k symbols).
        let mut x = 1u32;
        let data: Vec<u8> = (0..60_000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        let packed = pack(&data);
        assert_eq!(unpack(&packed[6..], data.len()), data);
        // Cut short, it gives what came before the cut.
        let part = unpack(&packed[6..3000], data.len());
        assert!(part.len() > 2000 && data.starts_with(&part));
    }

    /// `testdata/winlink.txt` is [`example`] written down, so a mistake the
    /// packing here shares with the unpacking doesn't go unnoticed later.
    #[test]
    fn example_is_as_written_down() {
        let lines: String = example()
            .iter()
            .map(|h| {
                let hex: String = h.raw.iter().map(|b| format!("{b:02x}")).collect();
                format!("{} {hex}\n", h.time_ns)
            })
            .collect();
        assert_eq!(lines, include_str!("../testdata/winlink.txt"));
    }

    #[test]
    fn reads_a_message() {
        let mail = sessions(&example(), &[]);
        assert_eq!(mail.sessions.len(), 1);
        let s = &mail.sessions[0];
        assert_eq!((s.caller.as_str(), s.called.as_str()), ("W1AW", "N0CALL"));
        assert_eq!(s.missed, 0);
        assert_eq!(s.transfers.len(), 1);
        let m = &mail.messages["AAAABBBBCCCC"];
        assert!(m.complete);
        assert_eq!(m.subject, "Hello");
        assert_eq!(m.to, ["N0CALL", "K1ABC"]);
        assert!(m.body.starts_with("Line 0 says 0.\nLine 1"));
        assert_eq!(
            m.attachments[0].text.as_deref(),
            Some("<?xml version=\"1.0\"?>")
        );
    }

    #[test]
    fn a_stream_of_bytes_reads_the_same() {
        let text = letter("AAAABBBBCCCC", 40);
        let packed = pack(&text);
        let offer = format!("FC EM AAAABBBBCCCC {} {} 0\r", text.len(), packed.len());
        let sent = |cut: bool| {
            let mut sent = vec![
                (1, 1, Some(b"[WL2K-5.0-B2FWIHJM$]\rCMS via".to_vec())),
                (2, 1, Some(b" N0CALL >\r".to_vec())),
                (3, 0, Some(b"[RMS Express-1.8.6.0-B2FHM$]\r".to_vec())),
                (4, 0, Some(format!("{offer}F> 00\r").into_bytes())),
                (5, 1, Some(b"FS Y\r".to_vec())),
            ];
            for (i, b) in blocks("Hello", 0, &packed).chunks(200).enumerate() {
                sent.push((6, 0, (!cut || i != 2).then(|| b.to_vec())));
            }
            Stream {
                id: -4,
                modem: "VARA FM".into(),
                freq_hz: 144.96e6,
                start_ns: 1,
                end_ns: 9,
                ends: ENDS.map(String::from),
                sent,
            }
        };
        let whole = sessions(&example(), &[]);
        let mail = sessions(&[], &[sent(false)]);
        assert_eq!(mail.messages, whole.messages);
        let s = &mail.sessions[0];
        assert_eq!(
            (s.caller.as_str(), s.modem.as_deref()),
            ("W1AW", Some("VARA FM"))
        );
        assert_eq!((s.id, s.missed), (-4, 0));
        // Next to the packets of the same message, a hole does no harm.
        let mail = sessions(&example(), &[sent(true)]);
        assert_eq!(
            mail.sessions.iter().map(|s| s.missed).collect::<Vec<_>>(),
            [1, 0]
        );
        assert_eq!(mail.messages, whole.messages);
    }

    #[test]
    fn repeats_fill_holes() {
        let mut heard = example();
        let whole = sessions(&heard, &[]);
        // A data frame missed, then sent again after the two that followed.
        let n = heard.len() - 8;
        let i = (n..).find(|&i| heard[i].raw[14] & 1 == 0).unwrap();
        let mut again = heard.remove(i);
        again.time_ns = heard[i + 3].time_ns;
        // The acks for it weren't sent yet either.
        heard.retain(|h| h.raw[14] & 1 == 0 || h.id < again.id);
        heard.insert(i + 2, again.clone());
        // And once more.
        heard.push(again);
        let mail = sessions(&heard, &[]);
        assert_eq!(mail.messages, whole.messages);
        assert_eq!(mail.sessions[0].missed, 0);
    }

    #[test]
    fn a_hole_cuts_a_message_and_a_resumed_transfer_fills_it() {
        let mut air = Air::new();
        let text = letter("AAAABBBBCCCC", 200);
        let packed = pack(&text);
        air.greet();
        air.offer("AAAABBBBCCCC", &text, &packed, "Y");
        let from = air.heard.len();
        air.say(0, &blocks("Hello", 0, &packed));
        // The sixth data frame isn't heard.
        air.heard.remove(from + 10);
        let mail = sessions(&air.heard, &[]);
        let m = &mail.messages["AAAABBBBCCCC"];
        assert!(!m.complete);
        assert_eq!(mail.sessions[0].missed, 1);
        // Five frames, less the opening (10 bytes) and three block headers.
        assert_eq!(m.readable, 5 * 128 - 10 - 6);
        assert!(m.body.len() > 500);
        let whole = text_body(&text);
        assert!(whole.starts_with(&m.body));
        // The next session takes it up at byte 500.
        air.greet();
        air.offer("AAAABBBBCCCC", &text, &packed, "!500");
        air.say(0, &blocks("Hello", 500, &packed));
        let mail = sessions(&air.heard, &[]);
        assert_eq!(mail.sessions.len(), 2);
        assert_eq!(mail.sessions[1].transfers[0].offset, 500);
        assert!(mail.messages["AAAABBBBCCCC"].complete);
        assert_eq!(mail.messages["AAAABBBBCCCC"].body, whole);
    }

    fn text_body(raw: &[u8]) -> String {
        let mut m = Message::default();
        m.read(raw);
        m.body
    }

    #[test]
    fn declined_and_unheard_messages_dont_shift_the_rest() {
        let mut air = Air::new();
        let mids = ["AAAAAAAAAAAA", "BBBBBBBBBBBB", "CCCCCCCCCCCC"];
        let texts = mids.map(|m| letter(m, 30));
        let packed = [0, 1, 2].map(|i| pack(&texts[i]));
        air.greet();
        for i in 0..3 {
            let l = format!(
                "FC EM {} {} {} 0\r",
                mids[i],
                texts[i].len(),
                packed[i].len()
            );
            air.say(0, l.as_bytes());
        }
        air.say(0, b"F> 00\r");
        air.say(1, b"FS NYY\r");
        let from = air.heard.len();
        air.say(0, &blocks("Hello", 0, &packed[1]));
        // B's opening frame isn't heard.
        air.heard.remove(from);
        air.say(0, &blocks("Hello", 0, &packed[2]));
        let mail = sessions(&air.heard, &[]);
        assert!(mail.sessions[0].transfers[0].declined);
        assert_eq!(mail.messages[mids[1]].have, 0);
        assert!(mail.messages[mids[2]].complete);
    }

    #[test]
    fn junk_is_harmless() {
        // Every truncation and a flipped byte in every frame.
        let heard = example();
        for i in 0..heard.len() {
            for at in 14..heard[i].raw.len().min(24) {
                let mut h = heard.clone();
                h[i].raw[at] ^= 0xff;
                sessions(&h, &[]);
                h[i].raw.truncate(at);
                sessions(&h, &[]);
            }
        }
    }

    #[test]
    fn labels_control_frames() {
        assert_eq!(Kind::of(0x3f).label().as_deref(), Some("connect"));
        assert_eq!(Kind::of(0x73), Kind::Accept);
        assert_eq!(Kind::of(0x53), Kind::Disconnect);
        assert_eq!(Kind::of(0x1f), Kind::Refuse);
        assert_eq!(Kind::of(0x61).label().as_deref(), Some("ack, ready for 3"));
        assert_eq!(Kind::of(0x89), Kind::Reject(4));
        assert_eq!(Kind::of(0x03).label(), None);
        assert_eq!(Kind::of(0x46), Kind::Info { ns: 3, nr: 2 });
    }
}
