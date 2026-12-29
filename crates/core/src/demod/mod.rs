//! Per-mode demodulators (PLAN.md 3.8).
//!
//! A scanner channel owns what every mode shares: the extractor that turns
//! FFT blocks into channel IQ, the transmission id and timing, pre-roll
//! catch-up, the minimum-length check, hang-time trimming and live audio.
//! What depends on the mode sits behind [`Demod`]: NBFM voice turns the IQ
//! into audio, AFSK1200 into AX.25 frames, DMR into calls, USB/LSB into
//! single sideband audio. Further modes (CW) are further implementations,
//! built by [`build`].
//!
//! NBFM slots run [`AutoDetect`] unless `auto_detect` is off: FM voice plus
//! every digital and packet decoder, so a digital repeater or a packet
//! burst on a channel nobody listed is decoded rather than recorded as
//! noise.

mod afsk;
mod audio;
mod auto;
mod calls;
mod dmr;
mod dstar;
mod nbfm;
mod ssb;
mod ysf;

pub use afsk::{AfskPacket, PacketTap};
pub use audio::{Levels, SquelchGate};
pub use auto::{AutoDetect, KEEP_FM_SECS};
pub use dmr::DmrVoice;
pub use dstar::DstarVoice;
pub use nbfm::NbfmVoice;
pub use ssb::{SsbAgc, SsbVoice};
pub use ysf::YsfVoice;

use crate::afsk::Decoded;
use crate::config::{Mode, Slot};
use crate::dmr::AmbeFrame;
use crate::dsp::PhaseStep;
use crate::scanner::ScannerConfig;
use crate::scanner::packets::Heard;
use crate::tone::Tone;
use num_complex::Complex32;

/// What a demodulator found out about a transmission, for its close record.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tags {
    /// CTCSS tone or DCS code heard, if any.
    pub tone: Option<Tone>,
}

/// What a digital voice call said about itself, by mode.
#[derive(Debug, Clone, PartialEq)]
pub enum CallInfo {
    Dmr(crate::dmr::CallInfo),
    Ysf(crate::ysf::CallInfo),
    Dstar(crate::dstar::CallInfo),
}

impl CallInfo {
    pub fn mode(&self) -> Mode {
        match self {
            CallInfo::Dmr(_) => Mode::Dmr,
            CallInfo::Ysf(_) => Mode::Ysf,
            CallInfo::Dstar(_) => Mode::Dstar,
        }
    }

    /// The codec of the call's voice frames.
    pub fn codec(&self) -> crate::dmr::vocoder::Codec {
        match self {
            CallInfo::Dstar(_) => crate::dmr::vocoder::Codec::Ambe,
            _ => crate::dmr::vocoder::Codec::AmbePlus2,
        }
    }
}

/// A digital voice call on a channel (a channel can carry more than one at
/// a time: `key` tells them apart). Sample positions are channel IQ
/// samples from the first block, like [`Decoded::at_sample`].
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Start {
        key: u8,
        at_sample: u64,
        info: CallInfo,
    },
    /// Voice frames (20 ms each) and their audio (silence without a
    /// vocoder) at [`crate::dmr::vocoder::AUDIO_RATE`].
    Voice {
        key: u8,
        frames: Vec<AmbeFrame>,
        audio: Vec<f32>,
    },
    End {
        key: u8,
        at_sample: u64,
        info: CallInfo,
    },
}

/// One block of a channel's IQ, and the signals its demodulators derive
/// from it, each made once however many demodulators read it: an
/// auto-detect channel's FM voice, packet and three digital receivers all
/// start from the same discriminator, and DMR and System Fusion from the
/// same 48 kHz matched filter.
///
/// A derived signal is made only for blocks someone asks for it, so a
/// demodulator must ask every block from its first, and once it stops
/// (a decoder auto-detect has given up on), never ask again.
pub struct Input {
    iq: Vec<Complex32>,
    rate: f64,
    step: PhaseStep,
    phase: Vec<f32>,
    has_phase: bool,
    c4fm_front: Option<Box<crate::dmr::rx::Front>>,
    c4fm: Vec<f32>,
    has_c4fm: bool,
}

impl Input {
    /// For channel IQ at `rate`.
    pub fn new(rate: f64) -> Self {
        Input {
            iq: Vec::new(),
            rate,
            step: PhaseStep::default(),
            phase: Vec::new(),
            has_phase: false,
            c4fm_front: None,
            c4fm: Vec::new(),
            has_c4fm: false,
        }
    }

    /// Start the next block: returns the (cleared) IQ buffer to fill.
    pub fn next_block(&mut self) -> &mut Vec<Complex32> {
        self.has_phase = false;
        self.has_c4fm = false;
        self.iq.clear();
        &mut self.iq
    }

    /// A block holding `iq` (for tests and tools that feed IQ directly).
    pub fn load(&mut self, iq: &[Complex32]) -> &mut Self {
        self.next_block().extend_from_slice(iq);
        self
    }

    pub fn iq(&self) -> &[Complex32] {
        &self.iq
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// The phase step per sample (radians, see [`PhaseStep`]); scale it
    /// with [`crate::dsp::FmDiscriminator::scale`].
    pub fn phase(&mut self) -> &[f32] {
        if !self.has_phase {
            self.phase.clear();
            self.step.process(&self.iq, &mut self.phase);
            self.has_phase = true;
        }
        &self.phase
    }

    /// The DMR / System Fusion 4FSK front end's output for this block (see
    /// [`crate::dmr::rx::Front`]).
    pub fn c4fm(&mut self) -> &[f32] {
        if !self.has_c4fm {
            self.phase();
            let rate = self.rate;
            let front = self
                .c4fm_front
                .get_or_insert_with(|| Box::new(crate::dmr::rx::Front::new(rate)));
            self.c4fm.clear();
            front.process_phase(&self.phase, &mut self.c4fm);
            self.has_c4fm = true;
        }
        &self.c4fm
    }
}

/// One mode's signal chain for one transmission, fed channel IQ at the
/// extractor's output rate.
pub trait Demod: Send {
    /// Demodulate one block. `open` is the power squelch for it (the slot
    /// over its close threshold). Audio is appended to `audio`, at the
    /// scanner's audio rate, sample-aligned with the channel: muted spans
    /// are kept as silence so timing never slips.
    fn process(&mut self, input: &mut Input, open: bool, audio: &mut Vec<f32>);

    /// End of transmission: release anything held back, muted.
    fn flush(&mut self, audio: &mut Vec<f32>);

    /// Whether this mode records audio. A mode that doesn't (packet) gets no
    /// recording or live audio, only what [`Demod::take_frames`] returns.
    fn records_audio(&self) -> bool {
        true
    }

    /// Seconds of audio released unmuted so far.
    fn played_secs(&self) -> f64 {
        0.0
    }

    /// Tags for the close record.
    fn tags(&self) -> Tags {
        Tags::default()
    }

    /// Whether the transmission so far looks like a steady carrier (a spur)
    /// rather than traffic. Called once per block.
    fn is_spur(&mut self) -> bool {
        false
    }

    /// Frames decoded since the last call, timed in channel IQ samples
    /// from the first block.
    fn take_frames(&mut self) -> Vec<Decoded> {
        Vec::new()
    }

    /// Digital voice call events since the last call.
    fn take_calls(&mut self) -> Vec<Call> {
        Vec::new()
    }

    /// Packet preambles heard so far (counts up at least once per packet):
    /// data on the air, decoded or not.
    fn preambles(&self) -> u64 {
        0
    }

    /// Audio for the packet decoder, where that runs apart from the
    /// scanning loop, once there are this many samples of it.
    fn take_packet_audio(&mut self, _at_least: usize) -> Vec<f32> {
        Vec::new()
    }

    /// The packet decoder heard something in that audio.
    fn packet_heard(&mut self, _what: &Heard) {}

    /// The digital or packet mode this transmission has shown itself to be
    /// (syncs, a checked header or a frame that passed its FCS), if any.
    fn detected(&self) -> Option<Mode> {
        None
    }
}

/// Whether [`build`] has a demodulator for this mode.
pub fn supports(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::Nbfm | Mode::Afsk1200 | Mode::Dmr | Mode::Ysf | Mode::Dstar | Mode::Usb | Mode::Lsb
    )
}

/// The demodulator for `slot`'s mode, fed channel IQ at `rate`, or `None`
/// if the mode isn't written yet.
pub fn build(slot: &Slot, rate: f64, cfg: &ScannerConfig) -> Option<Box<dyn Demod>> {
    match slot.mode {
        Mode::Nbfm if cfg.auto_detect => Some(Box::new(AutoDetect::new(slot, rate, cfg))),
        Mode::Nbfm => Some(Box::new(NbfmVoice::new(slot, rate, cfg))),
        Mode::Afsk1200 if cfg.packets_apart => Some(Box::new(PacketTap::new(slot, rate, false))),
        Mode::Afsk1200 => Some(Box::new(AfskPacket::new(slot, rate))),
        Mode::Dmr => Some(Box::new(DmrVoice::new(rate))),
        Mode::Ysf => Some(Box::new(YsfVoice::new(rate))),
        Mode::Dstar => Some(Box::new(DstarVoice::new(rate))),
        Mode::Usb | Mode::Lsb => Some(Box::new(SsbVoice::new(slot, rate, cfg))),
        _ => None,
    }
}
