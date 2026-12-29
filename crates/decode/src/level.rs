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

/// How far below the loudest a frame may be to be part of a transmission
/// (dB); below is a pause, with whatever noise is in it.
const PAUSE_DB: f32 = 20.0;

/// The same for a recording of several transmissions, pauses between them
/// left out, and how long they are together (s).
pub fn steadiness_between_pauses(samples: &[f32], rate: u32) -> (f64, f64) {
    let n = ((rate as f64 * FRAME) as usize).max(1);
    let mut db: Vec<f32> = samples
        .chunks_exact(n)
        .map(|c| c.iter().map(|v| v * v).sum::<f32>() / n as f32)
        .filter(|&p| p > 1e-8)
        .map(|p| 10.0 * p.log10())
        .collect();
    db.sort_by(f32::total_cmp);
    let Some(&loud) = db.get(db.len() * 9 / 10) else {
        return (0.0, 0.0);
    };
    let sent = &db[db.partition_point(|&d| d < loud - PAUSE_DB)..];
    let median = sent[sent.len() / 2];
    let near = sent.iter().filter(|&&d| (d - median).abs() <= NEAR_DB);
    (
        near.count() as f64 / sent.len() as f64,
        sent.len() as f64 * FRAME,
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
        // Pauses with a little noise in them don't count, syllables do.
        let mut overs: Vec<f32> = (0..rate as usize * 4).map(tone).collect();
        overs[8000..20_000].iter_mut().for_each(|v| *v *= 0.01);
        let (steady, secs) = steadiness_between_pauses(&overs, rate);
        assert!(
            steady == 1.0 && (secs - 2.5).abs() < 0.05,
            "{steady} {secs}"
        );
        let speech: Vec<f32> = (0..rate as usize * 4)
            .map(|i| tone(i) * if i / 1000 % 2 == 0 { 1.0 } else { 0.2 })
            .collect();
        assert!(steadiness_between_pauses(&speech, rate).0 < 0.7);
        assert_eq!(steadiness_between_pauses(&[], rate), (0.0, 0.0));
    }
}
