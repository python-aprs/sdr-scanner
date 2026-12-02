//! What the digital voice modes share on the way out: their call events
//! become [`Call`]s timed in channel IQ samples, with each call's voice
//! frames run through a vocoder (when the build has one).

use super::{Call, CallInfo};
use crate::dmr::AmbeFrame;
use crate::dmr::vocoder::{self, Codec, FRAME_SAMPLES, Leveled, Vocoder};

pub(super) struct CallOut {
    /// Channel IQ rate, the receiver's rate, and its delay from channel
    /// IQ to its event positions (receiver samples).
    rate: f64,
    rx_rate: f64,
    delay: f64,
    codec: Codec,
    /// A vocoder per call key while its call lasts.
    vocoders: [Option<Box<dyn Vocoder>>; 2],
    out: Vec<Call>,
}

impl CallOut {
    /// For a receiver at `rx_rate` fed channel IQ at `rate`.
    pub fn new(rate: f64, rx_rate: f64, delay: f64, codec: Codec) -> Self {
        CallOut {
            rate,
            rx_rate,
            delay,
            codec,
            vocoders: [None, None],
            out: Vec::new(),
        }
    }

    /// Channel IQ sample of a receiver position.
    fn iq_sample(&self, at: u64) -> u64 {
        ((at as f64 - self.delay).max(0.0) * self.rate / self.rx_rate) as u64
    }

    pub fn start(&mut self, key: u8, at: u64, info: CallInfo) {
        self.vocoders[key as usize] =
            vocoder::new_for(self.codec).map(|v| Box::new(Leveled::new(v)) as Box<dyn Vocoder>);
        self.out.push(Call::Start {
            key,
            at_sample: self.iq_sample(at),
            info,
        });
    }

    /// Voice frames, with their audio (silence without a vocoder).
    pub fn voice(&mut self, key: u8, frames: Vec<AmbeFrame>) {
        let mut audio = Vec::with_capacity(frames.len() * FRAME_SAMPLES);
        match &mut self.vocoders[key as usize] {
            Some(v) => frames.iter().for_each(|f| v.decode(f, &mut audio)),
            None => audio.resize(frames.len() * FRAME_SAMPLES, 0.0),
        }
        self.out.push(Call::Voice { key, frames, audio });
    }

    pub fn end(&mut self, key: u8, at: u64, info: CallInfo) {
        self.vocoders[key as usize] = None;
        self.out.push(Call::End {
            key,
            at_sample: self.iq_sample(at),
            info,
        });
    }

    pub fn take(&mut self) -> Vec<Call> {
        std::mem::take(&mut self.out)
    }
}
