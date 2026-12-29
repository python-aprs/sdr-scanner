//! How steady a signal's level is, which tells data from voice: a modem
//! sends at one level, and speech swings by 10 dB and more.

/// Length of a frame (s).
const FRAME: f64 = 0.02;
/// How far from the usual level a frame may be (dB).
const NEAR_DB: f32 = 6.0;

/// The share of 20 ms frames within 6 dB of the median, of those that aren't
/// silent, and the share that aren't. Silence is the squelch: the scanner
/// writes zeros while it is closed.
pub fn steadiness(samples: &[f32], rate: u32) -> (f64, f64) {
    let n = ((rate as f64 * FRAME) as usize).max(1);
    let db: Vec<f32> = samples
        .chunks_exact(n)
        .map(|c| c.iter().map(|v| v * v).sum::<f32>() / n as f32)
        .collect();
    let frames = db.len();
    let mut db: Vec<f32> = db
        .into_iter()
        .filter(|&p| p > 1e-8)
        .map(|p| 10.0 * p.log10())
        .collect();
    if db.is_empty() {
        return (0.0, 0.0);
    }
    db.sort_by(f32::total_cmp);
    let median = db[db.len() / 2];
    let near = db
        .iter()
        .filter(|&&d| (d - median).abs() <= NEAR_DB)
        .count();
    (
        near as f64 / db.len() as f64,
        db.len() as f64 / frames as f64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_is_steady_and_syllables_are_not() {
        let rate = 8000;
        let tone = |i: usize| (i as f32 * 0.7).sin() * 0.3;
        let steady: Vec<f32> = (0..rate as usize * 4).map(tone).collect();
        assert_eq!(steadiness(&steady, rate), (1.0, 1.0));
        // On and off four times a second, 20 dB apart.
        let speech: Vec<f32> = (0..rate as usize * 4)
            .map(|i| tone(i) * if i / 1000 % 2 == 0 { 1.0 } else { 0.1 })
            .collect();
        assert!(steadiness(&speech, rate).0 < 0.7);
        // Half of it squelched.
        let mut half = steady;
        half[..rate as usize * 2].fill(0.0);
        assert_eq!(steadiness(&half, rate), (1.0, 0.5));
        assert_eq!(steadiness(&[], rate), (0.0, 0.0));
    }
}
