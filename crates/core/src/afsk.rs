//! 1200-baud AFSK (Bell 202) packet decoding: AX.25 frames from an FM
//! discriminator's output (PLAN.md 3.8, Phase 5).
//!
//! Mark (1200 Hz) and space (2200 Hz) are measured by correlating the
//! audio against both tones over one bit. Transmitters' pre-emphasis and
//! receivers' filters tilt one tone against the other by up to ~10 dB, so,
//! as Direwolf does, several slicers compare mark with space at different
//! weights and sampling points, each with its own clock recovery and
//! HDLC deframer. A frame any of them decodes with a good FCS is kept
//! once; one that fails it, while a packet is on the air, gets one bit or
//! two neighbouring ones flipped to try to make it good.
//!
//! This only gets the frames' text out (source, destination, path, info),
//! not APRS fields.

use std::collections::VecDeque;
use std::f64::consts::PI;

pub const BAUD: f64 = 1200.0;
pub const MARK_HZ: f64 = 1200.0;
pub const SPACE_HZ: f64 = 2200.0;

/// Weights on the space tone, one slicer each (-6 to +6 dB).
const SPACE_GAINS: [f32; 5] = [0.5, 0.7, 1.0, 1.4, 2.0];
/// Where in a bit the slicers sample it, one set of slicers each. The
/// clock recovery puts transitions at the bit edges, but with a weak
/// signal's jittery transitions the middle is not always the clearest
/// point; slicers sampling a bit early and late get different bits wrong.
const SAMPLE_AT: [f32; 3] = [0.3, 0.5, 0.7];
/// How far each transition pulls the bit clock (fraction of the error).
/// Low enough that one jittered transition does not throw the clock off
/// (about 10 % of a bit on a weak signal); a preamble's transitions still
/// lock it within a few tens of bits.
const PLL_GAIN: f32 = 0.1;
/// Longest frame accepted (AX.25 allows 256 info bytes plus headers).
const MAX_FRAME: usize = 340;
/// Shortest: two addresses, control and FCS.
const MIN_FRAME: usize = 17;
/// Back-to-back HDLC flags that make a preamble (80 ms). Transmitters send
/// tens of flags (TXDELAY, 100-500 ms) before a frame. Voice can slice into
/// a few flags in a row (a ~150 Hz pitch flips mark and space every eight
/// bits): four came out of three minutes of recorded 2 m voice, eight
/// never did, so this keeps a margin.
pub const PREAMBLE_FLAGS: u32 = 12;
/// Zero bits in a row (the tone changing every bit, 53 ms) that also make
/// a preamble: some TNCs key up with that instead of flags, and send one
/// flag before the frame. Voice slices into runs of a few tens at most:
/// 48 came out of 7.5 hours of recorded 2 m and 70 cm audio three times,
/// 64 never did.
pub const PREAMBLE_ZEROS: u32 = 64;
/// Share of the input's energy the two tones must hold for a bit to count
/// toward a run of zeros: tones alternating every bit hold about half,
/// voice and hum that happen to slice that way much less.
const TONAL: f32 = 0.5;
/// Raw bits (with stuffing) kept between flags for FCS repair: the
/// longest frame with every sixth bit stuffed.
const MAX_RAW_BITS: usize = (MAX_FRAME + 2) * 8 * 6 / 5;
/// After a preamble, frames failing their FCS are repaired for this
/// long (a frame at 1200 baud is at most ~2.5 s).
const REPAIR_SECS: f64 = 3.0;

/// CRC-16/X.25 (the AX.25 FCS).
pub fn fcs(data: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// One decoded AX.25 frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub dest: String,
    pub source: String,
    /// Digipeaters, with `*` on those that have repeated it.
    pub path: Vec<String>,
    pub control: u8,
    pub pid: Option<u8>,
    pub info: Vec<u8>,
    /// The frame as received, without the FCS (what KISS carries).
    pub raw: Vec<u8>,
}

fn address(b: &[u8]) -> String {
    let call: String = b[..6]
        .iter()
        .map(|&c| (c >> 1) as char)
        .collect::<String>()
        .trim_end()
        .to_string();
    let ssid = (b[6] >> 1) & 0x0f;
    if ssid == 0 {
        call
    } else {
        format!("{call}-{ssid}")
    }
}

impl Frame {
    /// Parse a frame (FCS already checked and removed).
    pub fn parse(raw: &[u8]) -> Option<Frame> {
        let mut n = 0;
        // Addresses: 7 bytes each until one has the end bit.
        loop {
            let a = raw.get(n..n + 7)?;
            n += 7;
            if a[6] & 1 == 1 {
                break;
            }
            if n >= 7 * 10 {
                return None;
            }
        }
        if n < 14 {
            return None;
        }
        let dest = address(&raw[0..7]);
        let source = address(&raw[7..14]);
        let path = raw[14..n]
            .chunks(7)
            .map(|a| {
                let s = address(a);
                if a[6] & 0x80 != 0 { s + "*" } else { s }
            })
            .collect();
        let control = *raw.get(n)?;
        n += 1;
        // I frames and UI frames carry a PID.
        let pid = if control & 1 == 0 || control & 0xef == 0x03 {
            let p = *raw.get(n)?;
            n += 1;
            Some(p)
        } else {
            None
        };
        Some(Frame {
            dest,
            source,
            path,
            control,
            pid,
            info: raw[n..].to_vec(),
            raw: raw.to_vec(),
        })
    }

    /// The usual monitor format: `SRC>DEST,PATH:info`, with bytes outside
    /// printable ASCII shown as `<0xNN>`.
    pub fn tnc2(&self) -> String {
        let mut s = format!("{}>{}", self.source, self.dest);
        for p in &self.path {
            s.push(',');
            s.push_str(p);
        }
        s.push(':');
        for &b in &self.info {
            if (0x20..0x7f).contains(&b) {
                s.push(b as char);
            } else {
                s.push_str(&format!("<0x{b:02x}>"));
            }
        }
        s
    }
}

/// Clock recovery and NRZI for one slicer.
#[derive(Debug, Clone)]
struct BitClock {
    gain: f32,
    /// Where in the bit it is sampled (0..1).
    at: f32,
    /// Bit clock phase (0..1, the bit boundary at 0, sampled at 0.5).
    phase: f32,
    step: f32,
    last_raw: bool,
    last_bit: bool,
}

impl BitClock {
    fn new(gain: f32, at: f32, samples_per_bit: f64) -> Self {
        BitClock {
            gain,
            at,
            phase: 0.0,
            step: (1.0 / samples_per_bit) as f32,
            last_raw: false,
            last_bit: false,
        }
    }

    /// One demodulated sample; returns a bit when one is due.
    fn sample(&mut self, mark: f32, space: f32) -> Option<bool> {
        let raw = mark > self.gain * space;
        let before = self.phase;
        self.phase += self.step;
        if raw != self.last_raw {
            // Pull the clock so transitions land on bit boundaries.
            let mut err = self.phase;
            if err >= 0.5 {
                err -= 1.0;
            }
            self.phase -= PLL_GAIN * err;
            self.last_raw = raw;
        }
        let mut out = None;
        if before < self.at && self.phase >= self.at {
            // NRZI: no change is a 1.
            out = Some(raw == self.last_bit);
            self.last_bit = raw;
        }
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        } else if self.phase < 0.0 {
            self.phase += 1.0;
        }
        out
    }
}

/// Finds flags and preambles in a slicer's bits.
#[derive(Debug, Clone, Default)]
struct Flags {
    sr: u8,
    /// Bits since the last flag, and flags in a row 8 bits apart.
    since_flag: u32,
    flag_run: u32,
    /// Zero bits in a row, counted while the audio is mostly the two tones.
    zero_run: u32,
    /// Set when a run reaches [`PREAMBLE_FLAGS`] or [`PREAMBLE_ZEROS`].
    preamble: bool,
}

impl Flags {
    /// One bit; whether it ends a flag.
    fn bit(&mut self, b: bool, tonal: bool) -> bool {
        self.sr = (self.sr >> 1) | ((b as u8) << 7);
        self.since_flag = self.since_flag.saturating_add(1);
        self.zero_run = if b || !tonal {
            0
        } else {
            self.zero_run.saturating_add(1)
        };
        if self.zero_run == PREAMBLE_ZEROS {
            self.preamble = true;
        }
        if self.sr != 0x7e {
            return false;
        }
        self.flag_run = if self.since_flag == 8 {
            self.flag_run + 1
        } else {
            1
        };
        self.since_flag = 0;
        if self.flag_run == PREAMBLE_FLAGS {
            self.preamble = true;
        }
        true
    }
}

/// Bits, flags and HDLC frames of one slicer.
#[derive(Debug, Clone)]
struct Slicer {
    clock: BitClock,
    flags: Flags,
    ones: u32,
    collecting: bool,
    cur: u8,
    nbits: u32,
    bytes: Vec<u8>,
    /// Every bit since the last flag (stuffing included), for repair;
    /// `None` once it outgrows [`MAX_RAW_BITS`].
    raw: Option<Vec<bool>>,
}

/// What a slicer has between two flags: the frame if it came out whole
/// (byte-aligned, not aborted), and its raw bits.
#[derive(Debug)]
struct Cut {
    bytes: Option<Vec<u8>>,
    raw: Option<Vec<bool>>,
}

impl Slicer {
    fn new(gain: f32, at: f32, samples_per_bit: f64) -> Self {
        Slicer {
            clock: BitClock::new(gain, at, samples_per_bit),
            flags: Flags::default(),
            ones: 0,
            collecting: false,
            cur: 0,
            nbits: 0,
            bytes: Vec::new(),
            raw: Some(Vec::new()),
        }
    }

    /// One demodulated sample; returns a frame (with FCS) when one ends.
    fn sample(&mut self, mark: f32, space: f32, tonal: bool) -> Option<Cut> {
        let bit = self.clock.sample(mark, space)?;
        self.bit(bit, tonal)
    }

    fn bit(&mut self, b: bool, tonal: bool) -> Option<Cut> {
        if let Some(raw) = &mut self.raw {
            raw.push(b);
            if raw.len() > MAX_RAW_BITS + 8 {
                self.raw = None;
            }
        }
        if self.flags.bit(b, tonal) {
            // The flag's first seven bits went into `cur`: a frame that
            // ended on a byte boundary has exactly seven left over.
            let bytes = (self.collecting
                && self.nbits == 7
                && self.bytes.len() >= MIN_FRAME
                && self.bytes.len() <= MAX_FRAME)
                .then(|| std::mem::take(&mut self.bytes));
            // The raw bits up to this flag's eight.
            let raw = self.raw.replace(Vec::new()).and_then(|mut r| {
                r.truncate(r.len().saturating_sub(8));
                (r.len() >= MIN_FRAME * 8).then_some(r)
            });
            let frame = (bytes.is_some() || raw.is_some()).then_some(Cut { bytes, raw });
            self.collecting = true;
            self.bytes.clear();
            self.cur = 0;
            self.nbits = 0;
            self.ones = 0;
            return frame;
        }
        if b {
            self.ones += 1;
            if self.ones >= 7 {
                // Abort, or idle ones between frames.
                self.collecting = false;
            }
        } else {
            let stuffed = self.ones == 5;
            self.ones = 0;
            if stuffed {
                return None;
            }
        }
        if self.collecting {
            self.cur |= (b as u8) << self.nbits;
            self.nbits += 1;
            if self.nbits == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.nbits = 0;
                if self.bytes.len() > MAX_FRAME {
                    self.collecting = false;
                }
            }
        }
        None
    }
}

/// The two tones' levels, over a sliding one-bit window.
#[derive(Debug, Clone)]
struct Tones {
    mark: Tone,
    space: Tone,
    /// The input's energy over the correlators' window.
    power: VecDeque<f32>,
    psum: f32,
    window: usize,
    n: u64,
}

impl Tones {
    fn new(rate: f64) -> Self {
        let len = (rate / BAUD).round() as usize;
        Tones {
            mark: Tone::new(rate, MARK_HZ, len),
            space: Tone::new(rate, SPACE_HZ, len),
            power: VecDeque::with_capacity(len + 1),
            psum: 0.0,
            window: len,
            n: 0,
        }
    }

    /// The levels of mark and space after this sample, and whether the
    /// input is mostly those two tones.
    fn push(&mut self, v: f32) -> (f32, f32, bool) {
        let m = self.mark.push(v);
        let s = self.space.push(v);
        self.power.push_back(v * v);
        self.psum += v * v;
        if self.power.len() > self.window {
            self.psum -= self.power.pop_front().unwrap();
        }
        // A pure tone's magnitude over the window is A L / 2 and its
        // energy A^2 L / 2; alternating tones split that between them.
        let tonal = m * m + s * s > TONAL * self.psum * self.window as f32 / 2.0;
        self.n += 1;
        if self.n % 4096 == 0 {
            self.mark.renormalize();
            self.space.renormalize();
            self.psum = self.power.iter().sum();
        }
        (m, s, tonal)
    }
}

/// Hears the preamble of a packet burst without reading the packet: what
/// the live loop needs to mute it, for less than [`AfskDecoder`] costs. It
/// samples each bit once, which misses a few of the weakest.
#[derive(Debug, Clone)]
pub struct PreambleDetector {
    tones: Tones,
    slicers: Vec<(BitClock, Flags)>,
    /// Counts up when a preamble is heard, as [`AfskDecoder::preambles`].
    pub preambles: u64,
}

impl PreambleDetector {
    pub fn new(rate: f64) -> Self {
        PreambleDetector {
            tones: Tones::new(rate),
            slicers: SPACE_GAINS
                .iter()
                .map(|&g| (BitClock::new(g, 0.5, rate / BAUD), Flags::default()))
                .collect(),
            preambles: 0,
        }
    }

    pub fn push(&mut self, x: &[f32]) {
        for &v in x {
            let (m, s, tonal) = self.tones.push(v);
            let mut preamble = false;
            for (clock, flags) in &mut self.slicers {
                if let Some(b) = clock.sample(m, s) {
                    flags.bit(b, tonal);
                    preamble |= std::mem::take(&mut flags.preamble);
                }
            }
            self.preambles += preamble as u64;
        }
    }
}

/// Tone correlator over a sliding one-bit window.
#[derive(Debug, Clone)]
struct Tone {
    /// Per-sample rotation and the current phasor.
    rot: (f64, f64),
    ph: (f64, f64),
    hist: VecDeque<(f32, f32)>,
    sum: (f32, f32),
    len: usize,
}

impl Tone {
    fn new(rate: f64, f: f64, len: usize) -> Self {
        let w = 2.0 * PI * f / rate;
        Tone {
            rot: (w.cos(), w.sin()),
            ph: (1.0, 0.0),
            hist: VecDeque::with_capacity(len + 1),
            sum: (0.0, 0.0),
            len,
        }
    }

    /// Magnitude of the tone over the last bit.
    fn push(&mut self, x: f32) -> f32 {
        let (c, s) = self.ph;
        self.ph = (
            c * self.rot.0 - s * self.rot.1,
            c * self.rot.1 + s * self.rot.0,
        );
        let p = (x * c as f32, x * s as f32);
        self.sum.0 += p.0;
        self.sum.1 += p.1;
        self.hist.push_back(p);
        if self.hist.len() > self.len {
            let o = self.hist.pop_front().unwrap();
            self.sum.0 -= o.0;
            self.sum.1 -= o.1;
        }
        (self.sum.0 * self.sum.0 + self.sum.1 * self.sum.1).sqrt()
    }

    /// Keep the phasor on the unit circle and the sums from drifting.
    fn renormalize(&mut self) {
        let m = (self.ph.0 * self.ph.0 + self.ph.1 * self.ph.1).sqrt();
        self.ph = (self.ph.0 / m, self.ph.1 / m);
        self.sum = self
            .hist
            .iter()
            .fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    }
}

/// Raw bits between two flags as bytes (stuffed bits dropped): `None` if
/// they abort (seven ones), don't end on a byte, or are not a frame's
/// length.
fn destuff(raw: &[bool]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() / 8);
    let (mut cur, mut nbits, mut ones) = (0u8, 0, 0);
    for &b in raw {
        if b {
            ones += 1;
            if ones >= 7 {
                return None;
            }
        } else {
            let stuffed = ones == 5;
            ones = 0;
            if stuffed {
                continue;
            }
        }
        cur |= (b as u8) << nbits;
        nbits += 1;
        if nbits == 8 {
            out.push(cur);
            cur = 0;
            nbits = 0;
        }
    }
    (nbits == 0 && (MIN_FRAME..=MAX_FRAME).contains(&out.len())).then_some(out)
}

/// The CRC register after a good frame and its FCS have both gone
/// through it (CRC-16/X.25's residue).
const FCS_RESIDUE: u16 = 0xf0b8;

/// One bit through the FCS register (LSB first, as sent).
fn crc_bit(reg: u16, b: bool) -> u16 {
    if (reg ^ b as u16) & 1 != 0 {
        (reg >> 1) ^ 0x8408
    } else {
        reg >> 1
    }
}

/// Destuffing state before a raw bit: ones in a row, data bits out so
/// far, and the FCS register over them.
#[derive(Debug, Clone, Copy)]
struct Destuff {
    ones: u8,
    out: u32,
    reg: u16,
}

impl Destuff {
    const START: Destuff = Destuff {
        ones: 0,
        out: 0,
        reg: 0xffff,
    };

    /// Takes one raw bit; false on an abort (seven ones).
    fn bit(&mut self, b: bool) -> bool {
        if b {
            self.ones += 1;
            if self.ones >= 7 {
                return false;
            }
        } else {
            let stuffed = self.ones == 5;
            self.ones = 0;
            if stuffed {
                return true;
            }
        }
        self.reg = crc_bit(self.reg, b);
        self.out += 1;
        true
    }

    /// Whether the bits taken make a frame with a good FCS.
    fn good(&self) -> bool {
        self.out % 8 == 0
            && (MIN_FRAME..=MAX_FRAME).contains(&(self.out as usize / 8))
            && self.reg == FCS_RESIDUE
    }
}

/// The frame (with FCS) that flipping one raw bit, or two neighbouring
/// ones, between two flags makes good, if exactly one flip does.
///
/// Most flips leave the bit stuffing as it was: then each data bit's
/// effect on the FCS register is fixed, and a flip is checked in O(1).
/// Flips near a run of five ones (which may add or drop a stuffed bit) are
/// destuffed again from just before them. A max-length frame takes well
/// under a millisecond.
fn fix_bits(raw: &[bool]) -> Option<Vec<u8>> {
    let n = raw.len();
    // State before each raw bit, and where the bits abort, if they do.
    let mut at = Vec::with_capacity(n + 1);
    let mut st = Destuff::START;
    let mut abort = None;
    for (k, &b) in raw.iter().enumerate() {
        at.push(st);
        if abort.is_none() && !st.bit(b) {
            abort = Some(k);
        }
    }
    at.push(st);
    // Flipping data bit o changes the final register by T^(len-1-o)
    // applied to 0x8408 (T: one zero bit through the register).
    let len = st.out as usize;
    let mut effect = vec![0u16; len];
    let mut e = 0x8408u16;
    for o in (0..len).rev() {
        effect[o] = e;
        e = if e & 1 != 0 {
            (e >> 1) ^ 0x8408
        } else {
            e >> 1
        };
    }
    let whole = abort.is_none() && st.out % 8 == 0 && (MIN_FRAME..=MAX_FRAME).contains(&(len / 8));
    let long_run = |bits: &[bool]| {
        let mut run = 0;
        bits.iter().any(|&b| {
            run = if b { run + 1 } else { 0 };
            run >= 5
        })
    };
    let mut found: Option<(usize, usize)> = None;
    let mut window = Vec::with_capacity(16);
    for i in 0..n {
        for j in [i, i + 1] {
            if j >= n {
                continue;
            }
            // An abort before the flips stays.
            if abort.is_some_and(|a| a < i) {
                continue;
            }
            let lo = i.saturating_sub(6);
            let hi = (j + 7).min(n);
            window.clear();
            window.extend_from_slice(&raw[lo..hi]);
            let before = long_run(&window);
            window[i - lo] = !window[i - lo];
            if j != i {
                window[j - lo] = !window[j - lo];
            }
            let good = if !before && !long_run(&window) {
                // Same stuffing: the flipped bits are data bits.
                whole && {
                    let mut reg = st.reg ^ effect[at[i].out as usize];
                    if j != i {
                        reg ^= effect[at[j].out as usize];
                    }
                    reg == FCS_RESIDUE
                }
            } else {
                let mut d = at[lo];
                let flipped = |k: usize| raw[k] ^ (k == i || k == j);
                (lo..n).all(|k| d.bit(flipped(k))) && d.good()
            };
            if good {
                if found.is_some() {
                    return None;
                }
                found = Some((i, j));
            }
        }
    }
    let (i, j) = found?;
    let mut bits = raw.to_vec();
    bits[i] = !bits[i];
    if j != i {
        bits[j] = !bits[j];
    }
    destuff(&bits)
}

/// Whether a frame (FCS removed) looks sent rather than made by noise or
/// by "repairing" a frame with more than one error: two to ten addresses,
/// each up to six callsign characters (A-Z, 0-9) padded with spaces and an
/// SSID byte, then a control field that fits the rest (an information
/// field only on I, UI and the few U frames that carry one) and a known
/// PID.
fn plausible(raw: &[u8]) -> bool {
    let mut n = 0;
    loop {
        let Some(a) = raw.get(n..n + 7) else {
            return false;
        };
        n += 7;
        let mut padded = false;
        for (k, &c) in a[..6].iter().enumerate() {
            if c & 1 != 0 {
                return false;
            }
            match c >> 1 {
                b' ' if k > 0 => padded = true,
                b'A'..=b'Z' | b'0'..=b'9' if !padded => {}
                _ => return false,
            }
        }
        if a[6] & 1 == 1 {
            break;
        }
        if n >= 7 * 10 {
            return false;
        }
    }
    if n < 14 {
        return false;
    }
    let Some(&control) = raw.get(n) else {
        return false;
    };
    let rest = &raw[n + 1..];
    let pid = |rest: &[u8]| {
        rest.first().is_some_and(|&p| {
            matches!(
                p,
                0x01 | 0x06 | 0x07 | 0x08 | 0xc3 | 0xc4 | 0xca..=0xcf | 0xf0
            ) || matches!(p & 0x30, 0x10 | 0x20)
        })
    };
    if control & 1 == 0 {
        // I frame.
        pid(rest)
    } else if control & 3 == 1 {
        // S frame: nothing after the control field.
        rest.is_empty()
    } else {
        match control & 0xef {
            0x03 => pid(rest),                            // UI
            0x87 | 0xaf | 0xe3 => true,                   // FRMR, XID, TEST
            0x2f | 0x43 | 0x0f | 0x63 => rest.is_empty(), // SABM, DISC, DM, UA
            0x6f => rest.is_empty(),                      // SABME
            _ => false,
        }
    }
}

/// A decoded frame and the sample (at the decoder's rate) where it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub frame: Frame,
    pub at_sample: u64,
}

/// AFSK1200 demodulator and AX.25 deframer, fed discriminator output
/// (no de-emphasis) at any rate of at least ~8 kHz.
#[derive(Debug, Clone)]
pub struct AfskDecoder {
    tones: Tones,
    slicers: Vec<Slicer>,
    n: u64,
    /// Recent frames, to drop the same frame from other slicers.
    recent: VecDeque<(u64, Vec<u8>)>,
    dedup_samples: u64,
    out: Vec<Decoded>,
    /// Frames that failed the FCS (for stats).
    pub bad_fcs: u64,
    /// Of those, frames made good by flipping one or two bits.
    pub repaired: u64,
    /// Counts up when a preamble is heard ([`PREAMBLE_FLAGS`] flags or
    /// [`PREAMBLE_ZEROS`] zeros in a row, on any slicer): a packet on the
    /// air, whether or not its frame decodes.
    pub preambles: u64,
    /// Sample of the last preamble, and how long after it frames are
    /// repaired.
    last_preamble: Option<u64>,
    repair_samples: u64,
    /// Raw bits of the last frame repair was tried on: slicers often cut
    /// the same bits.
    tried: Vec<bool>,
    bit_samples: u64,
}

impl AfskDecoder {
    pub fn new(rate: f64) -> Self {
        let spb = rate / BAUD;
        AfskDecoder {
            tones: Tones::new(rate),
            slicers: SAMPLE_AT
                .iter()
                .flat_map(|&a| SPACE_GAINS.iter().map(move |&g| Slicer::new(g, a, spb)))
                .collect(),
            n: 0,
            recent: VecDeque::new(),
            dedup_samples: rate as u64,
            out: Vec::new(),
            bad_fcs: 0,
            repaired: 0,
            preambles: 0,
            last_preamble: None,
            repair_samples: (REPAIR_SECS * rate) as u64,
            tried: Vec::new(),
            bit_samples: spb.ceil() as u64,
        }
    }

    pub fn push(&mut self, x: &[f32]) {
        for &v in x {
            let (m, s, tonal) = self.tones.push(v);
            self.n += 1;
            let mut preamble = false;
            for k in 0..self.slicers.len() {
                if let Some(cut) = self.slicers[k].sample(m, s, tonal) {
                    self.frame(cut);
                }
                preamble |= std::mem::take(&mut self.slicers[k].flags.preamble);
            }
            // Slicers at different weights hear the same preamble.
            if preamble {
                self.preambles += 1;
                self.last_preamble = Some(self.n);
            }
        }
    }

    fn frame(&mut self, cut: Cut) {
        let good = |b: &Vec<u8>| {
            let n = b.len();
            fcs(&b[..n - 2]) == u16::from_le_bytes([b[n - 2], b[n - 1]])
        };
        let bytes = match cut.bytes {
            Some(b) if good(&b) => b,
            whole => {
                if whole.is_some() {
                    self.bad_fcs += 1;
                }
                match cut.raw.and_then(|raw| self.repair(raw)) {
                    Some(b) => {
                        self.repaired += 1;
                        b
                    }
                    None => return,
                }
            }
        };
        let n = bytes.len();
        let body = &bytes[..n - 2];
        while self
            .recent
            .front()
            .is_some_and(|(t, _)| self.n - t > self.dedup_samples)
        {
            self.recent.pop_front();
        }
        if self.recent.iter().any(|(_, b)| b == body) {
            return;
        }
        self.recent.push_back((self.n, body.to_vec()));
        if let Some(frame) = Frame::parse(body) {
            self.out.push(Decoded {
                frame,
                at_sample: self.n,
            });
        }
    }

    /// A frame that failed its FCS, made good by flipping one bit or two
    /// neighbouring ones in its raw bits, as Direwolf's FIX_BITS does. On
    /// a weak signal a frame mostly loses one bit time, and NRZI turns
    /// that into two neighbouring bits; flipping in the raw (stuffed) bits
    /// also mends errors that add or drop a stuffed bit.
    ///
    /// A frame has twice as many such flips as bits, each with a 1 in
    /// 65536 chance of passing a random FCS, so exactly one flip may pass,
    /// and the frame it makes must have well-formed addresses, which noise
    /// almost never has. Only tried within [`REPAIR_SECS`] of a preamble
    /// (a packet on the air, not voice or noise), once per distinct cut:
    /// the cost is a destuffing and an FCS per flip.
    fn repair(&mut self, raw: Vec<bool>) -> Option<Vec<u8>> {
        let recent = self
            .last_preamble
            .is_some_and(|t| self.n - t <= self.repair_samples);
        // Another slicer has just decoded this frame.
        let decoded = self
            .recent
            .back()
            .is_some_and(|(t, _)| self.n - t <= self.bit_samples * 8);
        if !recent || decoded || raw.len() > MAX_RAW_BITS || raw == self.tried {
            return None;
        }
        let found = fix_bits(&raw);
        self.tried = raw;
        found.filter(|b| plausible(&b[..b.len() - 2]))
    }

    /// Frames decoded since the last call.
    pub fn take(&mut self) -> Vec<Decoded> {
        std::mem::take(&mut self.out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn addr(call: &str, ssid: u8, last: bool, h: bool) -> Vec<u8> {
        let mut v: Vec<u8> = format!("{call:<6}").bytes().map(|c| c << 1).collect();
        v.push(0x60 | (ssid << 1) | last as u8 | if h { 0x80 } else { 0 });
        v
    }

    /// A UI frame (no FCS).
    pub(crate) fn ui_frame(
        src: &str,
        dst: &str,
        path: &[(&str, u8, bool)],
        info: &[u8],
    ) -> Vec<u8> {
        let mut f = addr(dst, 0, false, false);
        f.extend(addr(src, 9, path.is_empty(), false));
        for (i, &(c, s, h)) in path.iter().enumerate() {
            f.extend(addr(c, s, i + 1 == path.len(), h));
        }
        f.extend([0x03, 0xf0]);
        f.extend_from_slice(info);
        f
    }

    /// The frame as AFSK audio at `rate`: flags, stuffed bits with FCS,
    /// NRZI, phase-continuous tones of amplitude `mark_amp` / `space_amp`.
    pub(crate) fn afsk_audio(frame: &[u8], rate: f64, mark_amp: f32, space_amp: f32) -> Vec<f32> {
        let mut bits = Vec::new();
        for _ in 0..25 {
            flag(&mut bits);
        }
        frame_bits(frame, &mut bits);
        tones(&bits, rate, mark_amp, space_amp, None)
    }

    fn flag(bits: &mut Vec<bool>) {
        (0..8).for_each(|i| bits.push((0x7e >> i) & 1 == 1));
    }

    /// One flag, the frame's stuffed bits with its FCS, and three flags.
    fn frame_bits(frame: &[u8], bits: &mut Vec<bool>) {
        flag(bits);
        let mut data = frame.to_vec();
        data.extend(fcs(frame).to_le_bytes());
        let mut ones = 0;
        for b in data {
            for i in 0..8 {
                let bit = (b >> i) & 1 == 1;
                bits.push(bit);
                if bit {
                    ones += 1;
                    if ones == 5 {
                        bits.push(false);
                        ones = 0;
                    }
                } else {
                    ones = 0;
                }
            }
        }
        for _ in 0..3 {
            flag(bits);
        }
    }

    /// NRZI bits as phase-continuous tones. `wrong`: the bit time sent in
    /// the other tone (one mis-sliced bit time).
    fn tones(
        bits: &[bool],
        rate: f64,
        mark_amp: f32,
        space_amp: f32,
        wrong: Option<usize>,
    ) -> Vec<f32> {
        let mut tone = true; // mark
        let mut out = Vec::new();
        let mut ph = 0.0f64;
        let spb = rate / BAUD;
        for (k, &b) in bits.iter().enumerate() {
            if !b {
                tone = !tone;
            }
            let t = tone ^ (wrong == Some(k));
            let end = ((k + 1) as f64 * spb).round() as usize;
            while out.len() < end {
                let f = if t { MARK_HZ } else { SPACE_HZ };
                ph += 2.0 * PI * f / rate;
                let a = if t { mark_amp } else { space_amp };
                out.push(a * ph.sin() as f32);
            }
        }
        out
    }

    #[test]
    fn fcs_check_value() {
        assert_eq!(fcs(b"123456789"), 0x906e);
    }

    #[test]
    fn decodes_a_frame_with_tilt_and_noise() {
        let rate = 31250.0;
        let f = ui_frame(
            "KF7HVM",
            "APRS",
            &[("WIDE1", 1, true), ("WIDE2", 1, false)],
            b"!4559.61N/12302.48W-Test \xb0 packet",
        );
        for (ma, sa) in [(0.6f32, 0.6f32), (0.3, 0.9), (0.9, 0.3)] {
            let mut x = vec![0.0f32; 3000];
            x.extend(afsk_audio(&f, rate, ma, sa));
            x.extend(vec![0.0f32; 3000]);
            let mut seed = 3u32;
            for v in &mut x {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                *v += ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.4;
            }
            let mut d = AfskDecoder::new(rate);
            for c in x.chunks(500) {
                d.push(c);
            }
            let got = d.take();
            assert_eq!(got.len(), 1, "tilt {ma}/{sa}: {got:?}");
            assert!(d.preambles > 0, "tilt {ma}/{sa}");
            let fr = &got[0].frame;
            assert_eq!(
                fr.tnc2(),
                "KF7HVM-9>APRS,WIDE1-1*,WIDE2-1:!4559.61N/12302.48W-Test <0xb0> packet"
            );
            assert_eq!(fr.raw, f);
        }
    }

    #[test]
    fn rejects_corruption() {
        let rate = 31250.0;
        let f = ui_frame("N0CALL", "APRS", &[], b">status");
        // Silence a few bits in the middle of the frame: a bit time or two
        // is mended (to the frame sent), a dozen are not.
        for (bits, mended) in [(2.5, true), (12.0, false)] {
            let mut x = afsk_audio(&f, rate, 0.5, 0.5);
            let mid = x.len() * 2 / 3;
            let n = (bits * rate / BAUD) as usize;
            for v in &mut x[mid..mid + n] {
                *v = 0.0;
            }
            let mut d = AfskDecoder::new(rate);
            d.push(&x);
            let got = d.take();
            if mended {
                assert_eq!(got.len(), 1, "{bits} bits");
                assert_eq!(got[0].frame.raw, f);
            } else {
                assert!(got.is_empty(), "{bits} bits: {got:?}");
            }
            // Still a packet on the air.
            assert!(d.preambles > 0);
        }
    }

    #[test]
    fn no_preamble_in_noise_or_tones() {
        let rate = 31250.0;
        let mut seed = 7u32;
        let noise: Vec<f32> = (0..(rate as usize * 20))
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        let mut d = AfskDecoder::new(rate);
        d.push(&noise);
        assert_eq!(d.preambles, 0, "noise");
        // Steady mark or space, and the two alternating at a 150 Hz pitch
        // whose period isn't on the bit clock.
        for f in [MARK_HZ, SPACE_HZ, 0.0] {
            let x: Vec<f32> = (0..(rate as usize * 5))
                .map(|i| {
                    let t = i as f64 / rate;
                    let f = if f > 0.0 {
                        f
                    } else if (t * 150.0) % 1.0 < 0.5 {
                        MARK_HZ
                    } else {
                        SPACE_HZ
                    };
                    (0.5 * (2.0 * PI * f * t).sin()) as f32
                })
                .collect();
            let mut d = AfskDecoder::new(rate);
            d.push(&x);
            assert_eq!(d.preambles, 0, "{f} Hz");
        }
    }

    /// At least eight in ten of the bursts the full decoder hears, down to where it
    /// hears none.
    #[test]
    fn the_preamble_detector_hears_what_the_decoder_hears() {
        let rate = 25000.0;
        let f = ui_frame("KF7HVM", "APRS", &[], b">a status report");
        let mut seed = 5u32;
        for zeros in [false, true] {
            for (ma, sa) in [(0.6f32, 0.6f32), (0.4, 0.8), (0.8, 0.4)] {
                let (mut full, mut light) = (0, 0);
                for level in 0..60 {
                    let mut x = if zeros {
                        tones(&zeros_preamble(&f), rate, ma, sa, None)
                    } else {
                        afsk_audio(&f, rate, ma, sa)
                    };
                    let n = noise(&mut seed, x.len(), 0.5 + level as f32 * 0.05);
                    x.iter_mut().zip(n).for_each(|(v, n)| *v += n);
                    let mut d = AfskDecoder::new(rate);
                    let mut p = PreambleDetector::new(rate);
                    d.push(&x);
                    p.push(&x);
                    full += (d.preambles > 0) as usize;
                    light += (p.preambles > 0) as usize;
                }
                assert!(full >= 5, "{full}");
                assert!(light * 10 >= full * 8, "{light} of {full}");
            }
        }
    }

    fn noise(seed: &mut u32, n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                ((*seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * amp
            })
            .collect()
    }

    /// Some TNCs key up with the tone changing every bit (zeros) and send
    /// a single flag before the frame.
    fn zeros_preamble(frame: &[u8]) -> Vec<bool> {
        let mut bits = vec![false; 250];
        frame_bits(frame, &mut bits);
        bits
    }

    #[test]
    fn alternating_tone_preamble_is_a_preamble() {
        let rate = 25000.0;
        let f = ui_frame(
            "KB7AK",
            "WL2KUS",
            &[],
            b"Clark County ARES - Orchards Beacon",
        );
        let x = tones(&zeros_preamble(&f), rate, 0.6, 0.4, None);
        let mut d = AfskDecoder::new(rate);
        // Muting starts from the preamble, well before the frame ends.
        d.push(&x[..(0.15 * rate) as usize]);
        assert!(d.preambles > 0);
        d.push(&x[(0.15 * rate) as usize..]);
        let got = d.take();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].frame.raw, f);
    }

    #[test]
    fn repairs_one_mis_sliced_bit_time() {
        let rate = 25000.0;
        let f = ui_frame(
            "KB7AK",
            "WL2KUS",
            &[],
            b"Clark County ARES - Orchards Beacon",
        );
        let bits = zeros_preamble(&f);
        // Bit times well inside the frame, in the addresses and the info.
        for wrong in [250 + 30, 250 + 200, 250 + 333] {
            let x = tones(&bits, rate, 0.6, 0.4, Some(wrong));
            let mut d = AfskDecoder::new(rate);
            d.push(&x);
            let got = d.take();
            assert_eq!(got.len(), 1, "bit {wrong}");
            assert_eq!(got[0].frame.raw, f, "bit {wrong}");
            assert!(d.repaired > 0, "bit {wrong}");
        }
        // Without a preamble nothing is repaired.
        let mut bits = Vec::new();
        frame_bits(&f, &mut bits);
        let x = tones(&bits, rate, 0.6, 0.4, Some(200));
        let mut d = AfskDecoder::new(rate);
        d.push(&x);
        assert!(d.take().is_empty());
        assert_eq!(d.repaired, 0);
    }

    #[test]
    fn noise_after_a_preamble_makes_no_frames() {
        // A preamble arms repair; the noise and voice-band tones after it
        // must still not come out as frames.
        let rate = 25000.0;
        let mut seed = 11u32;
        let mut d = AfskDecoder::new(rate);
        let mut bits = vec![false; 250];
        flag(&mut bits);
        for _ in 0..20 {
            d.push(&tones(&bits, rate, 0.5, 0.5, None));
            d.push(&noise(&mut seed, (2.5 * rate) as usize, 1.0));
        }
        assert!(d.preambles >= 20);
        assert!(d.take().is_empty());
        assert_eq!(d.repaired, 0);
    }

    fn stuffed(frame: &[u8]) -> Vec<bool> {
        let mut bits = Vec::new();
        frame_bits(frame, &mut bits);
        // Drop the flags around it.
        bits[8..bits.len() - 24].to_vec()
    }

    /// Every flip tried the slow way.
    fn fix_bits_slowly(raw: &[bool]) -> Option<Vec<u8>> {
        let good = |b: &Vec<u8>| {
            let n = b.len();
            fcs(&b[..n - 2]) == u16::from_le_bytes([b[n - 2], b[n - 1]])
        };
        let mut found = None;
        for i in 0..raw.len() {
            for j in [i, i + 1] {
                if j >= raw.len() {
                    continue;
                }
                let mut bits = raw.to_vec();
                bits[i] = !bits[i];
                if j != i {
                    bits[j] = !bits[j];
                }
                if let Some(b) = destuff(&bits).filter(good) {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(b);
                }
            }
        }
        found
    }

    #[test]
    fn fix_bits_matches_trying_every_flip() {
        let mut seed = 1u32;
        let mut rnd = |m: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 8) % m
        };
        let mut mended = 0;
        for t in 0..300 {
            // Long runs of ones (stuffing) in some frames.
            let info: Vec<u8> = (0..5 + rnd(60))
                .map(|_| {
                    if t % 3 == 0 {
                        0xff ^ (1 << rnd(8)) as u8
                    } else {
                        rnd(256) as u8
                    }
                })
                .collect();
            let f = ui_frame("KB7AK", "WL2KUS", &[("WIDE2", 1, false)], &info);
            let mut with_fcs = f.clone();
            with_fcs.extend(fcs(&f).to_le_bytes());
            let mut raw = stuffed(&f);
            assert_eq!(destuff(&raw), Some(with_fcs.clone()));
            let i = rnd(raw.len() as u32) as usize;
            raw[i] = !raw[i];
            if t % 2 == 0 && i + 1 < raw.len() {
                raw[i + 1] = !raw[i + 1];
            }
            let fast = fix_bits(&raw);
            assert_eq!(fast, fix_bits_slowly(&raw), "frame {t}, bit {i}");
            if fast == Some(with_fcs) {
                mended += 1;
            }
        }
        assert!(mended > 250, "{mended} of 300 mended");
    }

    #[test]
    fn repair_needs_a_good_looking_frame() {
        // Garbage cut between flags, repaired or not, is no frame.
        let mut seed = 9u32;
        let mut tried = 0;
        for _ in 0..2000 {
            let raw: Vec<bool> = (0..200 + (seed % 600) as usize)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    seed >> 31 == 1
                })
                .collect();
            if let Some(b) = fix_bits(&raw) {
                tried += 1;
                assert!(!plausible(&b[..b.len() - 2]), "{b:02x?}");
            }
        }
        // Some garbage does pass the FCS after a flip; the address check
        // is what keeps it out.
        assert!(tried < 100, "{tried}");
    }
}
