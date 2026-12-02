//! D-STAR channels: discriminator output into the GMSK receiver, one call
//! at a time out (see [`crate::dstar`]).

use super::calls::CallOut;
use super::{Call, CallInfo, Demod, Input};
use crate::config::Mode;
use crate::dmr::vocoder::Codec;
use crate::dstar::calls::{CallEvent, Calls};
use crate::dstar::rx::{self, Receiver, RxEvent};

/// Makes calls, never channel audio: a recording is a call, header to end
/// pattern, named by who made it.
pub struct DstarVoice {
    rx: Receiver,
    calls: Calls,
    rx_events: Vec<RxEvent>,
    events: Vec<CallEvent>,
    out: CallOut,
    /// A header checked, or voice frames carrying the data sync.
    headers: u32,
    syncs: u32,
}

impl DstarVoice {
    pub fn new(rate: f64) -> Self {
        let rx = Receiver::new(rate);
        DstarVoice {
            out: CallOut::new(rate, rx::RATE, rx.delay(), Codec::Ambe),
            rx,
            calls: Calls::new(),
            rx_events: Vec::new(),
            events: Vec::new(),
            headers: 0,
            syncs: 0,
        }
    }

    fn convert(&mut self) {
        for e in self.events.drain(..) {
            match e {
                CallEvent::Start { at, info } => self.out.start(0, at, CallInfo::Dstar(info)),
                CallEvent::Voice { frame } => self.out.voice(0, vec![frame]),
                CallEvent::End { at, info } => self.out.end(0, at, CallInfo::Dstar(info)),
            }
        }
    }
}

impl Demod for DstarVoice {
    fn process(&mut self, input: &mut Input, _open: bool, _audio: &mut Vec<f32>) {
        self.rx.push_phase(input.phase(), &mut self.rx_events);
        for e in self.rx_events.drain(..) {
            match &e {
                RxEvent::Header { .. } => self.headers += 1,
                RxEvent::Frame { index, .. } if index % 21 == 0 => self.syncs += 1,
                _ => {}
            }
            self.calls.push(&e, &mut self.events);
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

    /// A header (its CRC checked), or two data syncs for late entry.
    fn detected(&self) -> Option<Mode> {
        (self.headers > 0 || self.syncs >= 2).then_some(Mode::Dstar)
    }

    fn take_calls(&mut self) -> Vec<Call> {
        self.out.take()
    }
}
