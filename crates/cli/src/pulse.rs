//! `scanner pulse`: watch an SDRplay radio's noise floor over time to find
//! short wideband jumps (such as a nearby transmitter overloading the front
//! end every few seconds) and see where they come from.
//!
//! For each centre frequency and gain step it prints one line per window
//! (noise floor, mean and peak level, clipping, overload events, strongest
//! bin), then a summary: the pulses it found (floor this many dB over the
//! step's median), their spacing, how much the level at the ADC rose, and
//! which part of the span rose most. A pulse that lifts one edge of the span
//! more than the other points at a source past that edge; one that lifts
//! everything evenly with no rise in level points at something before the
//! ADC (blocking, or noise conducted into the radio).

use num_complex::Complex32;
use scanner_core::psd::Welch;

/// Number of equal parts of the span reported in the summary.
pub const PARTS: usize = 8;

/// What one window measured.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// Seconds since the step started.
    pub t: f64,
    /// Median bin power over the middle 90 % of the span (dBFS per bin).
    pub floor_db: f32,
    /// The same median in each of [`PARTS`] parts of that middle span.
    pub parts_db: [f32; PARTS],
    /// Mean power and the largest |I| or |Q| (dBFS).
    pub rms_dbfs: f32,
    pub peak_dbfs: f32,
    /// Samples at full scale, per million.
    pub clip_ppm: f64,
    /// Overload events the radio reported during the window, and whether
    /// one was still in progress at its end.
    pub overloads: u64,
    pub overloaded: bool,
    /// Strongest bin: offset from the centre (Hz) and power (dBFS).
    pub top_hz: f64,
    pub top_db: f32,
}

const CLIP: f32 = 0.98;

/// Measures one window of samples.
pub struct Meter {
    fft: usize,
    rate: f64,
    /// Samples fed to the spectrum per window (the rest only count toward
    /// the level), to keep the cost down on a Pi.
    spectrum_budget: usize,
    welch: Welch,
    fed: usize,
    sum: f64,
    n: u64,
    peak: f32,
    clipped: u64,
}

impl Meter {
    pub fn new(fft: usize, rate: f64) -> Self {
        Meter {
            fft,
            rate,
            spectrum_budget: fft * 48,
            welch: Welch::new(fft),
            fed: 0,
            sum: 0.0,
            n: 0,
            peak: 0.0,
            clipped: 0,
        }
    }

    pub fn push(&mut self, x: &[Complex32]) {
        for s in x {
            self.sum += s.norm_sqr() as f64;
            let m = s.re.abs().max(s.im.abs());
            self.peak = self.peak.max(m);
            self.clipped += (m >= CLIP) as u64;
        }
        self.n += x.len() as u64;
        if self.fed < self.spectrum_budget {
            let k = x.len().min(self.spectrum_budget - self.fed);
            self.welch.push(&x[..k]);
            self.fed += k;
        }
    }

    /// Finish the window and start a new one.
    pub fn take(&mut self, t: f64, overloads: u64, overloaded: bool) -> Window {
        let spec = self.welch.spectrum_db();
        let n = spec.len();
        // Skip 5 % at each edge (the IF filter's skirts) and the DC bins.
        let lo = n / 20;
        let hi = n - n / 20;
        let dc = n / 2;
        let usable: Vec<(usize, f32)> = (lo..hi)
            .filter(|&k| k.abs_diff(dc) > 2)
            .map(|k| (k, spec[k]))
            .collect();
        let floor_db = median(usable.iter().map(|p| p.1).collect());
        let mut parts_db = [0f32; PARTS];
        let width = (hi - lo).div_ceil(PARTS);
        for (i, p) in parts_db.iter_mut().enumerate() {
            let a = lo + i * width;
            let b = (a + width).min(hi);
            *p = median(
                usable
                    .iter()
                    .filter(|q| q.0 >= a && q.0 < b)
                    .map(|q| q.1)
                    .collect(),
            );
        }
        let (top_k, top_db) = usable
            .iter()
            .copied()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((dc, f32::NAN));
        let bin = self.rate / self.fft as f64;
        let w = Window {
            t,
            floor_db,
            parts_db,
            rms_dbfs: db(self.sum / self.n.max(1) as f64),
            peak_dbfs: 20.0 * self.peak.max(1e-9).log10(),
            clip_ppm: self.clipped as f64 * 1e6 / self.n.max(1) as f64,
            overloads,
            overloaded,
            top_hz: (top_k as f64 - dc as f64) * bin,
            top_db,
        };
        *self = Meter::new(self.fft, self.rate);
        w
    }
}

fn db(p: f64) -> f32 {
    (10.0 * p.max(1e-30).log10()) as f32
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// A run of windows whose floor rose over the step's baseline.
#[derive(Debug, Clone, PartialEq)]
pub struct Pulse {
    pub start: f64,
    pub secs: f64,
    /// Largest floor rise (dB) and the level rise at that window (dB).
    pub rise_db: f32,
    pub rms_rise_db: f32,
    pub peak_dbfs: f32,
    pub overloads: u64,
    /// Floor rise in each part of the span at the pulse's worst window.
    pub parts_rise_db: [f32; PARTS],
    /// Strongest bin at the worst window.
    pub top_hz: f64,
    pub top_db: f32,
}

/// What a step's windows add up to.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub floor_db: f32,
    pub rms_dbfs: f32,
    pub parts_db: [f32; PARTS],
    pub pulses: Vec<Pulse>,
    /// Overload events in the whole step, and how many fell in a pulse.
    pub overloads: u64,
    pub overloads_in_pulses: u64,
}

impl Summary {
    /// Median spacing between pulse starts (s).
    pub fn period(&self) -> Option<f64> {
        if self.pulses.len() < 2 {
            return None;
        }
        let gaps: Vec<f32> = self
            .pulses
            .windows(2)
            .map(|p| (p[1].start - p[0].start) as f32)
            .collect();
        Some(median(gaps) as f64)
    }

    /// Mean floor rise in each part of the span over all pulses.
    pub fn parts_rise_db(&self) -> Option<[f32; PARTS]> {
        if self.pulses.is_empty() {
            return None;
        }
        let mut out = [0f32; PARTS];
        for p in &self.pulses {
            for (o, r) in out.iter_mut().zip(p.parts_rise_db) {
                *o += r / self.pulses.len() as f32;
            }
        }
        Some(out)
    }
}

/// Find the windows whose floor is `rise_db` over the median, joined into
/// pulses across gaps of one window.
pub fn summarize(ws: &[Window], rise_db: f32) -> Summary {
    let floor = median(ws.iter().map(|w| w.floor_db).collect());
    let rms = median(ws.iter().map(|w| w.rms_dbfs).collect());
    let mut parts_db = [0f32; PARTS];
    for (i, p) in parts_db.iter_mut().enumerate() {
        *p = median(ws.iter().map(|w| w.parts_db[i]).collect());
    }
    let hot: Vec<bool> = ws.iter().map(|w| w.floor_db - floor >= rise_db).collect();
    let mut pulses = Vec::new();
    let mut i = 0;
    while i < ws.len() {
        if !hot[i] {
            i += 1;
            continue;
        }
        let a = i;
        let mut b = i;
        let mut j = i + 1;
        while j < ws.len() && (hot[j] || (j + 1 < ws.len() && hot[j + 1])) {
            if hot[j] {
                b = j;
            }
            j += 1;
        }
        let run = &ws[a..=b];
        let worst = run
            .iter()
            .max_by(|x, y| x.floor_db.total_cmp(&y.floor_db))
            .unwrap();
        let step = if ws.len() > 1 { ws[1].t - ws[0].t } else { 0.0 };
        let mut parts_rise_db = [0f32; PARTS];
        for (k, r) in parts_rise_db.iter_mut().enumerate() {
            *r = worst.parts_db[k] - parts_db[k];
        }
        pulses.push(Pulse {
            start: ws[a].t,
            secs: ws[b].t - ws[a].t + step,
            rise_db: worst.floor_db - floor,
            rms_rise_db: worst.rms_dbfs - rms,
            peak_dbfs: run.iter().map(|w| w.peak_dbfs).fold(f32::MIN, f32::max),
            overloads: run.iter().map(|w| w.overloads).sum(),
            parts_rise_db,
            top_hz: worst.top_hz,
            top_db: worst.top_db,
        });
        i = b + 1;
    }
    let overloads = ws.iter().map(|w| w.overloads).sum();
    let overloads_in_pulses = pulses.iter().map(|p| p.overloads).sum();
    Summary {
        floor_db: floor,
        rms_dbfs: rms,
        parts_db,
        pulses,
        overloads,
        overloads_in_pulses,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, amp: f32, seed: &mut u64) -> Vec<Complex32> {
        let mut r = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            (*seed >> 11) as f32 / (1u64 << 53) as f32 - 0.5
        };
        (0..n).map(|_| Complex32::new(r(), r()) * amp).collect()
    }

    #[test]
    fn finds_a_periodic_floor_jump_and_its_side() {
        let rate = 2.0e6;
        let win = 0.1;
        let mut m = Meter::new(1024, rate);
        let mut ws = Vec::new();
        let mut seed = 7u64;
        for i in 0..200 {
            let t = i as f64 * win;
            let mut x = noise((rate * win) as usize, 0.001, &mut seed);
            // Every 5 s for 0.3 s: the floor jumps, more on the upper side.
            if (t % 5.0) < 0.3 - 1e-9 {
                let extra = noise(x.len(), 0.01, &mut seed);
                // Shift the extra noise up by fs/4 and low-pass it crudely
                // (a 4-tap average), so it lands mostly in the upper half.
                let mut acc = Complex32::default();
                for (k, (s, e)) in x.iter_mut().zip(&extra).enumerate() {
                    acc = acc * 0.75 + *e * 0.25;
                    let ph = Complex32::from_polar(1.0, std::f32::consts::FRAC_PI_2 * k as f32);
                    *s += acc * ph;
                }
            }
            m.push(&x);
            ws.push(m.take(t, 0, false));
        }
        let s = summarize(&ws, 3.0);
        assert_eq!(s.pulses.len(), 4, "{:?}", s.pulses);
        assert!((s.period().unwrap() - 5.0).abs() < 0.05);
        for p in &s.pulses {
            assert!((p.secs - 0.3).abs() < 0.05, "{p:?}");
            assert!(p.rise_db > 6.0, "{p:?}");
        }
        let parts = s.parts_rise_db().unwrap();
        let low: f32 = parts[..PARTS / 2].iter().sum();
        let high: f32 = parts[PARTS / 2..].iter().sum();
        assert!(high > low + 3.0, "{parts:?}");
    }

    #[test]
    fn quiet_stream_has_no_pulses() {
        let mut m = Meter::new(512, 1e6);
        let mut seed = 3u64;
        let ws: Vec<Window> = (0..50)
            .map(|i| {
                m.push(&noise(100_000, 0.01, &mut seed));
                m.take(i as f64 * 0.1, 0, false)
            })
            .collect();
        let s = summarize(&ws, 3.0);
        assert!(s.pulses.is_empty());
        assert!(s.period().is_none());
        assert!((s.rms_dbfs - db((0.01f64 * 0.01) / 6.0)).abs() < 1.0);
    }
}
