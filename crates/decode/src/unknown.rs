//! Tells data that no decoder knows from everything else that is steady:
//! voice swings in level, an empty carrier hisses evenly over the whole
//! band, and tones, hum, Morse and DTMF stay the same from one moment to the
//! next.
//!
//! Measured on seven voice recordings and on made-up signals: RTTY, MFSK,
//! Olivia, MT63, PSK125, 1200 baud FSK, VARA, Modem73 and pictures all pass.
//! PSK31 doesn't: it is so narrow that it looks like a tone.

use rustfft::FftPlanner;
use rustfft::num_complex::Complex32;

/// Length of a frame levels are measured in (s).
const FRAME: f64 = 0.02;
/// Further below the loudest than this is a pause (dB).
const PAUSE_DB: f32 = 20.0;
/// The share of frames within 6 and 3 dB of the usual level: data has at
/// least 0.99 and 0.90, voice came to 0.93 and 0.85.
const STEADY: [(f32, f64); 2] = [(6.0, 0.95), (3.0, 0.88)];
/// How even the spectrum may be (geometric over arithmetic mean): hiss has
/// 0.96, VARA the most of the others with 0.21.
const EVEN: f32 = 0.7;
/// How alike spectra 32 ms apart may be, on a scale to 1: tones are at 1.00,
/// data at 0.85 at most.
const ALIKE: f32 = 0.95;
/// Shorter is not worth listing (s).
const MIN_SECS: f64 = 4.0;

/// Something that sounds like data.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Unknown {
    /// How long it was sent for, pauses left out (s).
    pub secs: f64,
    /// Where nine tenths of its power are (Hz).
    pub low_hz: f64,
    pub high_hz: f64,
}

pub fn look(samples: &[f32], rate: u32) -> Option<Unknown> {
    let n = ((rate as f64 * FRAME) as usize).max(1);
    let db: Vec<f32> = samples
        .chunks_exact(n)
        .map(|c| c.iter().map(|v| v * v).sum::<f32>() / n as f32)
        .map(|p| 10.0 * p.max(1e-20).log10())
        .collect();
    let mut heard: Vec<f32> = db.iter().copied().filter(|&d| d > -80.0).collect();
    heard.sort_by(f32::total_cmp);
    let quiet = heard.get(heard.len() * 9 / 10)? - PAUSE_DB;
    let sent = &heard[heard.partition_point(|&d| d < quiet)..];
    let secs = sent.len() as f64 * FRAME;
    let usual = sent[sent.len() / 2];
    let steady = STEADY.iter().all(|&(within, share)| {
        let near = sent.iter().filter(|&&d| (d - usual).abs() <= within);
        near.count() as f64 >= share * sent.len() as f64
    });
    if secs < MIN_SECS || !steady {
        return None;
    }

    // Spectra of 32 ms, one half over the next, where something was sent.
    let len = (rate as usize * 32 / 1000).max(16);
    let hz = rate as f64 / len as f64;
    let (lo, hi) = ((250.0 / hz) as usize, (3500.0 / hz) as usize);
    let hi = hi.min(len / 2);
    let window: Vec<f32> = (0..len)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / len as f32).cos())
        .collect();
    let fft = FftPlanner::new().plan_fft_forward(len);
    let mut buf = vec![Complex32::default(); len];
    let mut sum = vec![0f64; hi - lo];
    let mut before: [Option<Vec<f32>>; 2] = [None, None];
    let mut alike = Vec::new();
    for at in (0..samples.len().saturating_sub(len)).step_by(len / 2) {
        let on = |i: usize| db.get(i / n).is_some_and(|&d| d >= quiet);
        let spectrum = (on(at) && on(at + len - 1)).then(|| {
            for (b, (x, w)) in buf.iter_mut().zip(samples[at..].iter().zip(&window)) {
                *b = Complex32::new(x * w, 0.0);
            }
            fft.process(&mut buf);
            let mut s: Vec<f32> = buf[lo..hi].iter().map(|c| c.norm_sqr()).collect();
            sum.iter_mut().zip(&s).for_each(|(a, &p)| *a += p as f64);
            let all = s.iter().sum::<f32>().max(1e-20);
            s.iter_mut().for_each(|p| *p = (*p / all).sqrt());
            s
        });
        if let (Some(a), Some(b)) = (&before[0], &spectrum) {
            alike.push(a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>());
        }
        before = [before[1].take(), spectrum];
    }
    alike.sort_by(f32::total_cmp);
    let all: f64 = sum.iter().sum();
    if *alike.get(alike.len() / 2)? > ALIKE || all <= 0.0 {
        return None;
    }
    let bins = sum.len() as f64;
    let mean_ln = sum.iter().map(|p| (p / all + 1e-9).ln()).sum::<f64>() / bins;
    if (mean_ln.exp() * bins) as f32 > EVEN {
        return None;
    }
    let edge = |share: f64| {
        let mut so_far = 0.0;
        let i = sum.iter().position(|p| {
            so_far += p / all;
            so_far >= share
        });
        (lo + i.unwrap_or(0)) as f64 * hz
    };
    Some(Unknown {
        secs,
        low_hz: edge(0.05),
        high_hz: edge(0.95) + hz,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::f64::consts::TAU;

    const RATE: u32 = 8000;

    fn random(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (*seed >> 8) as f32 / (1u32 << 24) as f32
    }

    /// Tones of `f(k)` Hz for `len` samples each, with a little noise.
    fn tones(len: usize, secs: usize, mut f: impl FnMut(usize) -> f64) -> Vec<f32> {
        let (mut ph, mut seed) = (0.0f64, 9);
        let mut hz = 0.0;
        (0..secs * RATE as usize)
            .map(|i| {
                if i % len == 0 {
                    hz = f(i / len);
                }
                ph += TAU * hz / RATE as f64;
                let tone = if hz > 0.0 {
                    0.14 * ph.sin() as f32
                } else {
                    0.0
                };
                tone + 0.004 * (random(&mut seed) - 0.5)
            })
            .collect()
    }

    /// Radio teletype: 45 baud, 170 Hz shift.
    pub(crate) fn rtty(secs: usize) -> Vec<f32> {
        let mut seed = 3;
        tones(176, secs, |_| {
            if random(&mut seed) > 0.5 {
                1445.0
            } else {
                1275.0
            }
        })
    }

    #[test]
    fn data_is_told_from_other_steady_sounds() {
        let r = look(&rtty(10), RATE).expect("RTTY");
        assert!((r.secs - 10.0).abs() < 0.1, "{r:?}");
        assert!(r.low_hz > 1150.0 && r.high_hz < 1600.0, "{r:?}");
        let mut seed = 5;
        let mfsk = tones(512, 10, |_| {
            1000.0 + 15.625 * (random(&mut seed) * 16.0).floor() as f64
        });
        assert!(look(&mfsk, RATE).is_some(), "MFSK16");
        // With pauses between transmissions.
        let mut overs = rtty(10);
        overs[24_000..40_000].fill(0.0);
        assert!((look(&overs, RATE).unwrap().secs - 8.0).abs() < 0.1);

        assert_eq!(look(&rtty(3), RATE), None, "too short");
        assert_eq!(look(&tones(80_000, 10, |_| 1000.0), RATE), None, "a tone");
        let morse = tones(480, 10, |k| if k % 4 < 3 { 800.0 } else { 0.0 });
        assert_eq!(look(&morse, RATE), None, "Morse");
        let hiss: Vec<f32> = (0..80_000)
            .map(|_| 0.2 * (random(&mut seed) - 0.5))
            .collect();
        assert_eq!(look(&hiss, RATE), None, "hiss");
        let syllables: Vec<f32> = (rtty(10).iter().enumerate())
            .map(|(i, v)| v * if i / 1500 % 2 == 0 { 1.0 } else { 0.4 })
            .collect();
        assert_eq!(look(&syllables, RATE), None, "swings like speech");
        assert_eq!(look(&[], RATE), None);
        assert_eq!(look(&[0.0; 80_000], RATE), None);
    }

    /// What recordings on disk look like to it:
    ///
    ///     RECORDINGS="a.wav b.wav" cargo test -p scanner-decode -- --ignored
    #[test]
    #[ignore = "needs recordings"]
    fn recordings() {
        for f in std::env::var("RECORDINGS").unwrap().split_whitespace() {
            let (rate, x) = scanner_store::wav::read(f.as_ref()).unwrap();
            eprintln!("{f}: {:?}", look(&x, rate));
        }
    }
}
