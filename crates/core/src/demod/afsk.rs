//! AFSK1200 packet channels: discriminator output into the AX.25 decoder.

use super::{Demod, Input};
use crate::afsk::{AfskDecoder, Decoded, PreambleDetector};
use crate::config::{Mode, Slot};
use crate::dsp::FmDiscriminator;
use crate::scanner::packets::Heard;

/// Makes frames, never audio. The FCS decides what is a packet, so it
/// needs no squelch.
pub struct AfskPacket {
    disc: FmDiscriminator,
    decoder: AfskDecoder,
    demod: Vec<f32>,
    /// Frames decoded (each passed its FCS).
    frames: u32,
}

impl AfskPacket {
    pub fn new(slot: &Slot, rate: f64) -> Self {
        AfskPacket {
            disc: FmDiscriminator::new(rate, slot.deviation),
            decoder: AfskDecoder::new(rate),
            demod: Vec::new(),
            frames: 0,
        }
    }
}

impl Demod for AfskPacket {
    fn process(&mut self, input: &mut Input, _open: bool, _audio: &mut Vec<f32>) {
        self.demod.clear();
        self.disc.scale(input.phase(), &mut self.demod);
        self.decoder.push(&self.demod);
    }

    fn flush(&mut self, _audio: &mut Vec<f32>) {}

    fn records_audio(&self) -> bool {
        false
    }

    fn preambles(&self) -> u64 {
        self.decoder.preambles
    }

    fn detected(&self) -> Option<Mode> {
        (self.frames > 0).then_some(Mode::Afsk1200)
    }

    fn take_frames(&mut self) -> Vec<Decoded> {
        let f = self.decoder.take();
        self.frames += f.len() as u32;
        f
    }
}

/// The same with the decoder elsewhere (see [`crate::scanner::packets`]):
/// collects the audio for it, and is told what it heard.
pub struct PacketTap {
    disc: FmDiscriminator,
    audio: Vec<f32>,
    /// Where someone may be listening, hears bursts soon enough to mute them.
    bursts: Option<PreambleDetector>,
    frames: u32,
}

impl PacketTap {
    pub fn new(slot: &Slot, rate: f64, bursts: bool) -> Self {
        PacketTap {
            disc: FmDiscriminator::new(rate, slot.deviation),
            audio: Vec::new(),
            bursts: bursts.then(|| PreambleDetector::new(rate)),
            frames: 0,
        }
    }
}

impl Demod for PacketTap {
    fn process(&mut self, input: &mut Input, _open: bool, _audio: &mut Vec<f32>) {
        let from = self.audio.len();
        self.disc.scale(input.phase(), &mut self.audio);
        if let Some(b) = &mut self.bursts {
            b.push(&self.audio[from..]);
        }
    }

    fn flush(&mut self, _audio: &mut Vec<f32>) {}

    fn records_audio(&self) -> bool {
        false
    }

    fn preambles(&self) -> u64 {
        self.bursts.as_ref().map_or(0, |b| b.preambles)
    }

    fn detected(&self) -> Option<Mode> {
        (self.frames > 0).then_some(Mode::Afsk1200)
    }

    fn take_packet_audio(&mut self, at_least: usize) -> Vec<f32> {
        if self.audio.len() < at_least {
            return Vec::new();
        }
        std::mem::take(&mut self.audio)
    }

    fn packet_heard(&mut self, what: &Heard) {
        if let Heard::Frame { .. } = what {
            self.frames += 1;
        }
    }
}
