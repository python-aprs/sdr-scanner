//! CW (Morse) decoding of recorded audio, to tag recordings with the text
//! keyed in them: repeater IDs, beacons, and slow hand-sent CW on FM.
//!
//! Machine-sent IDs are a steady tone (usually 400 to 1200 Hz) keyed at
//! 15 to 25 WPM with textbook timing, often over a carrier that is
//! otherwise quiet, so the decoder is built around them:
//!
//! 1. [`CwDecoder::push`] takes a 16 ms Hann-windowed spectrum every 4 ms
//!    and keeps, for each 31 Hz bin from [`CwDecoder::LOW_HZ`] to
//!    [`CwDecoder::HIGH_HZ`], the share of the window's power in that bin
//!    (1.0 for a clean tone on the bin, near 0 for noise or silence). That
//!    is 55 bytes per 4 ms at 8 kHz, about 14 kB per second of audio.
//! 2. [`CwDecoder::decode`] picks the bins that most often hold a tone,
//!    turns each into an on/off keying track, fits the dot length (one
//!    unit; dashes and letter gaps are three, word gaps seven) to the
//!    lengths of the marks and spaces, and reads the Morse.
//! 3. The text is kept only if it looks like Morse: enough characters,
//!    few unknown patterns, and marks close to one or three units. Voice,
//!    noise, squelch tails and single courtesy beeps don't pass.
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
    /// Turns a bin's |X|² over the window's energy into a share of 1.0 for
    /// a tone centred on the bin.
    norm: f64,
    /// Least windowed energy that isn't silence.
    min_energy: f64,
    lo_bin: usize,
    bins: usize,
    fft: Arc<dyn Fft<f32>>,
    spectrum: Vec<Complex32>,
    scratch: Vec<Complex32>,
    /// Samples not yet analysed; the front is the next window's start.
    buf: Vec<f32>,
    /// Per frame, `bins` shares scaled to 0..=255.
    frames: Vec<u8>,
    /// Results of blocks already decoded and dropped.
    done: Vec<Cw>,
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
    /// A frame is a candidate mark when one bin holds this share.
    pub const TONE_SHARE: f64 = 0.5;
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
            norm: 2.0 * sum2 / (sum * sum),
            min_energy: Self::MIN_POWER * sum2,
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

    fn frame_count(&self) -> usize {
        self.frames.len() / self.bins
    }

    fn bin_hz(&self, bin: usize) -> f64 {
        (self.lo_bin + bin) as f64 * self.rate / self.nfft as f64
    }

    /// One frame's tone shares, from the window at the front of `buf`.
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
        if energy < self.min_energy {
            self.frames.extend(std::iter::repeat_n(0, self.bins));
            return;
        }
        self.fft
            .process_with_scratch(&mut self.spectrum, &mut self.scratch);
        let k = self.norm / energy;
        for b in 0..self.bins {
            let share = self.spectrum[self.lo_bin + b].norm_sqr() as f64 * k;
            self.frames.push((share.min(1.0) * 255.0).round() as u8);
        }
    }

    /// The keyed tone's pitch around `bin`: a parabola through the mean
    /// shares of it and its neighbours while it sounds.
    fn pitch(&self, bin: usize) -> f64 {
        if bin == 0 || bin + 1 >= self.bins {
            return self.bin_hz(bin);
        }
        let tone = (Self::TONE_SHARE * 255.0) as u8;
        let mut sum = [0.0f64; 3];
        for f in self.frames.chunks_exact(self.bins) {
            if f[bin] >= tone {
                for (k, s) in sum.iter_mut().enumerate() {
                    *s += f[bin + k - 1] as f64;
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
        let share = |t: usize, b: usize| self.frames[t * self.bins + b];
        let tone = (Self::TONE_SHARE * 255.0) as u8;
        // How often each bin holds a tone, and how much of it.
        let mut counts = vec![(0usize, 0u64); self.bins];
        for t in 0..n {
            for (b, c) in counts.iter_mut().enumerate() {
                let v = share(t, b);
                if v >= tone {
                    c.0 += 1;
                    c.1 += v as u64;
                }
            }
        }
        let min_frames = (Self::MIN_TONE_SECS / self.hop_secs()).ceil() as usize;
        let mut order: Vec<usize> = (0..self.bins)
            .filter(|&b| counts[b].0 >= min_frames)
            .collect();
        // A tone fills the bins around it too; the nearest holds most.
        order.sort_by_key(|&b| std::cmp::Reverse(counts[b].1));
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
            let track: Vec<f64> = (0..n)
                .map(|t| (lo..=hi).map(|k| share(t, k)).max().unwrap_or(0) as f64 / 255.0)
                .collect();
            if let Some((text, dot, err)) = read_track(&track, self.hop_secs()) {
                let cw = Cw {
                    text,
                    wpm: 1.2 / dot,
                    tone_hz: self.pitch(b),
                };
                let better = match &best {
                    None => true,
                    Some((c, e)) => (cw.text.len(), -err) > (c.text.len(), -e),
                };
                if better {
                    best = Some((cw, err));
                }
            }
        }
        best.map(|(c, _)| c)
    }
}

/// Text, dot length (seconds) and mean timing error of one pitch's tone
/// shares per frame, if it reads as Morse.
fn read_track(track: &[f64], hop: f64) -> Option<(String, f64, f64)> {
    // Threshold half-way up the tone's usual level: a window part-way
    // into a mark holds about that share of it, so edges land in place.
    let mut loud: Vec<f64> = track.iter().copied().filter(|&s| s >= 0.4).collect();
    if loud.is_empty() {
        return None;
    }
    loud.sort_by(f64::total_cmp);
    let level = loud[loud.len() / 2];
    let on = (0.55 * level).max(0.25);
    let off = 0.45 * level;
    let mut keyed = Vec::with_capacity(track.len());
    let mut state = false;
    for &s in track {
        state = if state { s >= off } else { s >= on };
        keyed.push(state);
    }
    // A 3-frame median drops single-frame blips and dropouts.
    let smooth: Vec<bool> = (0..keyed.len())
        .map(|i| {
            let a = keyed[i.saturating_sub(1)] as u8;
            let b = keyed[i] as u8;
            let c = keyed[(i + 1).min(keyed.len() - 1)] as u8;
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
    let marks: Vec<f64> = runs.iter().filter(|r| r.on).map(|r| r.len).collect();
    if marks.len() < 2 {
        return None;
    }
    let (dot, err) = fit_dot(&runs)?;
    if err > CwDecoder::MAX_FIT_ERROR {
        return None;
    }
    // Read it: a mark under two units is a dit; a space of two units or
    // more ends a character, of five or more a word.
    let mut words: Vec<Vec<Option<&'static str>>> = vec![Vec::new()];
    let mut sym = String::new();
    let flush = |sym: &mut String, words: &mut Vec<Vec<Option<&'static str>>>| {
        if !sym.is_empty() {
            words.last_mut().unwrap().push(lookup(sym));
            sym.clear();
        }
    };
    for r in &runs {
        let units = r.len / dot;
        if r.on {
            // Something far longer than a dah (a carrier, a beep) is no
            // character.
            sym.push(if units < 2.0 {
                '.'
            } else if units < 5.0 {
                '-'
            } else {
                '#'
            });
        } else if units >= 5.0 {
            flush(&mut sym, &mut words);
            words.push(Vec::new());
        } else if units >= 2.0 {
            flush(&mut sym, &mut words);
        }
    }
    flush(&mut sym, &mut words);
    let (mut chars, mut unknown) = (0usize, 0usize);
    let mut out: Vec<String> = Vec::new();
    for w in words {
        // A lone dit or dah is a beep or a blip, not a word.
        if w.len() == 1 && matches!(w[0], Some("E") | Some("T") | None) {
            continue;
        }
        if w.is_empty() {
            continue;
        }
        let mut s = String::new();
        for c in &w {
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
        out.push(s);
    }
    let total = chars + unknown;
    if chars < CwDecoder::MIN_CHARS || unknown as f64 > CwDecoder::MAX_UNKNOWN * total as f64 {
        return None;
    }
    Some((out.join(" "), dot, err))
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

    fn decode(x: &[f32]) -> Option<Cw> {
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
            d.push(&x);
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
        let id = synth(RATE, "W7ABC", 20.0, 1000.0, 0.2);
        d.push(&id);
        d.push(&vec![0.0; (CwDecoder::BLOCK_SECS * RATE) as usize]);
        d.push(&id);
        assert!(d.frames.len() < (60.0 * 250.0 * d.bins as f64) as usize);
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
