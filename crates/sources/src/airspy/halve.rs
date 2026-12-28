//! Halving the sample rate of a live stream.
//!
//! An Airspy R2 offers 10 or 2.5 MS/s, and a 4 MHz band fits neither well:
//! 2.5 is too narrow, and scanning 10 is more than a Raspberry Pi 4 manages.
//! A half-band filter in front of the ring gives the scanner 5 MS/s, for much
//! less work than the bigger FFTs would take.

use num_complex::Complex32;
use std::f64::consts::PI;

/// Filter taps on each side of the centre that are not zero.
const SIDE: usize = 14;
/// Kaiser window shape, for about 80 dB of stopband.
const BETA: f64 = 8.3;
/// Output samples worked on at a time, to stay in the L1 cache.
const RUN: usize = 512;

/// Half-band low-pass filter that keeps every second sample.
///
/// Flat to 0.2 of the input rate either side of the centre, and what would
/// fold onto that part is about 80 dB down.
pub struct Halver {
    /// Taps 1, 3, 5, ... from the centre (every even one is zero, the centre
    /// one is 0.5).
    taps: [f32; SIDE],
    /// Even and odd input samples still needed. The filter runs over the even
    /// ones; the odd ones hold its centre.
    even: Vec<Complex32>,
    odd: Vec<Complex32>,
    /// The last input sample, when an odd number has come in.
    left: Option<Complex32>,
}

impl Default for Halver {
    fn default() -> Self {
        let mut taps = [0f64; SIDE];
        let half = (2 * SIDE) as f64;
        for (j, t) in taps.iter_mut().enumerate() {
            let n = (2 * j + 1) as f64;
            let window = bessel_i0(BETA * (1.0 - (n / half).powi(2)).sqrt()) / bessel_i0(BETA);
            *t = (PI * n / 2.0).sin() / (PI * n) * window;
        }
        // Unity gain at the centre: the side taps add up to the other half.
        let sum: f64 = 2.0 * taps.iter().sum::<f64>();
        Halver {
            taps: taps.map(|t| (t * 0.5 / sum) as f32),
            even: vec![Complex32::default(); 2 * SIDE - 1],
            odd: vec![Complex32::default(); SIDE],
            left: None,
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

impl Halver {
    /// Filter `input` and append one sample to `out` for every two.
    pub fn process(&mut self, input: &[Complex32], out: &mut Vec<Complex32>) {
        let mut input = input;
        if let (Some(a), [b, rest @ ..]) = (self.left, input) {
            self.even.push(a);
            self.odd.push(*b);
            self.left = None;
            input = rest;
        }
        let pairs = input.chunks_exact(2);
        if let [last] = pairs.remainder() {
            self.left = Some(*last);
        }
        self.even.extend(pairs.clone().map(|p| p[0]));
        self.odd.extend(pairs.map(|p| p[1]));

        let n = self.even.len() - (2 * SIDE - 1);
        let mut acc = [Complex32::default(); RUN];
        for at in (0..n).step_by(RUN) {
            let len = RUN.min(n - at);
            let acc = &mut acc[..len];
            for (a, c) in acc.iter_mut().zip(&self.odd[at..at + len]) {
                *a = c * 0.5;
            }
            for (j, &t) in self.taps.iter().enumerate() {
                let before = &self.even[at + SIDE - 1 - j..][..len];
                let after = &self.even[at + SIDE + j..][..len];
                for ((a, x), y) in acc.iter_mut().zip(before).zip(after) {
                    *a += (x + y) * t;
                }
            }
            out.extend_from_slice(acc);
        }
        self.even.drain(..n);
        self.odd.drain(..n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Level (dB) of a tone at `f` of the input rate after halving.
    fn response(f: f64) -> f64 {
        let x: Vec<Complex32> = (0..8192)
            .map(|i| Complex32::from_polar(1.0, (2.0 * PI * (f * i as f64).fract()) as f32))
            .collect();
        let mut y = Vec::new();
        Halver::default().process(&x, &mut y);
        assert_eq!(y.len(), 4096);
        let y = &y[64..];
        let p = y.iter().map(|v| v.norm_sqr() as f64).sum::<f64>() / y.len() as f64;
        10.0 * p.log10()
    }

    #[test]
    fn flat_in_band_and_nothing_folds_in() {
        // At 10 MS/s: the 2 m band is within 2.0125 MHz of the centre.
        for k in 0..=40 {
            let f = 0.20125 * k as f64 / 40.0;
            for f in [f, -f] {
                assert!(response(f).abs() < 0.01, "{f}: {}", response(f));
                let folds = 0.5 - f.abs();
                assert!(response(folds) < -78.0, "{folds}: {}", response(folds));
                assert!(response(-folds) < -78.0);
            }
        }
    }

    #[test]
    fn frequency_and_sign_are_kept() {
        // A tone at +0.1 of the input rate is at +0.2 of the output rate.
        let x: Vec<Complex32> = (0..4096)
            .map(|i| Complex32::from_polar(1.0, (2.0 * PI * (0.1 * i as f64).fract()) as f32))
            .collect();
        let mut y = Vec::new();
        Halver::default().process(&x, &mut y);
        for w in y[64..].windows(2) {
            let step = (w[1] * w[0].conj()).arg() as f64 / (2.0 * PI);
            assert!((step - 0.2).abs() < 1e-4, "{step}");
        }
    }

    #[test]
    fn transfer_sizes_do_not_matter() {
        let x: Vec<Complex32> = (0..5001)
            .map(|i| Complex32::new((i * 37 % 101) as f32, (i * 53 % 89) as f32))
            .collect();
        let mut whole = Vec::new();
        Halver::default().process(&x, &mut whole);
        assert_eq!(whole.len(), 2500);
        let mut h = Halver::default();
        let mut parts = Vec::new();
        let mut rest = &x[..];
        for len in [1usize, 1, 3, 0, 2, 1024, 7, 1500].into_iter().cycle() {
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
