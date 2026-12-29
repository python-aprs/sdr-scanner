//! From an Airspy's raw samples to IQ at half its usual rate.
//!
//! An Airspy R2 offers 10 or 2.5 MS/s, and a 4 MHz band fits neither well:
//! 2.5 is too narrow, and scanning 10 is more than a Raspberry Pi 4 manages.
//! The radio really sends 20 MS/s of real samples with the tuned frequency at
//! 5 MHz, which libairspy turns into IQ. On a Pi 4 that alone takes most of a
//! core, so instead of thinning its output, [`Halver`] takes the raw samples
//! and goes to 5 MS/s in one step.

use num_complex::Complex32;
use std::f64::consts::PI;

/// Real samples in for each IQ sample out.
pub const STEP: usize = 4;
/// Filter taps for each of the `STEP` input phases.
const TAPS: usize = 28;
/// Kaiser window shape, for about 80 dB of stopband.
const BETA: f64 = 8.3;
/// Output samples worked on at a time, to stay in the L1 cache.
const RUN: usize = 512;

/// Shifts the band at a quarter of the input rate to zero, low-passes it and
/// keeps one sample in four.
///
/// Flat to 0.1 of the input rate either side of the centre (0.4 of the output
/// rate), and what would fold onto that part is about 80 dB down. Levels and
/// the sense of the spectrum are the same as libairspy's.
pub struct Halver {
    /// Taps for each input phase, oldest sample first, with the sign of the
    /// frequency shift: phases 0 and 2 make I, 1 and 3 make Q.
    taps: [[f32; TAPS]; STEP],
    /// Input by phase, with the last `TAPS - 1` samples of earlier calls.
    phases: [Vec<f32>; STEP],
    /// Samples of an unfinished group of `STEP`.
    left: Vec<u16>,
}

impl Default for Halver {
    fn default() -> Self {
        let len = TAPS * STEP;
        let mid = (len - 1) as f64 / 2.0;
        let h: Vec<f64> = (0..len)
            .map(|p| {
                let t = p as f64 - mid;
                let window = bessel_i0(BETA * (1.0 - (t / mid).powi(2)).max(0.0).sqrt());
                (PI * t / STEP as f64).sin() / (PI * t) * window
            })
            .collect();
        let sum: f64 = h.iter().sum();
        // The shift by a quarter of the rate multiplies by 1, j, -1, -j.
        let sign = [1.0, 1.0, -1.0, -1.0];
        // The filter is symmetric, so in input order tap `STEP * m + r` meets
        // phase `r` of group `m`.
        let taps = std::array::from_fn(|r| {
            std::array::from_fn(|m| (sign[r] * h[STEP * m + r] / sum) as f32)
        });
        Halver {
            taps,
            phases: std::array::from_fn(|_| vec![0.0; TAPS - 1]),
            left: Vec::with_capacity(STEP),
        }
    }
}

/// Modified Bessel function of the first kind, order 0.
fn bessel_i0(x: f64) -> f64 {
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..60 {
        term *= (x / 2.0 / k as f64).powi(2);
        sum += term;
    }
    sum
}

/// Add `x` filtered with `taps` to `acc`.
fn fir(acc: &mut [f32], x: &[f32], taps: &[f32; TAPS]) {
    let n = acc.len();
    // Four taps at a time, so `acc` is loaded and stored less often.
    for (j, t) in taps.chunks_exact(4).enumerate() {
        let x = &x[4 * j..];
        let (a, b, c, d) = (&x[..n], &x[1..n + 1], &x[2..n + 2], &x[3..n + 3]);
        for k in 0..n {
            acc[k] += (a[k] * t[0] + b[k] * t[1]) + (c[k] * t[2] + d[k] * t[3]);
        }
    }
}

impl Halver {
    /// Take 12-bit samples (0 to 4095) and append the IQ samples they
    /// complete to `out`.
    pub fn process(&mut self, input: &[u16], out: &mut Vec<Complex32>) {
        let mut input = input;
        if !self.left.is_empty() {
            let (a, b) = input.split_at(input.len().min(STEP - self.left.len()));
            self.left.extend_from_slice(a);
            input = b;
            if self.left.len() < STEP {
                return;
            }
            let group = std::mem::take(&mut self.left);
            self.group(&group);
        }
        let whole = input.len() / STEP * STEP;
        self.group(&input[..whole]);
        self.left.extend_from_slice(&input[whole..]);

        let n = self.phases[0].len() - (TAPS - 1);
        out.reserve(n);
        for at in (0..n).step_by(RUN) {
            let len = RUN.min(n - at);
            let (mut re, mut im) = ([0f32; RUN], [0f32; RUN]);
            let (re, im) = (&mut re[..len], &mut im[..len]);
            fir(re, &self.phases[0][at..], &self.taps[0]);
            fir(re, &self.phases[2][at..], &self.taps[2]);
            fir(im, &self.phases[1][at..], &self.taps[1]);
            fir(im, &self.phases[3][at..], &self.taps[3]);
            out.extend(re.iter().zip(&*im).map(|(&re, &im)| Complex32 { re, im }));
        }
        for p in &mut self.phases {
            p.drain(..n);
        }
    }

    /// Sort whole groups of `STEP` samples into the phases.
    fn group(&mut self, x: &[u16]) {
        for (r, p) in self.phases.iter_mut().enumerate() {
            p.extend(
                x.chunks_exact(STEP)
                    .map(|g| (g[r] as f32 - 2048.0) * (1.0 / 2048.0)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IQ from a real tone at `f` of the input rate, near full scale.
    fn tone(f: f64) -> Vec<Complex32> {
        let x: Vec<u16> = (0..32768)
            .map(|i| (2048.0 + 2000.0 * (2.0 * PI * (f * i as f64).fract()).cos()).round() as u16)
            .collect();
        let mut y = Vec::new();
        Halver::default().process(&x, &mut y);
        assert_eq!(y.len(), 8192);
        y.split_off(TAPS)
    }

    /// Level (dB) relative to what a tone in the middle of the band gives.
    fn response(f: f64) -> f64 {
        let y = tone(f);
        let p = y.iter().map(|v| v.norm_sqr() as f64).sum::<f64>() / y.len() as f64;
        10.0 * (p / (1000.0f64 / 2048.0).powi(2)).log10()
    }

    #[test]
    fn flat_in_band_and_nothing_folds_in() {
        // At 20 MS/s: the 2 m band is within 2.0125 MHz of the centre at 5.
        let edge = 2.0125 / 20.0;
        for k in -20..=20 {
            let r = response(0.25 + edge * k as f64 / 20.0);
            assert!(r.abs() < 0.02, "{k}: {r}");
        }
        // Everything outside 2.9875 MHz would fold onto it, DC included.
        let stop = 2.9875 / 20.0;
        for k in 0..=40 {
            let f = (0.25 - stop) * k as f64 / 40.0;
            for f in [f, 0.5 - f] {
                let r = response(f);
                assert!(r < -72.0, "{f}: {r}");
            }
        }
    }

    #[test]
    fn spectrum_runs_the_same_way_as_libairspys() {
        // The radio's low IF is upside down: 1 MHz above 5 is 1 MHz below
        // the tuned frequency, or -0.2 of the output rate.
        let y = tone(0.25 + 1.0 / 20.0);
        for w in y.windows(2) {
            let step = (w[1] * w[0].conj()).arg() as f64 / (2.0 * PI);
            assert!((step + 0.2).abs() < 1e-3, "{step}");
        }
    }

    #[test]
    fn transfer_sizes_do_not_matter() {
        let x: Vec<u16> = (0..10_003).map(|i| (i * 37 % 4096) as u16).collect();
        let mut whole = Vec::new();
        Halver::default().process(&x, &mut whole);
        assert_eq!(whole.len(), 2500);
        let mut h = Halver::default();
        let mut parts = Vec::new();
        let mut rest = &x[..];
        for len in [1usize, 1, 3, 0, 2, 2048, 7, 1500].into_iter().cycle() {
            let (a, b) = rest.split_at(len.min(rest.len()));
            h.process(a, &mut parts);
            rest = b;
            if rest.is_empty() {
                break;
            }
        }
        assert_eq!(whole, parts);
    }
}
