//! System Fusion channels: discriminator output into the C4FM receiver,
//! one call at a time out (see [`crate::ysf`]).

use super::calls::CallOut;
use super::{Call, CallInfo, Demod, Input};
use crate::config::Mode;
use crate::dmr::vocoder::Codec;
use crate::ysf::calls::{CallEvent, Calls};
use crate::ysf::rx::{self, Receiver, RxFrame};

/// Makes calls, never channel audio: like DMR, a recording is a call
/// (header to terminator), named by who made it.
pub struct YsfVoice {
    rx: Receiver,
    calls: Calls,
    frames: Vec<RxFrame>,
    events: Vec<CallEvent>,
    out: CallOut,
    /// Frames received (the receiver only passes frames while locked).
    received: u32,
}

impl YsfVoice {
    pub fn new(rate: f64) -> Self {
        let rx = Receiver::new(rate);
        YsfVoice {
            out: CallOut::new(rate, rx::RATE, rx.delay(), Codec::AmbePlus2),
            rx,
            calls: Calls::new(),
            frames: Vec::new(),
            events: Vec::new(),
            received: 0,
        }
    }

    fn convert(&mut self) {
        for e in self.events.drain(..) {
            match e {
                CallEvent::Start { at, info } => self.out.start(0, at, CallInfo::Ysf(info)),
                CallEvent::Voice { frames } => self.out.voice(0, frames),
                CallEvent::End { at, info } => self.out.end(0, at, CallInfo::Ysf(info)),
            }
        }
    }
}

impl Demod for YsfVoice {
    fn process(&mut self, input: &mut Input, _open: bool, _audio: &mut Vec<f32>) {
        self.rx.push_filtered(input.c4fm(), &mut self.frames);
        self.received += self.frames.len() as u32;
        for f in self.frames.drain(..) {
            self.calls.push(&f, &mut self.events);
        }
        self.convert();
    }

    fn flush(&mut self, _audio: &mut Vec<f32>) {
        self.calls.end_all(&mut self.events);
        self.convert();
    }

    fn records_audio(&self) -> bool {
        false
    }

    fn detected(&self) -> Option<Mode> {
        (self.received >= 2).then_some(Mode::Ysf)
    }

    fn take_calls(&mut self) -> Vec<Call> {
        self.out.take()
    }
}
