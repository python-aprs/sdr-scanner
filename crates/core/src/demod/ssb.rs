//! Single sideband voice (USB and LSB): one sideband filtered out of the
//! channel, shifted so the suppressed carrier sits at 0 Hz, real part as
//! audio, levelled by an AGC since SSB has no limiting.
//!
//! The extractor hands over the channel centred on the passband (see
//! [`Slot::passband_centre`]), so the carrier is `passband_offset` below
//! 0 Hz for USB and above for LSB. Both I and Q are resampled to the audio
//! rate through a low-pass the width of the passband, which takes out the
//! other sideband (the channelizer's filter has a wide transition band to
//! stay short), then a fixed shift puts the carrier at 0 Hz: the wanted
//! sideband lands on positive frequencies for USB and negative ones for
//! LSB, and the real part is the speech either way.

use super::{Demod, Input, Levels, SquelchGate};
use crate::config::Slot;
use crate::dsp::{Resampler, soft_limit};
use crate::scanner::ScannerConfig;
use num_complex::Complex32;
use std::f64::consts::PI;

/// How long audio keeps playing after the power squelch closes. SSB power
/// dips between words; without a hold every gap would be cut out, and the
/// recording would chop. Longer pauses (and the pre-roll) stay muted.
const AUDIO_HOLD_SECS: f64 = 0.6;

pub struct SsbVoice {
    /// I and Q to the audio rate, low-passed to the passband.
    re: Resampler,
    im: Resampler,
    /// Audio samples still to drop for the resamplers' group delay.
    skip: usize,
    /// Carrier shift at the audio rate: phase (turns) and step per sample.
    phase: f64,
    step: f64,
    gate: SquelchGate,
    agc: SsbAgc,
    levels: Levels,
    spur_spread_db: f32,
    /// Channel IQ samples of hold left (see [`AUDIO_HOLD_SECS`]).
    hold: usize,
    hold_len: usize,
    /// Audio samples released unmuted so far.
    played: u64,
    audio_rate: f64,
    /// Scratch for one block.
    i: Vec<f32>,
    q: Vec<f32>,
    ai: Vec<f32>,
    aq: Vec<f32>,
}

impl SsbVoice {
    pub fn new(slot: &Slot, rate: f64, cfg: &ScannerConfig) -> Self {
        let audio_rate = cfg.audio_rate as f64;
        // The passband is centred on 0 Hz here, half its width each side.
        // A 150 Hz transition costs ~40 taps per audio sample.
        let half = slot.bandwidth / 2.0;
        let transition = 150.0f64.min(audio_rate / 2.0 - half).max(50.0);
        let re = Resampler::new(rate, audio_rate, half + transition / 2.0, transition);
        let im = Resampler::new(rate, audio_rate, half + transition / 2.0, transition);
        SsbVoice {
            skip: re.delay_out().round() as usize,
            re,
            im,
            phase: 0.0,
            // The carrier is at -passband_offset; move it to 0 Hz.
            step: slot.passband_offset() / audio_rate,
            gate: SquelchGate::new(audio_rate),
            agc: SsbAgc::new(audio_rate),
            levels: Levels::new(cfg.audio_rate, cfg.spur_secs),
            spur_spread_db: cfg.spur_spread_db,
            hold: 0,
            hold_len: (AUDIO_HOLD_SECS * rate) as usize,
            played: 0,
            audio_rate,
            i: Vec::new(),
            q: Vec::new(),
            ai: Vec::new(),
            aq: Vec::new(),
        }
    }

    /// Gate one block of audio and level it into `audio`.
    fn release(&mut self, mut block: Vec<f32>, play: bool, audio: &mut Vec<f32>) {
        if play {
            self.played += block.len() as u64;
        }
        self.agc.process(&mut block, play);
        self.gate.apply(&mut block, play);
        self.levels.push(&block, play);
        audio.extend(block.iter().map(|&v| soft_limit(v)));
    }
}

impl Demod for SsbVoice {
    fn process(&mut self, input: &mut Input, open: bool, audio: &mut Vec<f32>) {
        let iq = input.iq();
        // Hold the squelch over the gaps between words.
        if open {
            self.hold = self.hold_len;
        } else {
            self.hold = self.hold.saturating_sub(iq.len());
        }
        let play = open || self.hold > 0;

        self.i.clear();
        self.q.clear();
        self.i.extend(iq.iter().map(|z| z.re));
        self.q.extend(iq.iter().map(|z| z.im));
        self.ai.clear();
        self.aq.clear();
        self.re.process(&self.i, &mut self.ai);
        self.im.process(&self.q, &mut self.aq);
        let n = self.ai.len().min(self.aq.len());
        let mut block = Vec::with_capacity(n);
        for k in 0..n {
            let rot = Complex32::from_polar(1.0, (2.0 * PI * self.phase) as f32);
            let z = Complex32::new(self.ai[k], self.aq[k]) * rot;
            self.phase = (self.phase + self.step).rem_euclid(1.0);
            block.push(z.re);
        }
        if self.skip > 0 {
            let k = self.skip.min(block.len());
            block.drain(..k);
            self.skip -= k;
        }
        if let Some((b, play)) = self.gate.push(block, play) {
            self.release(b, play, audio);
        }
    }

    fn flush(&mut self, audio: &mut Vec<f32>) {
        while let Some(b) = self.gate.pop_held() {
            self.release(b, false, audio);
        }
    }

    fn played_secs(&self) -> f64 {
        self.played as f64 / self.audio_rate
    }

    fn is_spur(&mut self) -> bool {
        self.levels.is_steady(self.spur_spread_db)
    }
}

/// Hang AGC for SSB: the gain follows the speech peaks down at once (a
/// 2 ms attack), holds through the gaps between words, then recovers at
/// 20 dB/s. The input level can be anywhere over a 100 dB range, from a
/// station at the noise floor to one next door, so unlike the FM
/// [`crate::dsp::Agc`] the gain is not capped at a fixed level. It is
/// capped by the noise instead: the quietest recent frames (the noise
/// between words) come out no louder than [`SsbAgc::NOISE_RMS`], so a weak
/// station is quieter than a strong one rather than buried in hiss turned
/// up to full scale.
pub struct SsbAgc {
    /// Peak envelope, linear.
    env: f32,
    attack_k: f32,
    /// Per-sample decay factor once the hold has run out.
    decay: f32,
    hold: usize,
    hold_len: usize,
    /// Noise level: the RMS of the quietest recent 20 ms frame, rising
    /// 3 dB/s so it forgets a quieter past. 0 before the first frame.
    floor: f32,
    floor_rise: f32,
    frame: usize,
    acc: f64,
    n: usize,
    /// Gain now, smoothed per sample (5 ms).
    gain: f32,
    gain_k: f32,
    /// Loudest sample so far, for the gain until the first frame is in.
    first_peak: f32,
}

impl SsbAgc {
    /// Speech peaks land here (-6 dBFS).
    pub const TARGET: f32 = 0.5;
    /// Most the noise between words is brought up to (RMS, about -26 dBFS).
    pub const NOISE_RMS: f32 = 0.05;
    const MAX_GAIN: f32 = 1e6;
    const HOLD_SECS: f64 = 0.5;
    const DECAY_DB_PER_S: f64 = 20.0;

    pub fn new(rate: f64) -> Self {
        let frame = ((0.02 * rate).round() as usize).max(1);
        SsbAgc {
            env: 0.0,
            attack_k: (1.0 - (-1.0 / (0.002 * rate)).exp()) as f32,
            decay: 10f64.powf(-Self::DECAY_DB_PER_S / 20.0 / rate) as f32,
            hold: 0,
            hold_len: (Self::HOLD_SECS * rate) as usize,
            floor: 0.0,
            floor_rise: 10f32.powf(3.0 / 20.0 / (rate / frame as f64) as f32),
            frame,
            acc: 0.0,
            n: 0,
            gain: 0.0,
            gain_k: (1.0 - (-1.0 / (0.005 * rate)).exp()) as f32,
            first_peak: 0.0,
        }
    }

    /// Level `buf` in place. `adapt` is false for muted audio: the noise
    /// floor still learns from it (it is the noise), the peak envelope
    /// does not.
    pub fn process(&mut self, buf: &mut [f32], adapt: bool) {
        for v in buf.iter_mut() {
            let x = *v;
            self.acc += x as f64 * x as f64;
            self.n += 1;
            if self.n == self.frame {
                let rms = (self.acc / self.n as f64).sqrt() as f32;
                self.floor = if self.floor == 0.0 || rms < self.floor {
                    rms
                } else {
                    self.floor * self.floor_rise
                };
                (self.acc, self.n) = (0.0, 0);
            }
            if adapt {
                let a = x.abs();
                if a > self.env {
                    self.env += (a - self.env) * self.attack_k;
                    self.hold = self.hold_len;
                } else if self.hold > 0 {
                    self.hold -= 1;
                } else {
                    self.env *= self.decay;
                }
            }
            // Gain for the peaks, no more than the noise allows.
            let mut want = Self::MAX_GAIN;
            if self.env > 0.0 {
                want = want.min(Self::TARGET / self.env);
            }
            if self.floor > 0.0 {
                want = want.min(Self::NOISE_RMS / self.floor);
            } else {
                self.first_peak = self.first_peak.max(x.abs());
                if self.first_peak > 0.0 {
                    want = want.min(Self::TARGET / self.first_peak);
                }
            }
            if self.gain == 0.0 {
                self.gain = want;
            } else if want < self.gain {
                // Down fast: the attack already shaped the envelope.
                self.gain = want;
            } else {
                self.gain += (want - self.gain) * self.gain_k;
            }
            *v = x * self.gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Mode, SlotOrigin};

    fn slot(mode: Mode) -> Slot {
        Slot {
            freq: 0.0,
            bandwidth: 2700.0,
            deviation: 0.0,
            mode,
            priority: false,
            locked_out: false,
            record: true,
            transcribe: false,
            wide_audio: false,
            decode: true,
            name: None,
            origin: SlotOrigin::Listed,
            pair: None,
            sites: Vec::new(),
        }
    }

    /// Channel IQ (centred on the passband) for audio tones `tones` (Hz,
    /// amplitude) sent on `mode`, plus a 1 kHz tone of amplitude `wrong`
    /// on the other sideband that must not come through.
    fn channel_iq(
        mode: Mode,
        rate: f64,
        secs: f64,
        tones: &[(f64, f32)],
        wrong: f32,
    ) -> Vec<Complex32> {
        let s = slot(mode);
        let sign = if mode == Mode::Usb { 1.0 } else { -1.0 };
        let n = (rate * secs) as usize;
        (0..n)
            .map(|k| {
                let t = k as f64 / rate;
                let mut z = Complex32::default();
                for &(f, a) in tones {
                    // RF offset from the passband centre.
                    let rf = sign * f - s.passband_offset();
                    z += Complex32::from_polar(a, (2.0 * PI * rf * t) as f32);
                }
                // 1 kHz on the wrong sideband.
                let other = -sign * 1000.0 - s.passband_offset();
                z + Complex32::from_polar(wrong, (2.0 * PI * other * t) as f32)
            })
            .collect()
    }

    fn tone_power(x: &[f32], rate: f64, f: f64) -> f64 {
        let (mut c, mut s) = (0.0f64, 0.0f64);
        for (k, &v) in x.iter().enumerate() {
            let ph = 2.0 * PI * f * k as f64 / rate;
            c += v as f64 * ph.cos();
            s += v as f64 * ph.sin();
        }
        (c * c + s * s) / (x.len() as f64).powi(2)
    }

    fn demod(mode: Mode, x: &[Complex32], rate: f64) -> Vec<f32> {
        let cfg = ScannerConfig::default();
        let mut d = SsbVoice::new(&slot(mode), rate, &cfg);
        let mut out = Vec::new();
        let mut input = Input::new(rate);
        for chunk in x.chunks(375) {
            d.process(input.load(chunk), true, &mut out);
        }
        d.flush(&mut out);
        out
    }

    #[test]
    fn both_sidebands_give_the_audio_back_at_its_own_pitch() {
        let rate = 31_250.0;
        for mode in [Mode::Usb, Mode::Lsb] {
            let x = channel_iq(mode, rate, 1.0, &[(700.0, 0.01), (1900.0, 0.005)], 0.01);
            let a = demod(mode, &x, rate);
            let tail = &a[a.len() / 2..];
            let p700 = tone_power(tail, 8000.0, 700.0);
            let p1900 = tone_power(tail, 8000.0, 1900.0);
            // The other sideband's 1 kHz, and a mirror at a wrong pitch.
            let p1000 = tone_power(tail, 8000.0, 1000.0);
            let p_off = tone_power(tail, 8000.0, 700.0 + 2.0 * 1550.0);
            let db = |p: f64| 10.0 * p.log10();
            assert!(db(p700 / p1900) > 4.0 && db(p700 / p1900) < 8.0, "{mode:?}");
            assert!(db(p700 / p1000) > 40.0, "{mode:?}: wrong sideband through");
            assert!(db(p700 / p_off) > 40.0, "{mode:?}: wrong shift");
        }
    }

    #[test]
    fn agc_levels_weak_and_strong_speech_alike() {
        let rate = 31_250.0;
        let peak = |amp: f32| {
            let mut x = channel_iq(
                Mode::Usb,
                rate,
                1.5,
                &[(500.0, amp), (1200.0, amp / 2.0)],
                0.0,
            );
            // Words 300 ms long with 200 ms gaps, over noise 30 dB down.
            let mut seed = 7u32;
            let mut rnd = || {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                seed as f32 / u32::MAX as f32 - 0.5
            };
            for (k, z) in x.iter_mut().enumerate() {
                if (k as f64 / rate) % 0.5 > 0.3 {
                    *z = Complex32::default();
                }
                *z += Complex32::new(rnd(), rnd()) * amp * 0.1;
            }
            let a = demod(Mode::Usb, &x, rate);
            a[a.len() / 2..].iter().fold(0.0f32, |m, v| m.max(v.abs()))
        };
        let (weak, strong) = (peak(1e-4), peak(0.3));
        assert!((0.2..0.9).contains(&weak), "weak {weak}");
        assert!((0.2..0.9).contains(&strong), "strong {strong}");
    }

    #[test]
    fn agc_does_not_turn_noise_up_to_full_scale() {
        let mut agc = SsbAgc::new(8000.0);
        // Pseudo-random noise at -80 dBFS.
        let mut seed = 1u32;
        let mut buf: Vec<f32> = (0..16000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 2e-4
            })
            .collect();
        agc.process(&mut buf, true);
        let tail = &buf[8000..];
        let rms = (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(rms < 2.0 * SsbAgc::NOISE_RMS, "noise rms {rms}");
    }
}
