//! SSTV pictures found by their line sync, for signals too weak for
//! [`crate::sstv`]: the squelch cuts a weak picture into several
//! recordings, and its start code may be lost.
//!
//! Every line has a pulse at 1200 Hz. Folded at a mode's line time, the
//! pulses of a picture add up in one place, which tells the mode without a
//! start code. The recordings of a session have exact times, so a picture
//! goes on in the next one where its lines would have been.

use crate::Found;
use rustfft::num_complex::Complex;

/// Rate of the baseband signal the pictures are read from.
const RATE: f64 = 4000.0;
/// Middle of the band (Hz).
const MID: f64 = 1750.0;
/// How near 1200 Hz a sync pulse is (Hz).
const NEAR_SYNC: f64 = 110.0;
/// Time looked at at once for the pulses of a mode, and steps (s).
const WINDOW: f64 = 20.0;
const HOP: f64 = 10.0;
/// Fewest lines that can tell a mode.
const LEAST_LINES: f64 = 12.0;
/// Least of a picture to keep it, as in [`crate::sstv`].
const PART: f64 = 0.15;
/// Most pictures read from one session.
const MOST: usize = 40;

/// What a channel of a line holds.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Holds {
    /// Red, green or blue.
    Rgb(usize),
    /// Brightness of the line's first or second row.
    Y(usize),
    Cr,
    Cb,
    /// Robot 36: `Cr` and `Cb` by turns, with a higher tone before `Cb`
    /// (from, for ms).
    Either(f64, f64),
}

/// A mode's timing, in ms, from the start of a line's sync pulse.
#[derive(Debug, Clone, Copy)]
struct Mode {
    name: &'static str,
    code: u8,
    width: usize,
    height: usize,
    /// Rows of the picture a line carries.
    rows: usize,
    line: f64,
    sync: f64,
    /// From the end of the start code to the first line's sync pulse.
    lead: f64,
    /// What, from when, for how long.
    channels: &'static [(Holds, f64, f64)],
}

macro_rules! scottie {
    ($name:expr, $code:expr, $c:expr) => {
        Mode {
            name: $name,
            code: $code,
            width: 320,
            height: 256,
            rows: 1,
            line: 13.5 + 3.0 * $c,
            sync: 9.0,
            // A pulse before the first line, then green and blue.
            lead: 12.0 + 2.0 * $c,
            channels: &[
                (Holds::Rgb(1), -1.5 - 2.0 * $c, $c),
                (Holds::Rgb(2), -$c, $c),
                (Holds::Rgb(0), 10.5, $c),
            ],
        }
    };
}
macro_rules! martin {
    ($name:expr, $code:expr, $c:expr) => {
        Mode {
            name: $name,
            code: $code,
            width: 320,
            height: 256,
            rows: 1,
            line: 7.15 + 3.0 * $c,
            sync: 4.862,
            lead: 0.0,
            channels: &[
                (Holds::Rgb(1), 5.434, $c),
                (Holds::Rgb(2), 6.006 + $c, $c),
                (Holds::Rgb(0), 6.578 + 2.0 * $c, $c),
            ],
        }
    };
}
macro_rules! wraase {
    ($name:expr, $code:expr, $c:expr) => {
        Mode {
            name: $name,
            code: $code,
            width: 320,
            height: 256,
            rows: 1,
            line: 6.0225 + 3.0 * $c,
            sync: 5.5225,
            lead: 0.0,
            channels: &[
                (Holds::Rgb(0), 6.0225, $c),
                (Holds::Rgb(1), 6.0225 + $c, $c),
                (Holds::Rgb(2), 6.0225 + 2.0 * $c, $c),
            ],
        }
    };
}
macro_rules! pd {
    ($name:expr, $code:expr, $c:expr) => {
        Mode {
            name: $name,
            code: $code,
            width: 640,
            height: 496,
            rows: 2,
            line: 22.08 + 4.0 * $c,
            sync: 20.0,
            lead: 0.0,
            channels: &[
                (Holds::Y(0), 22.08, $c),
                (Holds::Cr, 22.08 + $c, $c),
                (Holds::Cb, 22.08 + 2.0 * $c, $c),
                (Holds::Y(1), 22.08 + 3.0 * $c, $c),
            ],
        }
    };
}

/// Shortest line first: pulses also add up at two of their line times.
const MODES: &[Mode] = &[
    Mode {
        name: "Robot 36",
        code: 0x08,
        width: 320,
        height: 240,
        rows: 1,
        line: 150.0,
        sync: 9.0,
        lead: 0.0,
        channels: &[
            (Holds::Y(0), 12.0, 88.0),
            (Holds::Either(100.0, 4.5), 106.0, 44.0),
        ],
    },
    martin!("Martin 2", 0x28, 73.216),
    scottie!("Scottie 2", 0x38, 88.064),
    Mode {
        name: "Robot 72",
        code: 0x0C,
        width: 320,
        height: 240,
        rows: 1,
        line: 300.0,
        sync: 9.0,
        lead: 0.0,
        channels: &[
            (Holds::Y(0), 12.0, 138.0),
            (Holds::Cr, 156.0, 69.0),
            (Holds::Cb, 231.0, 69.0),
        ],
    },
    scottie!("Scottie 1", 0x3C, 138.24),
    martin!("Martin 1", 0x2C, 146.432),
    wraase!("Wraase SC2-120", 0x3F, 156.5),
    pd!("PD 120", 0x5F, 121.6),
    wraase!("Wraase SC2-180", 0x37, 235.0),
    pd!("PD 180", 0x60, 183.04),
    pd!("PD 240", 0x61, 244.48),
    scottie!("Scottie DX", 0x4C, 345.6),
];

impl Mode {
    /// Lines sent for a whole picture.
    fn lines(&self) -> usize {
        self.height / self.rows
    }
}

/// One recording of a session, as its frequency over time.
pub struct Track {
    /// Seconds from the session's start.
    at: f64,
    /// Sums, up to each sample, of the products of neighbouring samples:
    /// the angle of a stretch's sum is its frequency, loud parts counting
    /// for more.
    turns: Vec<Complex<f64>>,
    /// Sums of which samples are at the sync frequency.
    marks: Vec<u32>,
}

impl Track {
    /// `None` at a sample rate the scanner doesn't record at.
    pub fn new(at: f64, samples: &[f32], rate: u32) -> Option<Self> {
        let step = (rate as usize).checked_div(RATE as usize)?;
        if step == 0 || step * RATE as usize != rate as usize {
            return None;
        }
        // Down to MID = 0 through a low-pass, 1.1 kHz wide to each side.
        let r = rate as f64;
        let half = (r * 0.006) as isize;
        let taps: Vec<Complex<f32>> = (-half..=half)
            .map(|k| {
                let t = k as f64 / r;
                let x = 2.0 * std::f64::consts::PI * 1100.0 * t;
                let sinc = if k == 0 { 1.0 } else { x.sin() / x };
                let win = 0.54 + 0.46 * (std::f64::consts::PI * k as f64 / half as f64).cos();
                let turn = 2.0 * std::f64::consts::PI * MID * t;
                let v = sinc * win * 2200.0 / r;
                Complex::new((v * turn.cos()) as f32, (v * turn.sin()) as f32)
            })
            .collect();
        let base: Vec<Complex<f32>> = (0..samples.len() / step)
            .map(|i| {
                let c = (i * step) as isize;
                let from = (c - half).max(0);
                let to = (c + half).min(samples.len() as isize - 1);
                let part = &samples[from as usize..=to as usize];
                let taps = &taps[(from - c + half) as usize..];
                let sum: Complex<f32> = part.iter().zip(taps).map(|(&x, t)| t.conj() * x).sum();
                // The taps mix by the distance from their middle; the rest.
                let turn = -2.0 * std::f64::consts::PI * ((c as f64 / r * MID) % 1.0);
                sum * Complex::new(turn.cos() as f32, turn.sin() as f32)
            })
            .collect();
        let mut turns = vec![Complex::default()];
        let mut sum = Complex::<f64>::default();
        for w in base.windows(2) {
            let p = w[1] * w[0].conj();
            sum += Complex::new(p.re as f64, p.im as f64);
            turns.push(sum);
        }
        let mut marks = vec![0];
        let (last, mut n) = (turns.len() - 1, 0);
        for i in 0..last {
            // Smoothed, over a time short beside the shortest pulse.
            let p = turns[(i + 3).min(last)] - turns[i.saturating_sub(2)];
            n += u32::from(p.norm_sqr() > 1e-16 && (hz(p) - 1200.0).abs() < NEAR_SYNC);
            marks.push(n);
        }
        Some(Track { at, turns, marks })
    }

    fn secs(&self) -> f64 {
        (self.turns.len() - 1) as f64 / RATE
    }

    fn end(&self) -> f64 {
        self.at + self.secs()
    }

    /// Frequency from `t` for `secs`, if all of it was recorded.
    fn hz(&self, t: f64, secs: f64) -> Option<f64> {
        let a = (t - self.at) * RATE;
        let b = a + secs * RATE;
        if a < 0.0 || b >= (self.turns.len() - 1) as f64 {
            return None;
        }
        let up_to = |x: f64| {
            let i = x as usize;
            self.turns[i] + (self.turns[i + 1] - self.turns[i]) * (x - i as f64)
        };
        let p = up_to(b) - up_to(a);
        (p.norm_sqr() > 1e-16).then(|| hz(p))
    }

    /// Share of the time around `t`, `secs` long, at the sync frequency.
    fn sync(&self, t: f64, secs: f64) -> Option<f64> {
        let a = (t - secs / 2.0 - self.at) * RATE;
        let n = (secs * RATE).round() as usize;
        if a < 0.0 || a as usize + n >= self.marks.len() {
            return None;
        }
        let a = a as usize;
        Some((self.marks[a + n] - self.marks[a]) as f64 / n as f64)
    }

    /// Forget the sync pulses between two times: they are accounted for.
    fn blank(&mut self, from: f64, to: f64) {
        let at = self.at;
        let len = self.marks.len();
        let i = |t: f64| (((t - at) * RATE).max(0.0) as usize).min(len - 1);
        let (a, b) = (i(from), i(to));
        let (from, gone) = (self.marks[a], self.marks[b] - self.marks[a]);
        self.marks[a..b].fill(from);
        self.marks[b..].iter_mut().for_each(|m| *m -= gone);
    }
}

fn hz(p: Complex<f64>) -> f64 {
    MID + p.arg() / (2.0 * std::f64::consts::PI) * RATE
}

/// Where a mode's sync pulses add up.
#[derive(Debug, Clone, Copy)]
struct Signs {
    mode: &'static Mode,
    /// The middle of one of the pulses, and the time looked at (s).
    pulse: f64,
    from: f64,
    to: f64,
    /// How far they stand out.
    score: f64,
}

/// The clearest sign of a picture in a recording.
fn signs(t: &Track) -> Option<Signs> {
    let mut best: Option<Signs> = None;
    let mut from = 0.0;
    loop {
        let to = t.secs().min(from + WINDOW);
        for mode in MODES {
            let lines = (to - from) * 1000.0 / mode.line;
            if lines < LEAST_LINES {
                continue;
            }
            // One bin a millisecond.
            let bins = mode.line.round() as usize;
            let mut fold = vec![(0.0f64, 0u32); bins];
            let mut ms = 0.0;
            while from + ms / 1000.0 < to {
                let at = t.at + from + ms / 1000.0;
                if let Some(s) = t.sync(at, mode.sync / 1000.0) {
                    let b = (ms % mode.line / mode.line * bins as f64) as usize;
                    fold[b].0 += s;
                    fold[b].1 += 1;
                }
                ms += 1.0;
            }
            let mean: Vec<f64> = fold.iter().map(|f| f.0 / f.1.max(1) as f64).collect();
            let top = (0..bins).max_by(|&a, &b| mean[a].total_cmp(&mean[b]))?;
            let mut sorted = mean.clone();
            sorted.sort_by(f64::total_cmp);
            let usual = sorted[bins / 2];
            // How sure: against what as many lines give by chance.
            let chance = (usual.max(0.03) * (1.0 - usual) / lines).sqrt();
            let score = mean[top] - usual;
            if usual > MOST_USUAL || score < LEAST_SCORE || score / chance < LEAST_SURE {
                continue;
            }
            // At two line times, the pulses add up just as well.
            if best.is_none_or(|b| score > b.score * 1.15) {
                best = Some(Signs {
                    mode,
                    pulse: t.at + from + top as f64 / 1000.0 * mode.line / bins as f64,
                    from: t.at + from,
                    to: t.at + to,
                    score,
                });
            }
        }
        if to >= t.secs() {
            return best;
        }
        from += HOP;
    }
}

/// Least a mode's pulses stand out (share of a pulse), and against chance.
const LEAST_SCORE: f64 = 0.35;
const LEAST_SURE: f64 = 9.0;
/// Most of the time between them that sounds like one: there, a picture has
/// higher tones.
const MOST_USUAL: f64 = 0.2;

/// Whether there is part of a picture in a recording, apart from the times
/// in `known` (s).
pub fn heard(samples: &[f32], rate: u32, known: &[(f64, f64)]) -> bool {
    Track::new(0.0, samples, rate).is_some_and(|mut t| {
        for &(from, to) in known {
            t.blank(from, to);
        }
        signs(&t).is_some()
    })
}

/// The lines of a picture: the middle of the pulse of line 0 and the time
/// between them.
#[derive(Debug, Clone, Copy)]
struct Grid {
    pulse: f64,
    line: f64,
}

impl Grid {
    fn at(&self, n: i64) -> f64 {
        self.pulse + n as f64 * self.line
    }

    /// Fit it to the pulses of the lines `from..=to`.
    fn fit(&mut self, tracks: &[Track], mode: &Mode, from: i64, to: i64) {
        let len = mode.sync / 1000.0;
        for reach in [1.0, 0.6] {
            let mut seen: Vec<(f64, f64)> = Vec::new();
            for n in from..=to {
                let c = self.at(n);
                let Some(t) = holding(tracks, c) else {
                    continue;
                };
                // The middle of the marks around where it should be.
                let a = ((c - len * reach - t.at) * RATE).max(0.0) as usize;
                let b = (((c + len * reach - t.at) * RATE) as usize).min(t.marks.len() - 1);
                let count = t.marks[b].saturating_sub(t.marks[a.min(b)]);
                if (count as f64) < 0.7 * len * RATE {
                    continue;
                }
                let sum: f64 = (a..b)
                    .filter(|&i| t.marks[i + 1] > t.marks[i])
                    .map(|i| i as f64 + 0.5)
                    .sum();
                let middle = t.at + sum / count as f64 / RATE;
                seen.push((n as f64, middle - c));
            }
            if seen.len() < 6 {
                return;
            }
            let k = seen.len() as f64;
            let (mx, my) = seen
                .iter()
                .fold((0.0, 0.0), |m, s| (m.0 + s.0 / k, m.1 + s.1 / k));
            let (xy, xx) = seen.iter().fold((0.0, 0.0), |m, s| {
                (m.0 + (s.0 - mx) * (s.1 - my), m.1 + (s.0 - mx).powi(2))
            });
            // No sound card's clock is further off.
            let most = mode.line / 1000.0 * 1e-3;
            let line = self.line + xy / xx;
            let line = line.clamp(mode.line / 1000.0 - most, mode.line / 1000.0 + most);
            self.pulse += my - (line - self.line) * mx;
            self.line = line;
        }
    }
}

fn holding(tracks: &[Track], t: f64) -> Option<&Track> {
    tracks.iter().find(|x| x.at <= t && t < x.end())
}

fn freq(tracks: &[Track], t: f64, secs: f64) -> Option<f64> {
    holding(tracks, t)?.hz(t, secs)
}

/// The pictures in the recordings of a session, in order of time, apart from
/// those at the times in `known` (s).
pub fn pictures(mut tracks: Vec<Track>, known: &[(f64, f64)]) -> Vec<Found> {
    for t in &mut tracks {
        for &(from, to) in known {
            t.blank(from, to);
        }
    }
    let mut found = Vec::new();
    let mut best: Vec<Option<Signs>> = tracks.iter().map(signs).collect();
    for _ in 0..MOST {
        let Some(i) = (0..best.len())
            .filter(|&i| best[i].is_some())
            .max_by(|&a, &b| {
                let score = |i: usize| best[i].map_or(0.0, |s| s.score);
                score(a).total_cmp(&score(b))
            })
        else {
            break;
        };
        let Some(s) = best[i] else { break };
        let (from, to) = match picture(&tracks, s) {
            Some((f, from, to)) => {
                found.extend(f);
                (from, to)
            }
            None => (s.from, s.to),
        };
        for (t, b) in tracks.iter_mut().zip(&mut best) {
            if t.at < to && from < t.end() {
                t.blank(from, to);
                *b = signs(t);
            }
        }
    }
    found.sort_by(|a: &Found, b| a.start.total_cmp(&b.start));
    found
}

/// The lines received of a picture, first and last, numbered on `grid`.
fn extent(tracks: &[Track], mode: &Mode, grid: &Grid) -> Option<(i64, i64, usize)> {
    let most = mode.lines() as i64;
    let worth: Vec<f64> = (-most..=most)
        .map(|n| match holding(tracks, grid.at(n)) {
            Some(t) => match t.sync(grid.at(n), mode.sync / 1000.0) {
                Some(s) if s >= 0.5 => 1.0,
                _ => -0.3,
            },
            None => -0.02,
        })
        .collect();
    let mut best = (0.0, 0, 0);
    for a in 0..worth.len() {
        let mut sum = 0.0;
        // The start code may look like a line or two before the first.
        for (b, w) in worth.iter().enumerate().skip(a).take(most as usize + 2) {
            sum += w;
            if sum > best.0 {
                best = (sum, a, b);
            }
        }
    }
    let (sum, a, b) = best;
    let hits = worth[a..=b].iter().filter(|w| **w > 0.0).count();
    (sum > 0.0 && hits as f64 >= LEAST_LINES).then_some((a as i64 - most, b as i64 - most, hits))
}

/// Whether the start code of `mode` ended at `t`.
fn code_before(tracks: &[Track], mode: &Mode, t: f64) -> bool {
    let near = |from: f64, secs: f64, want: f64, off: f64| {
        freq(tracks, from, secs).is_some_and(|f| (f - want).abs() < off)
    };
    // A start bit, seven of the code from the lowest, parity, a stop bit.
    let bit = |i: u32| {
        if mode.code >> i & 1 == 1 {
            1100.0
        } else {
            1300.0
        }
    };
    let parity = if mode.code.count_ones() % 2 == 1 {
        1100.0
    } else {
        1300.0
    };
    let want = std::iter::once(1200.0)
        .chain((0..7).map(bit))
        .chain([parity, 1200.0]);
    let right = want
        .enumerate()
        .filter(|&(i, w)| near(t - 0.3 + 0.03 * i as f64 + 0.006, 0.018, w, 50.0))
        .count();
    right >= 8 && near(t - 0.58, 0.25, 1900.0, 80.0)
}

/// The picture whose pulses were seen, if it is worth keeping, and the time
/// it took.
fn picture(tracks: &[Track], s: Signs) -> Option<(Option<Found>, f64, f64)> {
    let mode = s.mode;
    let mut grid = Grid {
        pulse: s.pulse,
        line: mode.line / 1000.0,
    };
    let count = ((s.to - s.from) / grid.line) as i64;
    grid.fit(tracks, mode, 0, count);
    // From the middle of what was seen, on to both sides.
    grid.pulse = grid.at(count / 2);
    let (a, b, _) = extent(tracks, mode, &grid)?;
    grid.fit(tracks, mode, a, b);
    let (a, b, _) = extent(tracks, mode, &grid)?;
    let whole = mode.lines() as i64;
    let half = mode.sync / 2000.0;
    // The end of the start code, were `n` the first line.
    let code_end = |n: i64| grid.at(n) - half - mode.lead / 1000.0;
    let coded = (a - whole / 4..=a + 5).find(|&n| code_before(tracks, mode, code_end(n)));
    let first = coded.unwrap_or_else(|| {
        let start = grid.at(a);
        let cut = holding(tracks, start).is_some_and(|t| start - t.at < 1.5 * grid.line);
        if cut || b - a >= whole {
            // It was on before the recording began: what came is its end.
            b + 1 - whole
        } else {
            // Some have a pulse before the first line's.
            a + i64::from(mode.lead > 0.0 && b - a + 1 < whole)
        }
    });
    let last = b.min(first + whole - 1);
    let start = match coded {
        Some(n) => code_end(n) - 0.91,
        None => grid.at(a.max(first)) - half - mode.lead / 1000.0,
    };
    let end = grid.at(last) - half + grid.line;
    let image = Image::read(tracks, mode, &grid, first, last);
    let lines = image.have.iter().filter(|h| **h).count();
    let from = tracks.first().map_or(0.0, |t| t.at);
    let keep = lines as f64 >= PART * mode.height as f64;
    let gap = image.have.iter().rposition(|h| *h).map_or(0, |l| l + 1) > lines;
    let f = keep.then(|| Found {
        kind: "picture",
        mode: format!("SSTV {}", mode.name),
        start: start.max(from),
        end,
        text: None,
        detail: serde_json::json!({
            "width": mode.width,
            "height": mode.height,
            "lines": lines,
            // Not only the end is missing.
            "gaps": gap,
        }),
        picture: crate::sstv::png(&image.rgb, mode.width as u32, mode.height as u32),
    });
    Some((f, start, end))
}

/// Whether the lines with `Cb` are the even ones of a Robot 36 picture. They
/// should be the odd ones, but a line may have been lost.
fn swapped(tracks: &[Track], mode: &Mode, grid: &Grid, first: i64, last: i64) -> bool {
    let mut tone = [(0.0, 0.0); 2];
    for &(holds, ..) in mode.channels {
        let Holds::Either(from, len) = holds else {
            continue;
        };
        for n in first..=last {
            let t = grid.at(n) + (from + 1.0 - mode.sync / 2.0) / 1000.0;
            if let Some(f) = freq(tracks, t, (len - 1.5) / 1000.0) {
                let side = &mut tone[(n - first) as usize % 2];
                *side = (side.0 + f, side.1 + 1.0);
            }
        }
    }
    let [even, odd] = tone.map(|(sum, n): (f64, f64)| sum / n.max(1.0));
    even > odd + 200.0
}

/// How much brighter or darker than the rows above and below a colour of a
/// pixel may be, before it is taken for a click in the audio.
const SPECK: i32 = 48;

struct Image {
    rgb: Vec<u8>,
    /// Which rows came.
    have: Vec<bool>,
}

impl Image {
    /// Take out the specks that clicks in the audio leave: single rows that
    /// stand out against both the one above and the one below. A click hits
    /// the time of one colour; what stands out in more is in the picture.
    fn despeckle(&mut self, width: usize) {
        let row = width * 3;
        let old = self.rgb.clone();
        for y in 1..self.have.len().saturating_sub(1) {
            if !(self.have[y - 1] && self.have[y] && self.have[y + 1]) {
                continue;
            }
            for pixel in (y * row..(y + 1) * row).step_by(3) {
                let mut out = (pixel..pixel + 3).filter_map(|i| {
                    let [up, v, down] = [old[i - row], old[i], old[i + row]].map(i32::from);
                    let (a, b) = (v - up, v - down);
                    (a.abs() > SPECK && b.abs() > SPECK && (a > 0) == (b > 0))
                        .then_some((i, ((up + down) / 2) as u8))
                });
                if let (Some((i, v)), None) = (out.next(), out.next()) {
                    self.rgb[i] = v;
                }
            }
        }
    }

    fn read(tracks: &[Track], mode: &Mode, grid: &Grid, first: i64, last: i64) -> Self {
        let (w, h) = (mode.width, mode.height);
        let mut rgb = vec![96; w * h * 3];
        let mut have = vec![false; h];
        // Robot 36 sends one colour with each line; the other is the last.
        let mut colour = [vec![None; w], vec![None; w]];
        let swapped = usize::from(swapped(tracks, mode, grid, first, last));
        for n in 0..mode.lines().min((last - first + 1).max(0) as usize) {
            let sync = grid.at(first + n as i64) - mode.sync / 2000.0;
            let stretch = grid.line / (mode.line / 1000.0);
            let mut plain = [vec![None; w], vec![None; w], vec![None; w]];
            let mut got = 0;
            for &(holds, from, len) in mode.channels {
                let at = |ms: f64| sync + ms / 1000.0 * stretch;
                let pixel = len / w as f64;
                // A shorter stretch than this is mostly noise.
                let wide = pixel.max(0.4);
                let read: Vec<Option<f64>> = (0..w)
                    .map(|x| {
                        let middle = from + (x as f64 + 0.5) * pixel;
                        let f = freq(tracks, at(middle - wide / 2.0), wide / 1000.0)?;
                        Some(((f - 1500.0) / 800.0 * 255.0).clamp(0.0, 255.0))
                    })
                    .collect();
                got += read.iter().flatten().count();
                match holds {
                    Holds::Rgb(c) | Holds::Y(c) => plain[c] = read,
                    Holds::Cr => colour[0] = read,
                    Holds::Cb => colour[1] = read,
                    Holds::Either(..) => colour[(n + swapped) % 2] = read,
                }
            }
            if got * 2 < w * mode.channels.len() {
                continue;
            }
            let colours = matches!(mode.channels[0].0, Holds::Rgb(_));
            for row in 0..mode.rows {
                let y = n * mode.rows + row;
                have[y] = true;
                for x in 0..w {
                    let p = if colours {
                        [0, 1, 2].map(|c| plain[c][x].unwrap_or(96.0))
                    } else {
                        let cr = colour[0][x].unwrap_or(127.5) - 127.5;
                        let cb = colour[1][x].unwrap_or(127.5) - 127.5;
                        let l = plain[row][x].unwrap_or(96.0);
                        [l + 1.4 * cr, l - 0.71 * cr - 0.33 * cb, l + 1.78 * cb]
                    };
                    for (c, v) in p.into_iter().enumerate() {
                        rgb[(y * w + x) * 3 + c] = v.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        let mut image = Image { rgb, have };
        image.despeckle(w);
        image
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use slowrx::__test_support as sim;
    use slowrx::SstvMode;

    fn mode(name: &str) -> &'static Mode {
        MODES.iter().find(|m| m.name == name).unwrap()
    }

    /// A tone that changes in frequency, at 8 kHz.
    #[derive(Default)]
    struct Tone {
        out: Vec<f32>,
        angle: f64,
        t: f64,
    }

    impl Tone {
        fn send(&mut self, hz: f64, ms: f64) {
            self.t += ms / 1000.0;
            while (self.out.len() as f64) < self.t * 8000.0 {
                self.angle += 2.0 * std::f64::consts::PI * hz / 8000.0;
                self.out.push(self.angle.sin() as f32 * 0.3);
            }
        }
    }

    /// Four colours, one in each quarter, less bright to the right.
    fn card(x: usize, y: usize) -> [f64; 3] {
        let v = 255.0 - 60.0 * x as f64 / 320.0;
        match (x < 160, y < 128) {
            (true, true) => [v, 20.0, 20.0],
            (false, true) => [20.0, v, 20.0],
            (true, false) => [20.0, 20.0, v],
            (false, false) => [v, v, 20.0],
        }
    }

    /// A picture in a mode that sends red, green and blue, with its start
    /// code, which ends at 0.91 s.
    pub fn sent(name: &str) -> Vec<f32> {
        let m = mode(name);
        let mut s = Tone::default();
        for (hz, ms) in [
            (1900.0, 300.0),
            (1200.0, 10.0),
            (1900.0, 300.0),
            (1200.0, 30.0),
        ] {
            s.send(hz, ms);
        }
        for i in 0..7 {
            s.send(if m.code >> i & 1 == 1 { 1100.0 } else { 1300.0 }, 30.0);
        }
        let odd = m.code.count_ones() % 2 == 1;
        s.send(if odd { 1100.0 } else { 1300.0 }, 30.0);
        s.send(1200.0, 30.0);
        if m.lead > 0.0 {
            s.send(1200.0, 9.0);
        }
        for y in 0..m.height {
            // What a line holds, by time.
            let mut at: Vec<(f64, f64, Option<usize>)> = vec![(0.0, m.sync, None)];
            for &(holds, from, len) in m.channels {
                let Holds::Rgb(c) = holds else { panic!() };
                at.push((from, len, Some(c)));
            }
            at.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut t = at[0].0.min(m.sync - m.lead.max(m.sync));
            if m.lead > 0.0 {
                t = 9.0 - m.lead;
            }
            let end = t + m.line;
            for (from, len, c) in at {
                s.send(1500.0, from - t);
                match c {
                    None => s.send(1200.0, len),
                    Some(c) => {
                        for x in 0..320 {
                            s.send(1500.0 + card(x, y)[c] / 255.0 * 800.0, len / 320.0);
                        }
                    }
                }
                t = from + len;
            }
            s.send(1500.0, end - t);
        }
        s.out
    }

    /// Hiss and clicks, as FM near its threshold has them.
    pub fn noisy(x: &mut [f32], hiss: f32) {
        let mut seed = 1u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 * 2.0 - 1.0
        };
        for v in x {
            *v += next() * hiss;
            if next() > 0.998 {
                *v += 0.8;
            }
        }
    }

    pub fn pixels(f: &Found) -> (usize, Vec<u8>) {
        let d = png::Decoder::new(std::io::Cursor::new(f.picture.as_ref().unwrap()));
        let mut r = d.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let i = r.next_frame(&mut buf).unwrap();
        (i.width as usize, buf)
    }

    /// Mean difference from the card, over the rows `from..to`.
    fn off(f: &Found, from: usize, to: usize) -> f64 {
        let (w, rgb) = pixels(f);
        let mut sum = 0.0;
        for y in from..to {
            for x in 0..w {
                let want = card(x, y);
                for c in 0..3 {
                    sum += (rgb[(y * w + x) * 3 + c] as f64 - want[c]).abs();
                }
            }
        }
        sum / ((to - from) * w * 3) as f64
    }

    fn cut(x: &[f32], parts: &[(f64, f64)]) -> Vec<Track> {
        let i = |t: f64| ((t * 8000.0) as usize).min(x.len());
        parts
            .iter()
            .map(|&(a, b)| Track::new(100.0 + i(a) as f64 / 8000.0, &x[i(a)..i(b)], 8000).unwrap())
            .collect()
    }

    fn only(found: Vec<Found>) -> Found {
        assert_eq!(
            found.len(),
            1,
            "{:?}",
            found.iter().map(|f| (&f.mode, &f.detail))
        );
        found.into_iter().next().unwrap()
    }

    #[test]
    fn a_weak_picture_cut_into_recordings_is_put_together() {
        for name in ["Scottie 2", "Wraase SC2-120", "Martin 1"] {
            let mut x = vec![0.0; 8000];
            x.extend(sent(name));
            noisy(&mut x, 0.1);
            let end = x.len() as f64 / 8000.0;
            let all = cut(&x, &[(0.0, 12.0), (14.0, 41.3), (43.0, end)]);
            let f = only(pictures(all, &[]));
            assert_eq!(f.mode, format!("SSTV {name}"));
            assert!((f.start - 101.0).abs() < 0.05, "{name}: {}", f.start);
            assert!((f.end - 100.0 - end).abs() < 0.3, "{name}: {}", f.end);
            // Two pauses, 3.7 s together.
            let lines = f.detail["lines"].as_f64().unwrap();
            let missing = (256.0 - lines) * mode(name).line / 1000.0;
            assert!((3.0..4.5).contains(&missing), "{name}: {lines} lines");
            assert_eq!(f.detail["gaps"], true);
            // On both sides of the pauses it is the same picture.
            for (from, to) in [(0, 20), (200, 256)] {
                assert!(off(&f, from, to) < 25.0, "{name}: {}", off(&f, from, to));
            }
        }
    }

    #[test]
    fn a_picture_without_its_start_is_found() {
        let mut x = sent("Scottie 2");
        noisy(&mut x, 0.1);
        let end = x.len() as f64 / 8000.0;
        // It was on before the recording began: its last line is the last.
        let f = only(pictures(cut(&x, &[(20.0, end)]), &[]));
        let lines = f.detail["lines"].as_i64().unwrap();
        assert!((184..=188).contains(&lines), "{lines}");
        assert!(off(&f, 80, 256) < 25.0, "{}", off(&f, 80, 256));
        // The start code was lost: its first line is the first.
        let mut lost = x.clone();
        lost[..8000 * 9 / 10].fill(0.0);
        let f = only(pictures(cut(&lost, &[(0.0, end)]), &[]));
        assert!(f.detail["lines"].as_i64().unwrap() >= 255);
        assert!(off(&f, 0, 254) < 25.0, "{}", off(&f, 0, 254));
        assert!(heard(&lost, 8000, &[]));
        // One already known, and too little of one.
        assert_eq!(
            pictures(cut(&x, &[(0.0, end)]), &[(100.0, 100.0 + end)]),
            []
        );
        assert!(!heard(&x, 8000, &[(0.0, end)]));
        assert_eq!(pictures(cut(&x, &[(20.0, 28.0)]), &[]), []);
    }

    #[test]
    fn each_mode_has_its_layout() {
        // Red over blue, as other people's encoders send it.
        let card = |w: usize, h: usize| -> Vec<[u8; 3]> {
            (0..h * w)
                .map(|i| [[81, 240, 90], [41, 110, 240]][usize::from(i >= h * w / 2)])
                .collect()
        };
        use sim::mode_pd::encode_pd;
        use sim::mode_robot::encode_robot;
        use sim::mode_scottie::encode_scottie;
        let rgb = |w: usize, h: usize| -> Vec<[u8; 3]> {
            (0..h * w)
                .map(|i| [[250, 10, 10], [10, 10, 250]][usize::from(i >= h * w / 2)])
                .collect()
        };
        for (code, name, sound) in [
            (
                0x08,
                "Robot 36",
                encode_robot(SstvMode::Robot36, &card(320, 240)),
            ),
            (
                0x0C,
                "Robot 72",
                encode_robot(SstvMode::Robot72, &card(320, 240)),
            ),
            (0x5F, "PD 120", encode_pd(SstvMode::Pd120, &card(640, 496))),
            (
                0x3C,
                "Scottie 1",
                encode_scottie(SstvMode::Scottie1, &rgb(320, 256)),
            ),
            (
                0x28,
                "Martin 2",
                encode_scottie(SstvMode::Martin2, &rgb(320, 256)),
            ),
        ] {
            let mut x = sim::vis::synth_vis(code, 1.0);
            x.extend(sound);
            let mut out = Vec::new();
            let mut r = scanner_core::dsp::Resampler::new(11025.0, 8000.0, 3400.0, 600.0);
            r.process(&x, &mut out);
            let end = out.len() as f64 / 8000.0;
            let f = only(pictures(cut(&out, &[(0.0, 5.0), (6.0, end)]), &[]));
            assert_eq!(f.mode, format!("SSTV {name}"));
            let (w, p) = pixels(&f);
            let h = p.len() / w / 3;
            let at = |y: usize| &p[(y * w + w / 2) * 3..][..3];
            let (top, low) = (at(h / 8), at(h - 9));
            assert!(top[0] > 200 && top[1] < 60 && top[2] < 60, "{name} {top:?}");
            assert!(low[2] > 200 && low[0] < 60 && low[1] < 60, "{name} {low:?}");
        }
    }

    #[test]
    fn specks_go_and_thin_lines_stay() {
        let mut image = Image {
            rgb: vec![100; 2 * 3 * 5],
            have: vec![true; 5],
        };
        // A click in green, and a thin line.
        image.rgb[2 * 6 + 1] = 250;
        image.rgb[2 * 6 + 3..][..3].fill(250);
        image.despeckle(2);
        assert_eq!(image.rgb[2 * 6..][..6], [100, 100, 100, 250, 250, 250]);
    }

    #[test]
    fn other_sounds_are_no_picture() {
        let tone = |hz: f64, on: &dyn Fn(usize) -> bool| -> Vec<f32> {
            (0..8000 * 40)
                .map(|i| {
                    let v = (2.0 * std::f64::consts::PI * hz * i as f64 / 8000.0).sin();
                    if on(i) { v as f32 * 0.3 } else { 0.0 }
                })
                .collect()
        };
        let mut hiss = vec![0.0; 8000 * 40];
        noisy(&mut hiss, 0.5);
        for (what, x) in [
            ("a tone", tone(1200.0, &|_| true)),
            // Uneven, as a call sign is.
            (
                "Morse",
                tone(1200.0, &|i| {
                    0b1011_0100_1110_1001 >> (i / 520 % 16) & 1 == 1
                }),
            ),
            ("hiss", hiss),
            ("teleprinter", crate::unknown::tests::rtty(30)),
        ] {
            assert!(!heard(&x, 8000, &[]), "{what}");
        }
    }

    /// Reads the recordings in the folder `RECORDINGS`, those less than 30 s
    /// apart together, and writes what pictures they have to `PICTURES`:
    /// `cargo test --release -p scanner-decode real_recordings -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore = "needs recordings"]
    fn real_recordings() {
        let dir = std::path::PathBuf::from(std::env::var("RECORDINGS").unwrap());
        let to = std::env::var("PICTURES").map(std::path::PathBuf::from).ok();
        let (mut files, mut folders) = (Vec::new(), vec![dir]);
        while let Some(d) = folders.pop() {
            for p in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
                if p.is_dir() {
                    folders.push(p);
                } else if p.extension().is_some_and(|e| e == "wav") {
                    files.push(p);
                }
            }
        }
        // `144.6900_20261210T032820.175Z.wav`
        let mut all: Vec<(String, f64, std::path::PathBuf)> = files
            .into_iter()
            .filter_map(|p| {
                let stem = p.file_stem()?.to_str()?;
                let (mhz, time) = stem.split_once('_')?;
                let n = |a: usize, b: usize| time.get(a..b)?.parse::<f64>().ok();
                let day = n(4, 6)? * 31.0 + n(6, 8)?;
                let secs = ((day * 24.0 + n(9, 11)?) * 60.0 + n(11, 13)?) * 60.0;
                Some((mhz.into(), secs + n(13, 19)?, p.clone()))
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let (mut session, mut last) = (Vec::new(), None::<(String, f64)>);
        let read = |tracks: Vec<Track>, name: &str| {
            let started = std::time::Instant::now();
            for (i, f) in pictures(tracks, &[]).iter().enumerate() {
                println!("  {} {:.1} to {:.1} {}", f.mode, f.start, f.end, f.detail);
                if let (Some(to), Some(png)) = (&to, &f.picture) {
                    std::fs::write(to.join(format!("{name}-{i}.png")), png).unwrap();
                }
            }
            println!("  {:.2} s", started.elapsed().as_secs_f64());
        };
        let mut name = String::new();
        for (mhz, at, p) in all {
            let (rate, x) = scanner_store::wav::read(&p).unwrap();
            if last
                .as_ref()
                .is_some_and(|(m, t)| *m != mhz || at - t > 30.0)
            {
                read(std::mem::take(&mut session), &name);
            }
            if session.is_empty() {
                name = p.file_stem().unwrap().to_str().unwrap().into();
            }
            let secs = x.len() as f64 / rate as f64;
            let t = Track::new(at, &x, rate).unwrap();
            let sign = signs(&t).map(|s| format!("{} {:.2}", s.mode.name, s.score));
            println!("{} {secs:.1} s {sign:?}", p.display());
            session.push(t);
            last = Some((mhz, at + secs));
        }
        read(session, &name);
    }
}
