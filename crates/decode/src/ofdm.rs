//! Tells VARA FM by its shape: every symbol starts with a copy of its end,
//! so that at one distance in time the signal looks like itself, in every
//! symbol at the same place.

use scanner_core::dsp::Resampler;

/// Rate this works at: a symbol is a whole number of samples.
const RATE: f64 = 24_000.0;
/// A symbol without the copy, and the copy (21.3 and 2.7 ms).
const SYMBOL: usize = 512;
const COPY: usize = 64;
const PERIOD: usize = SYMBOL + COPY;
/// Symbols looked at together (0.24 s).
const SYMBOLS: usize = 10;
/// How much more alike the copies are than the rest: VARA is at 0.6 to 1.0,
/// voice and other modes at 0.1 to 0.4.
const ALIKE: f32 = 0.5;
/// This many looks in a row (1.2 s) have to agree. Voice came to one.
const IN_A_ROW: usize = 5;

/// Whether there is VARA FM in a recording.
pub fn is_vara(samples: &[f32], rate: u32) -> bool {
    if rate < 8000 {
        return false;
    }
    let mut up = Resampler::new(rate as f64, RATE, 3_500.0, 1_000.0);
    let window = SYMBOLS * PERIOD;
    let mut buf: Vec<f32> = Vec::new();
    let mut row = 0;
    for chunk in samples.chunks(rate as usize) {
        up.process(chunk, &mut buf);
        let mut at = 0;
        while buf.len() - at >= window + PERIOD {
            row = if alike(&buf[at..at + window + PERIOD]) > ALIKE {
                row + 1
            } else {
                0
            };
            if row >= IN_A_ROW {
                return true;
            }
            at += window;
        }
        buf.drain(..at);
    }
    false
}

/// How much the signal is like itself one symbol later at the best place in
/// the symbol, above how much it is at the usual one: a steady tone is like
/// itself everywhere.
fn alike(x: &[f32]) -> f32 {
    let mut same = [0f32; PERIOD];
    let mut power = [0f32; PERIOD];
    for i in 0..SYMBOLS * PERIOD {
        let (a, b) = (x[i], x[i + SYMBOL]);
        same[i % PERIOD] += a * b;
        power[i % PERIOD] += (a * a + b * b) / 2.0;
    }
    if power.iter().sum::<f32>() / ((SYMBOLS * PERIOD) as f32) < 1e-6 {
        return 0.0;
    }
    let sum = |v: &[f32; PERIOD], i: usize| -> f32 { (i..i + COPY).map(|k| v[k % PERIOD]).sum() };
    let mut all: Vec<f32> = (0..PERIOD)
        .step_by(4)
        .map(|i| sum(&same, i) / sum(&power, i).max(1e-9))
        .collect();
    all.sort_by(f32::total_cmp);
    all[all.len() - 1] - all[all.len() / 2]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Noise, repeatable.
    pub fn noise(seed: u32) -> impl FnMut() -> f32 {
        let mut x = seed;
        move || {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 8) as f32 / (1 << 23) as f32 - 1.0
        }
    }

    /// Symbols of noise with a copy of their end first, at 8 kHz. A symbol
    /// there is 170.67 samples, so it is made at 24 kHz.
    pub fn symbols(secs: f64, copy: usize) -> Vec<f32> {
        let mut n = noise(5);
        let mut x = Vec::new();
        while x.len() < (secs * RATE) as usize {
            // Smooth enough to pass 8 kHz.
            let mut s: Vec<f32> = (0..SYMBOL).map(|_| n()).collect();
            for _ in 0..3 {
                let from = s.clone();
                for i in 0..SYMBOL {
                    let k = |d: usize| from[(i + d) % SYMBOL];
                    s[i] = (k(0) + k(1) + k(2) + k(3)) / 4.0;
                }
            }
            x.extend_from_slice(&s[SYMBOL - copy..]);
            x.extend_from_slice(&s);
        }
        let mut out = Vec::new();
        Resampler::new(RATE, 8000.0, 3_000.0, 1_000.0).process(&x, &mut out);
        out
    }

    #[test]
    fn copies_give_it_away() {
        let mut x = vec![0.0; 8000];
        x.extend(symbols(3.0, COPY));
        assert!(is_vara(&x, 8000));
        assert!(!is_vara(&symbols(3.0, 0), 8000));
        // Copies of another length of symbol.
        assert!(!is_vara(&symbols(3.0, 200), 8000));
        let tone: Vec<f32> = (0..24_000).map(|i| (i as f32 * 0.7).sin() * 0.3).collect();
        assert!(!is_vara(&tone, 8000));
        assert!(!is_vara(&vec![0.0; 24_000], 8000));
    }
}
