//! CW (Morse) decoding of recorded audio, to tag recordings with the text
//! keyed in them: repeater IDs, beacons, and slow hand-sent CW on FM.
//!
//! Machine-sent IDs are a steady tone (usually 400 to 1200 Hz) keyed at
//! 15 to 25 WPM with textbook timing, often over a carrier that is
//! otherwise quiet, so the decoder is built around them:
//!
//! 1. [`CwDecoder::push`] takes a 16 ms Hann-windowed spectrum every 4 ms
//!    and keeps the window's power and the tone power in each 31 Hz bin
//!    from [`CwDecoder::LOW_HZ`] to [`CwDecoder::HIGH_HZ`], a byte each
//!    (half-dB steps). That is 56 bytes per 4 ms at 8 kHz, about 14 kB per
//!    second of audio.
//! 2. [`CwDecoder::decode`] picks the bins that most often hold a tone and
//!    turns each into on/off keying two ways: by the bin's share of the
//!    power (a clean ID over a quiet carrier), and by its level (an ID
//!    under someone talking, who takes most of the power but doesn't key
//!    the tone). It fits the dot length (one unit; dashes and letter gaps
//!    are three, word gaps seven) to the marks and spaces and reads the
//!    Morse.
//! 3. The text is kept only if it looks like Morse: enough characters,
//!    few unknown patterns, and marks close to one or three units. Words
//!    whose timing is off (blips in voice next to the ID) are left out,
//!    as are marks cut by the recording's start or end. Voice, noise,
//!    squelch tails and single courtesy beeps don't pass.
//!
//! Recordings longer than [`CwDecoder::BLOCK_SECS`] are decoded a block at
//! a time, so memory stays bounded; a character straddling two blocks can
//! be lost.

use crate::Complex32;
use rustfft::{Fft, FftPlanner};
use std::f64::consts::PI;
use std::sync::Arc;

/// Morse patterns (`.` dit, `-` dah) and what they read as. Prosigns AR,
/// BT and SK read as `+`, `=` and `<SK>`.
pub const TABLE: &[(&str, &str)] = &[
    (".-", "A"),
    ("-...", "B"),
    ("-.-.", "C"),
    ("-..", "D"),
    (".", "E"),
    ("..-.", "F"),
    ("--.", "G"),
    ("....", "H"),
    ("..", "I"),
    (".---", "J"),
    ("-.-", "K"),
    (".-..", "L"),
    ("--", "M"),
    ("-.", "N"),
    ("---", "O"),
    (".--.", "P"),
    ("--.-", "Q"),
    (".-.", "R"),
    ("...", "S"),
    ("-", "T"),
    ("..-", "U"),
    ("...-", "V"),
    (".--", "W"),
    ("-..-", "X"),
    ("-.--", "Y"),
    ("--..", "Z"),
    ("-----", "0"),
    (".----", "1"),
    ("..---", "2"),
    ("...--", "3"),
    ("....-", "4"),
    (".....", "5"),
    ("-....", "6"),
    ("--...", "7"),
    ("---..", "8"),
    ("----.", "9"),
    ("-..-.", "/"),
    ("..--..", "?"),
    (".-.-.-", "."),
    ("--..--", ","),
    ("-....-", "-"),
    ("-...-", "="),
    (".-.-.", "+"),
    ("...-.-", "<SK>"),
];

/// The text for a pattern of dits and dahs.
pub fn lookup(pattern: &str) -> Option<&'static str> {
    TABLE.iter().find(|(p, _)| *p == pattern).map(|(_, t)| *t)
}

/// The pattern for a character (any case).
pub fn pattern(c: char) -> Option<&'static str> {
    let c = c.to_ascii_uppercase();
    TABLE
        .iter()
        .find(|(_, t)| t.len() == 1 && t.starts_with(c))
        .map(|(p, _)| *p)
}

/// What a recording's CW said.
#[derive(Debug, Clone, PartialEq)]
pub struct Cw {
    /// The text, words split by a space: `DE W7ABC/R`.
    pub text: String,
    /// Speed (PARIS words per minute: one dot is 1.2 / WPM seconds).
    pub wpm: f64,
    /// The keyed tone's pitch.
    pub tone_hz: f64,
}

/// Streaming CW decoder; push audio in any chunk sizes, then
/// [`CwDecoder::decode`].
pub struct CwDecoder {
    rate: f64,
    win: usize,
    hop: usize,
    nfft: usize,
    window: Vec<f32>,
    /// Turns a bin's |X|² into the power (mean square) of a tone centred
    /// on it.
    tone_scale: f64,
    /// Turns the windowed energy into the window's mean square.
    power_scale: f64,
    lo_bin: usize,
    bins: usize,
    fft: Arc<dyn Fft<f32>>,
    spectrum: Vec<Complex32>,
    scratch: Vec<Complex32>,
    /// Samples not yet analysed; the front is the next window's start.
    buf: Vec<f32>,
    /// Per frame, the window's power then each bin's tone power, as
    /// [`level`] codes (0 for silence).
    frames: Vec<u8>,
    /// Results of blocks already decoded and dropped.
    done: Vec<Cw>,
}

/// A power as a byte: half-dB steps from -100 dB (0 is that or less).
fn level(power: f64) -> u8 {
    ((10.0 * power.max(1e-12).log10() + 100.0) * 2.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Frame-level keying, for [`CwDecoder::decode`]'s steps.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Run {
    on: bool,
    len: f64,
}

impl CwDecoder {
    /// Spectrum window: 62 Hz wide bins, short enough for 40 WPM dots.
    pub const WINDOW_SECS: f64 = 0.016;
    /// Frame step.
    pub const HOP_SECS: f64 = 0.004;
    /// Pitches searched for the keyed tone.
    pub const LOW_HZ: f64 = 300.0;
    pub const HIGH_HZ: f64 = 2000.0;
    /// Least power (mean square) that isn't silence: -60 dBFS. The
    /// recorder's AGC aims for about -20 dBFS.
    pub const MIN_POWER: f64 = 1e-6;
    /// A frame may hold the keyed tone when one bin has this share of its
    /// power (a tone under voice can have as little).
    pub const TONE_SHARE: f64 = 0.3;
    /// Bins (most often a tone first) tried as the keyed pitch.
    pub const CANDIDATES: usize = 3;
    /// Least tone time for a candidate pitch.
    pub const MIN_TONE_SECS: f64 = 0.25;
    /// Dot lengths searched: 40 WPM down to 5 WPM.
    pub const MIN_DOT_SECS: f64 = 0.030;
    pub const MAX_DOT_SECS: f64 = 0.240;
    /// Largest mean timing error, as a share of each mark's length, of
    /// text that is kept.
    pub const MAX_FIT_ERROR: f64 = 0.2;
    /// Largest mean timing error of one word's marks; a worse word is
    /// blips in voice or noise next to the CW, and is left out.
    pub const MAX_WORD_ERROR: f64 = 0.25;
    /// A mark at the very start or end of the recording shorter than this
    /// is a cut-off sliver, not a dit.
    pub const EDGE_SECS: f64 = 0.025;
    /// Least mean dits and dahs per character. Blips in voice or noise
    /// read as the shortest letters (E, T, I, A, N, M); callsigns average
    /// three or more.
    pub const MIN_ELEMENTS_PER_CHAR: f64 = 2.5;
    /// Least characters (letters, digits, signs) in text that is kept.
    pub const MIN_CHARS: usize = 3;
    /// Most unknown patterns, as a share of characters.
    pub const MAX_UNKNOWN: f64 = 0.2;
    /// Audio analysed before a block is decoded and dropped.
    pub const BLOCK_SECS: f64 = 120.0;

    pub fn new(rate: f64) -> Self {
        assert!(
            rate >= 2.0 * Self::HIGH_HZ,
            "CW needs audio at {} Hz or more",
            2.0 * Self::HIGH_HZ
        );
        let win = (rate * Self::WINDOW_SECS).round() as usize;
        let hop = (rate * Self::HOP_SECS).round().max(1.0) as usize;
        let nfft = (win.next_power_of_two() * 2).max(64);
        let window: Vec<f32> = (0..win)
            .map(|i| (0.5 - 0.5 * (2.0 * PI * (i as f64 + 0.5) / win as f64).cos()) as f32)
            .collect();
        let sum: f64 = window.iter().map(|&w| w as f64).sum();
        let sum2: f64 = window.iter().map(|&w| w as f64 * w as f64).sum();
        let bin_hz = rate / nfft as f64;
        let lo_bin = (Self::LOW_HZ / bin_hz).floor() as usize;
        let hi_bin = (Self::HIGH_HZ / bin_hz).ceil() as usize;
        let fft = FftPlanner::new().plan_fft_forward(nfft);
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        CwDecoder {
            rate,
            win,
            hop,
            nfft,
            window,
            // A tone of amplitude A has |X| = A Σw / 2 and power A² / 2.
            tone_scale: 2.0 / (sum * sum),
            power_scale: 1.0 / sum2,
            lo_bin,
            bins: hi_bin - lo_bin + 1,
            fft,
            spectrum: vec![Complex32::default(); nfft],
            scratch,
            buf: Vec::with_capacity(win * 2),
            frames: Vec::new(),
            done: Vec::new(),
        }
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// Feed audio (muted spans as silence, so timing holds).
    pub fn push(&mut self, audio: &[f32]) {
        let mut rest = audio;
        while !rest.is_empty() {
            let take = (self.win - self.buf.len().min(self.win)).min(rest.len());
            self.buf.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.buf.len() >= self.win {
                self.analyse();
                self.buf.drain(..self.hop);
                if self.frame_count() as f64 * self.hop_secs() >= Self::BLOCK_SECS {
                    if let Some(cw) = self.decode_block() {
                        self.done.push(cw);
                    }
                    self.frames.clear();
                }
            }
        }
    }

    fn hop_secs(&self) -> f64 {
        self.hop as f64 / self.rate
    }

    fn stride(&self) -> usize {
        self.bins + 1
    }

    fn frame_count(&self) -> usize {
        self.frames.len() / self.stride()
    }

    fn bin_hz(&self, bin: usize) -> f64 {
        (self.lo_bin + bin) as f64 * self.rate / self.nfft as f64
    }

    /// One frame's levels, from the window at the front of `buf`.
    fn analyse(&mut self) {
        let mut energy = 0.0f64;
        for (i, s) in self.spectrum.iter_mut().enumerate() {
            let v = if i < self.win {
                self.buf[i] * self.window[i]
            } else {
                0.0
            };
            energy += v as f64 * v as f64;
            *s = Complex32::new(v, 0.0);
        }
        let power = energy * self.power_scale;
        if power < Self::MIN_POWER {
            self.frames.extend(std::iter::repeat_n(0, self.stride()));
            return;
        }
        self.fft
            .process_with_scratch(&mut self.spectrum, &mut self.scratch);
        self.frames.push(level(power));
        for b in 0..self.bins {
            let tone = self.spectrum[self.lo_bin + b].norm_sqr() as f64 * self.tone_scale;
            self.frames.push(level(tone));
        }
    }

    /// Each bin's share of the window's power in frame `t`, as
    /// [`Self::share_of`] reads it.
    fn frame(&self, t: usize) -> &[u8] {
        &self.frames[t * self.stride()..(t + 1) * self.stride()]
    }

    /// Bin `b`'s share of the power of `frame` (1.0 for a clean tone on
    /// the bin).
    fn share_of(frame: &[u8], b: usize) -> f64 {
        if frame[0] == 0 {
            return 0.0;
        }
        let db = (frame[b + 1] as f64 - frame[0] as f64) / 2.0;
        10f64.powf(db / 10.0).min(1.0)
    }

    /// The keyed tone's pitch around `bin`: a parabola through the mean
    /// shares of it and its neighbours while it sounds.
    fn pitch(&self, bin: usize) -> f64 {
        if bin == 0 || bin + 1 >= self.bins {
            return self.bin_hz(bin);
        }
        let mut sum = [0.0f64; 3];
        for f in self.frames.chunks_exact(self.stride()) {
            if Self::share_of(f, bin) >= Self::TONE_SHARE {
                for (k, s) in sum.iter_mut().enumerate() {
                    *s += Self::share_of(f, bin + k - 1);
                }
            }
        }
        let [a, b, c] = sum;
        let den = a - 2.0 * b + c;
        let off = if den < 0.0 {
            (0.5 * (a - c) / den).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        self.bin_hz(bin) + off * self.rate / self.nfft as f64
    }

    /// The CW heard so far, if any passed the checks.
    pub fn decode(&self) -> Option<Cw> {
        let mut parts: Vec<Cw> = self.done.clone();
        parts.extend(self.decode_block());
        let best = parts.iter().max_by_key(|c| c.text.len()).cloned()?;
        Some(Cw {
            text: parts
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            ..best
        })
    }

    /// Decode the frames buffered now.
    fn decode_block(&self) -> Option<Cw> {
        let n = self.frame_count();
        // How often each bin holds a tone, and how much of it.
        let mut counts = vec![(0usize, 0.0f64); self.bins];
        for t in 0..n {
            let f = self.frame(t);
            for (b, c) in counts.iter_mut().enumerate() {
                let v = Self::share_of(f, b);
                if v >= Self::TONE_SHARE {
                    c.0 += 1;
                    c.1 += v;
                }
            }
        }
        let min_frames = (Self::MIN_TONE_SECS / self.hop_secs()).ceil() as usize;
        let mut order: Vec<usize> = (0..self.bins)
            .filter(|&b| counts[b].0 >= min_frames)
            .collect();
        // A tone fills the bins around it too; the nearest holds most.
        order.sort_by(|&a, &b| counts[b].1.total_cmp(&counts[a].1));
        let mut tried: Vec<usize> = Vec::new();
        let mut best: Option<(Cw, f64)> = None;
        for b in order {
            if tried.len() >= Self::CANDIDATES {
                break;
            }
            // A tone spreads over a few bins; try each pitch once.
            if tried.iter().any(|&t| t.abs_diff(b) <= 2) {
                continue;
            }
            tried.push(b);
            let lo = b.saturating_sub(1);
            let hi = (b + 1).min(self.bins - 1);
            let (mut share, mut lvl) = (Vec::with_capacity(n), Vec::with_capacity(n));
            for t in 0..n {
                let f = self.frame(t);
                share.push((lo..=hi).map(|k| Self::share_of(f, k)).fold(0.0, f64::max));
                lvl.push((lo..=hi).map(|k| f[k + 1]).max().unwrap_or(0) as f64 / 2.0);
            }
            // Keyed by its share of the power (clean CW over a quiet
            // carrier, or noise) and by its level (CW under voice, which
            // takes most of the power but doesn't key the tone).
            for keyed in [key_by_share(&share), key_by_level(&share, &lvl)]
                .into_iter()
                .flatten()
            {
                let Some((text, dot, err)) = read_keyed(keyed, self.hop_secs()) else {
                    continue;
                };
                let cw = Cw {
                    text,
                    wpm: 1.2 / dot,
                    tone_hz: self.pitch(b),
                };
                let better = match &best {
                    None => true,
                    // Ties go to the first read: the stronger pitch, and
                    // keying by share before keying by level (which an
                    // AGC's swings can shorten a mark in).
                    Some((c, _)) => cw.text.len() > c.text.len(),
                };
                if better {
                    best = Some((cw, err));
                }
            }
        }
        best.map(|(c, _)| c)
    }
}

/// On/off per frame from a pitch's share of the power. The threshold is
/// half-way up the tone's usual share: a window part-way into a mark
/// holds about that share of it, so edges land in place.
fn key_by_share(share: &[f64]) -> Option<Vec<bool>> {
    let mut loud: Vec<f64> = share.iter().copied().filter(|&s| s >= 0.4).collect();
    if loud.is_empty() {
        return None;
    }
    loud.sort_by(f64::total_cmp);
    let usual = loud[loud.len() / 2];
    let on = (0.55 * usual).max(0.25);
    let off = 0.45 * usual;
    Some(hysteresis(share, on, off))
}

/// On/off per frame from a pitch's level (dB): within 6 dB of its usual
/// level while it holds a tone, with a little of the power still its own.
fn key_by_level(share: &[f64], lvl: &[f64]) -> Option<Vec<bool>> {
    let mut tone: Vec<f64> = lvl
        .iter()
        .zip(share)
        .filter(|&(_, &s)| s >= CwDecoder::TONE_SHARE)
        .map(|(&l, _)| l)
        .collect();
    if tone.is_empty() {
        return None;
    }
    tone.sort_by(f64::total_cmp);
    let usual = tone[tone.len() / 2];
    let gated: Vec<f64> = lvl
        .iter()
        .zip(share)
        .map(|(&l, &s)| if s >= 0.1 { l } else { f64::NEG_INFINITY })
        .collect();
    Some(hysteresis(&gated, usual - 6.0, usual - 8.0))
}

fn hysteresis(x: &[f64], on: f64, off: f64) -> Vec<bool> {
    let mut state = false;
    x.iter()
        .map(|&v| {
            state = if state { v >= off } else { v >= on };
            state
        })
        .collect()
}

/// Text, dot length (seconds) and mean timing error of a keying track (on
/// or off per frame), if it reads as Morse.
fn read_keyed(mut keyed: Vec<bool>, hop: f64) -> Option<(String, f64, f64)> {
    if keyed.is_empty() {
        return None;
    }
    // A sliver of a mark cut by the start or end of the recording (shorter
    // than any dot) would read as an extra dit.
    let n = keyed.len();
    let sliver = (CwDecoder::EDGE_SECS / hop) as usize;
    let lead = keyed.iter().take_while(|&&k| k).count();
    if lead < sliver {
        keyed[..lead].fill(false);
    }
    let tail = keyed.iter().rev().take_while(|&&k| k).count();
    if tail < sliver {
        keyed[n - tail..].fill(false);
    }
    // A longer mark still touching an end was cut short: only a dah can
    // be told from what's left.
    let (cut_start, cut_end) = (keyed[0], keyed[n - 1]);
    // A 3-frame median drops single-frame blips and dropouts.
    let smooth: Vec<bool> = (0..n)
        .map(|i| {
            let a = keyed[i.saturating_sub(1)] as u8;
            let b = keyed[i] as u8;
            let c = keyed[(i + 1).min(n - 1)] as u8;
            a + b + c >= 2
        })
        .collect();
    let mut runs: Vec<Run> = Vec::new();
    for &k in &smooth {
        match runs.last_mut() {
            Some(r) if r.on == k => r.len += hop,
            _ => runs.push(Run { on: k, len: hop }),
        }
    }
    while runs.first().is_some_and(|r| !r.on) {
        runs.remove(0);
    }
    while runs.last().is_some_and(|r| !r.on) {
        runs.pop();
    }
    if runs.iter().filter(|r| r.on).count() < 2 {
        return None;
    }
    let (dot, _) = fit_dot(&runs)?;
    // The fastest speed searched is where noise and voice blips land.
    if dot <= CwDecoder::MIN_DOT_SECS * 1.01 {
        return None;
    }
    // Read it: a mark under two units is a dit; a space of two units or
    // more ends a character, of five or more a word. Each word keeps its
    // marks' timing errors.
    #[derive(Default)]
    struct Word {
        chars: Vec<Option<&'static str>>,
        errs: Vec<f64>,
    }
    let mut words: Vec<Word> = vec![Word::default()];
    let mut sym = String::new();
    let flush = |sym: &mut String, words: &mut Vec<Word>| {
        if !sym.is_empty() {
            words.last_mut().unwrap().chars.push(lookup(sym));
            sym.clear();
        }
    };
    let (mut drop_first, mut drop_last) = (false, false);
    let last = runs.len() - 1;
    for (i, r) in runs.iter().enumerate() {
        let units = r.len / dot;
        let cut = (i == 0 && cut_start) || (i == last && cut_end);
        if cut {
            // At least this long: a dah if past one and a half units,
            // else it can't be told, and its character is left out.
            if units < 1.5 {
                drop_first |= i == 0;
                drop_last |= i == last;
            }
            sym.push(if units < 1.5 { '.' } else { '-' });
        } else if r.on {
            // Something far longer than a dah (a carrier, a beep) is no
            // character.
            sym.push(if units < 2.0 {
                '.'
            } else if units < 5.0 {
                '-'
            } else {
                '#'
            });
            words.last_mut().unwrap().errs.push(mark_error(r.len, dot));
        } else if units >= 5.0 {
            flush(&mut sym, &mut words);
            words.push(Word::default());
        } else if units >= 2.0 {
            flush(&mut sym, &mut words);
        }
    }
    flush(&mut sym, &mut words);
    if drop_first {
        words[0].chars.remove(0);
    }
    if drop_last {
        words.last_mut().unwrap().chars.pop();
    }
    let (mut chars, mut unknown) = (0usize, 0usize);
    let mut errs: Vec<f64> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for w in words {
        // A lone dit or dah is a beep or a blip, not a word.
        if w.chars.is_empty()
            || (w.chars.len() == 1 && matches!(w.chars[0], Some("E") | Some("T") | None))
        {
            continue;
        }
        let err = w.errs.iter().sum::<f64>() / w.errs.len().max(1) as f64;
        if err > CwDecoder::MAX_WORD_ERROR {
            continue;
        }
        let mut s = String::new();
        for c in &w.chars {
            match c {
                Some(t) => {
                    chars += 1;
                    s.push_str(t);
                }
                None => {
                    unknown += 1;
                    s.push('?');
                }
            }
        }
        errs.extend(&w.errs);
        out.push(s);
    }
    let total = chars + unknown;
    let err = errs.iter().sum::<f64>() / errs.len().max(1) as f64;
    let per_char = errs.len() as f64 / total.max(1) as f64;
    if chars < CwDecoder::MIN_CHARS
        || unknown as f64 > CwDecoder::MAX_UNKNOWN * total as f64
        || err > CwDecoder::MAX_FIT_ERROR
        || per_char < CwDecoder::MIN_ELEMENTS_PER_CHAR
    {
        return None;
    }
    Some((out.join(" "), dot, err))
}

/// How far a mark is from one or three units, as a share of its length.
fn mark_error(len: f64, dot: f64) -> f64 {
    ((len - dot).abs().min((len - 3.0 * dot).abs()) / len).min(1.0)
}

/// The dot length that best fits the marks (one or three units) and the
/// spaces (one, three or seven), with the mean error of the marks as a
/// share of their length.
fn fit_dot(runs: &[Run]) -> Option<(f64, f64)> {
    let cost = |dot: f64| -> (f64, f64) {
        let (mut c, mut mark_err, mut marks) = (0.0, 0.0, 0usize);
        for r in runs {
            let units: &[f64] = if r.on { &[1.0, 3.0] } else { &[1.0, 3.0, 7.0] };
            if !r.on && r.len > 10.0 * dot {
                continue;
            }
            let e = units
                .iter()
                .map(|u| (r.len - u * dot).abs())
                .fold(f64::INFINITY, f64::min)
                / r.len;
            let e = e.min(1.0);
            if r.on {
                c += e;
                mark_err += e;
                marks += 1;
            } else {
                c += 0.5 * e;
            }
        }
        (c, mark_err / marks.max(1) as f64)
    };
    let mut best: Option<(f64, f64, f64)> = None;
    let mut dot = CwDecoder::MIN_DOT_SECS;
    while dot <= CwDecoder::MAX_DOT_SECS {
        let (c, e) = cost(dot);
        // Ties go to the longer dot (fewer, longer characters).
        if best.is_none_or(|(bc, _, _)| c <= bc + 1e-9) {
            best = Some((c, dot, e));
        }
        dot *= 1.01;
    }
    best.map(|(_, d, e)| (d, e))
}

/// Synthesise `text` as CW at `wpm` on a `tone_hz` tone of `amplitude`,
/// with 5 ms raised-cosine edges and PARIS timing. For tests and benches.
pub fn synth(rate: f64, text: &str, wpm: f64, tone_hz: f64, amplitude: f32) -> Vec<f32> {
    let dot = 1.2 / wpm;
    let mut keying: Vec<(bool, f64)> = Vec::new();
    for (wi, word) in text.split_whitespace().enumerate() {
        if wi > 0 {
            keying.push((false, 7.0));
        }
        for (ci, c) in word.chars().enumerate() {
            if ci > 0 {
                keying.push((false, 3.0));
            }
            let p = pattern(c).expect("a character with a Morse pattern");
            for (ei, e) in p.chars().enumerate() {
                if ei > 0 {
                    keying.push((false, 1.0));
                }
                keying.push((true, if e == '.' { 1.0 } else { 3.0 }));
            }
        }
    }
    let ramp = (0.005 * rate) as usize;
    let mut out = Vec::new();
    for (on, units) in keying {
        let n = (units * dot * rate).round() as usize;
        if !on {
            out.extend(std::iter::repeat_n(0.0, n));
            continue;
        }
        let start = out.len();
        out.extend((0..n).map(|i| {
            let edge = if i < ramp {
                0.5 - 0.5 * (PI * i as f64 / ramp as f64).cos()
            } else if n - i <= ramp {
                0.5 - 0.5 * (PI * (n - i) as f64 / ramp as f64).cos()
            } else {
                1.0
            };
            let t = (start + i) as f64 / rate;
            amplitude * (edge * (2.0 * PI * tone_hz * t).sin()) as f32
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 8000.0;

    /// Decode `x` with a little silence either side, as the recorder's
    /// audio has around an ID.
    fn decode(x: &[f32]) -> Option<Cw> {
        decode_raw(&padded(x.to_vec(), 0.05))
    }

    fn decode_raw(x: &[f32]) -> Option<Cw> {
        let mut d = CwDecoder::new(RATE);
        for c in x.chunks(333) {
            d.push(c);
        }
        d.decode()
    }

    fn text(x: &[f32]) -> String {
        decode(x).map(|c| c.text).unwrap_or_default()
    }

    /// Deterministic noise in -1..1.
    fn noise(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (0..n)
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((s >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
            })
            .collect()
    }

    fn padded(x: Vec<f32>, secs: f64) -> Vec<f32> {
        let pad = vec![0.0; (secs * RATE) as usize];
        [pad.clone(), x, pad].concat()
    }

    #[test]
    fn table_round_trips() {
        for (p, t) in TABLE {
            assert_eq!(lookup(p), Some(*t));
            if t.len() == 1 {
                assert_eq!(pattern(t.chars().next().unwrap()), Some(*p));
            }
        }
        assert_eq!(pattern('w'), Some(".--"));
        assert_eq!(lookup("......."), None);
    }

    #[test]
    fn decodes_a_repeater_id() {
        let cw = decode(&padded(synth(RATE, "W7ABC/R", 20.0, 1000.0, 0.3), 0.5)).unwrap();
        assert_eq!(cw.text, "W7ABC/R");
        assert!((cw.wpm - 20.0).abs() < 1.5, "wpm {}", cw.wpm);
        assert!((cw.tone_hz - 1000.0).abs() < 5.0, "tone {}", cw.tone_hz);
    }

    #[test]
    fn decodes_speeds_and_pitches() {
        let msg = "DE KF7HVM 73";
        for wpm in [10.0, 15.0, 20.0, 25.0, 30.0] {
            for tone in [450.0, 800.0, 1210.0, 1750.0] {
                let x = padded(synth(RATE, msg, wpm, tone, 0.2), 0.3);
                let cw = decode(&x).unwrap_or_else(|| panic!("{wpm} WPM at {tone} Hz"));
                assert_eq!(cw.text, msg, "{wpm} WPM at {tone} Hz");
                assert!(
                    (cw.tone_hz - tone).abs() < 8.0,
                    "{tone} Hz read as {}",
                    cw.tone_hz
                );
                assert!(
                    (cw.wpm - wpm).abs() < 0.1 * wpm,
                    "{wpm} WPM read as {}",
                    cw.wpm
                );
            }
        }
    }

    #[test]
    fn decodes_at_other_rates() {
        for rate in [16000.0, 12000.0] {
            let x = synth(rate, "N7XYZ", 22.0, 900.0, 0.2);
            let mut d = CwDecoder::new(rate);
            let pad = vec![0.0; rate as usize / 10];
            d.push(&pad);
            d.push(&x);
            d.push(&pad);
            assert_eq!(d.decode().unwrap().text, "N7XYZ", "{rate}");
        }
    }

    #[test]
    fn decodes_in_noise() {
        // About 10 dB SNR across the 4 kHz audio band.
        let mut x = padded(synth(RATE, "WA7ABC", 20.0, 1000.0, 0.2), 0.4);
        let nz = noise(x.len(), 7);
        for (v, n) in x.iter_mut().zip(nz) {
            *v += 0.11 * n;
        }
        assert_eq!(text(&x), "WA7ABC");
    }

    #[test]
    fn decodes_an_id_after_voice() {
        let mut x = voice(4.0);
        x.extend(vec![0.0; 2000]);
        x.extend(synth(RATE, "K7RPT", 20.0, 1100.0, 0.15));
        assert_eq!(text(&x), "K7RPT");
    }

    #[test]
    fn same_length_marks_read_as_dits() {
        // All marks one length: ambiguous, and read as the faster dits.
        assert_eq!(text(&synth(RATE, "SH5 IE", 20.0, 800.0, 0.2)), "SH5 IE");
    }

    #[test]
    fn long_recordings_are_decoded_in_blocks() {
        let mut d = CwDecoder::new(RATE);
        let id = padded(synth(RATE, "W7ABC", 20.0, 1000.0, 0.2), 0.1);
        d.push(&id);
        d.push(&vec![0.0; (CwDecoder::BLOCK_SECS * RATE) as usize]);
        d.push(&id);
        assert!(d.frames.len() < (60.0 * 250.0 * d.stride() as f64) as usize);
        assert_eq!(d.decode().unwrap().text, "W7ABC W7ABC");
    }

    #[test]
    fn beeps_tones_and_silence_are_ignored() {
        assert_eq!(decode(&vec![0.0; 16000]), None);
        // A courtesy beep.
        assert_eq!(
            decode(&padded(synth(RATE, "T", 20.0, 1000.0, 0.3), 0.5)),
            None
        );
        // A steady tone.
        let tone: Vec<f32> = (0..24000)
            .map(|i| (0.2 * (2.0 * PI * 1000.0 * i as f64 / RATE).sin()) as f32)
            .collect();
        assert_eq!(decode(&tone), None);
        // Too quiet to be anything.
        assert_eq!(decode(&synth(RATE, "W7ABC", 20.0, 1000.0, 0.0005)), None);
    }

    #[test]
    fn only_the_shortest_letters_are_ignored() {
        // What blips in voice read as; no callsign is only these.
        let x = padded(synth(RATE, "TIE AET MN", 20.0, 800.0, 0.2), 0.3);
        assert_eq!(decode(&x), None);
    }

    #[test]
    fn a_sliver_at_the_start_is_not_a_dit() {
        // 12 ms of tone cut off by the recording's start, then the ID.
        let mut x = synth(RATE, "T", 20.0, 800.0, 0.2)[..96].to_vec();
        x.extend(vec![0.0; 1400]);
        x.extend(synth(RATE, "W7BU", 20.0, 800.0, 0.2));
        x.extend(vec![0.0; 2000]);
        assert_eq!(decode_raw(&x).unwrap().text, "W7BU");
    }

    #[test]
    fn marks_cut_by_the_ends_are_read_as_far_as_they_can_be() {
        // "DE K7RPT": the D's dah cut to two units is still a dah; the T's
        // dah cut to one unit can't be told from a dit, so the T goes.
        let x = synth(RATE, "DE K7RPT", 20.0, 800.0, 0.2);
        let unit = (0.06 * RATE) as usize;
        assert_eq!(
            decode_raw(&x[unit..x.len() - 2 * unit]).unwrap().text,
            "DE K7RP"
        );
    }

    #[test]
    fn noise_and_squelch_tails_are_ignored() {
        assert_eq!(decode(&noise(80000, 1)), None);
        let mut x = vec![0.0; 4000];
        x.extend(noise(1600, 2).iter().map(|v| v * 0.8));
        assert_eq!(decode(&x), None);
    }

    #[test]
    fn voice_is_ignored() {
        assert_eq!(decode(&voice(20.0)), None);
    }

    #[test]
    fn decodes_an_id_under_voice() {
        let id = synth(RATE, "W7ABC", 20.0, 1000.0, 0.15);
        let v = voice(id.len() as f64 / RATE);
        let x: Vec<f32> = id.iter().zip(&v).map(|(a, b)| a + b).collect();
        assert_eq!(text(&x), "W7ABC");
    }

    #[test]
    fn decodes_hand_sent_timing() {
        // Every mark and space up to 30 % off.
        for seed in 0..5 {
            let x = jittered(RATE, "CQ DE KF7HVM K", 15.0, 700.0, 0.3, seed);
            assert_eq!(text(&x), "CQ DE KF7HVM K", "seed {seed}");
        }
    }

    #[test]
    fn decodes_down_to_about_0_db_snr() {
        // Tone power 0.02; uniform noise of amplitude 0.25 has power 0.021
        // across the 4 kHz audio band.
        for seed in 0..5 {
            let mut x = synth(RATE, "DE WA7ABC/R", 20.0, 1000.0, 0.2);
            let nz = noise(x.len(), seed + 99);
            for (v, n) in x.iter_mut().zip(nz) {
                *v += 0.25 * n;
            }
            assert_eq!(text(&x), "DE WA7ABC/R", "seed {seed}");
        }
    }

    /// CW with each mark and space stretched or shrunk by up to `j`.
    fn jittered(rate: f64, text: &str, wpm: f64, f: f64, j: f64, seed: u64) -> Vec<f32> {
        let dot = 1.2 / wpm;
        let mut s = seed * 7 + 3;
        let mut rnd = || {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((s >> 40) as f64 / (1u64 << 24) as f64) * 2.0 - 1.0
        };
        let mut out = Vec::new();
        let push = |on: bool, units: f64, out: &mut Vec<f32>, r: f64| {
            let n = (units * dot * (1.0 + j * r) * rate) as usize;
            for _ in 0..n {
                let t = out.len() as f64 / rate;
                out.push(if on {
                    (0.2 * (2.0 * PI * f * t).sin()) as f32
                } else {
                    0.0
                });
            }
        };
        for (wi, w) in text.split_whitespace().enumerate() {
            if wi > 0 {
                let r = rnd();
                push(false, 7.0, &mut out, r);
            }
            for (ci, c) in w.chars().enumerate() {
                if ci > 0 {
                    let r = rnd();
                    push(false, 3.0, &mut out, r);
                }
                for (ei, e) in pattern(c).unwrap().chars().enumerate() {
                    if ei > 0 {
                        let r = rnd();
                        push(false, 1.0, &mut out, r);
                    }
                    let r = rnd();
                    push(true, if e == '.' { 1.0 } else { 3.0 }, &mut out, r);
                }
            }
        }
        out
    }

    /// Vowel-like sound: a gliding pitch with harmonics shaped by two
    /// moving formants, under a syllable envelope.
    fn voice(secs: f64) -> Vec<f32> {
        let n = (secs * RATE) as usize;
        let mut phase = 0.0f64;
        let mut x = Vec::with_capacity(n);
        for i in 0..n {
            let t = i as f64 / RATE;
            let f0 = 140.0 + 60.0 * (2.0 * PI * 0.7 * t).sin();
            phase += 2.0 * PI * f0 / RATE;
            let f1 = 650.0 + 250.0 * (2.0 * PI * 0.9 * t).sin();
            let f2 = 1300.0 + 400.0 * (2.0 * PI * 0.6 * t).cos();
            let mut v = 0.0;
            for h in 1..=25 {
                let fh = f0 * h as f64;
                let g = (-((fh - f1) / 150.0).powi(2)).exp()
                    + 0.7 * (-((fh - f2) / 200.0).powi(2)).exp()
                    + 0.05;
                v += g * (phase * h as f64).sin();
            }
            let env = 0.5 + 0.5 * (2.0 * PI * 4.0 * t).sin().abs();
            x.push((0.05 * env * v) as f32);
        }
        x
    }
}
