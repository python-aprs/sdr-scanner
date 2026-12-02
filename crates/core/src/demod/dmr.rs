//! DMR channels: discriminator output into the DMR receiver, calls out per
//! timeslot (see [`crate::dmr`]).

use super::calls::CallOut;
use super::{Call, CallInfo, Demod, Input};
use crate::config::Mode;
use crate::dmr::calls::{CallEvent, Calls};
use crate::dmr::rx::{self, Receiver, RxBurst};
use crate::dmr::vocoder::Codec;

/// Makes calls, never channel audio: one channel can carry two calls at
/// once (a repeater's two timeslots), so each is its own recording.
pub struct DmrVoice {
    rx: Receiver,
    calls: Calls,
    bursts: Vec<RxBurst>,
    events: Vec<CallEvent>,
    out: CallOut,
    /// Bursts with a sync pattern on the frame grid of an earlier sync
    /// (not the one the receiver locked on).
    grid_syncs: u32,
    /// A call has started.
    started: bool,
}

impl DmrVoice {
    pub fn new(rate: f64) -> Self {
        let rx = Receiver::new(rate);
        DmrVoice {
            out: CallOut::new(rate, rx::RATE, rx.delay(), Codec::AmbePlus2),
            rx,
            calls: Calls::new(),
            bursts: Vec::new(),
            events: Vec::new(),
            grid_syncs: 0,
            started: false,
        }
    }

    fn convert(&mut self) {
        for e in self.events.drain(..) {
            match e {
                CallEvent::Start { key, at, info } => {
                    self.started = true;
                    self.out.start(key, at, CallInfo::Dmr(info));
                }
                CallEvent::Voice { key, frames } => self.out.voice(key, frames.to_vec()),
                CallEvent::End { key, at, info } => self.out.end(key, at, CallInfo::Dmr(info)),
            }
        }
    }
}

impl Demod for DmrVoice {
    fn process(&mut self, input: &mut Input, _open: bool, _audio: &mut Vec<f32>) {
        self.rx.push_filtered(input.c4fm(), &mut self.bursts);
        for b in self.bursts.drain(..) {
            self.grid_syncs += (b.sync.is_some() && b.frame > 0) as u32;
            self.calls.push(&b, &mut self.events);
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

    /// A call, or syncs on three more frames of the grid of the first one
    /// (a repeater's idle bursts, a call's headers). Noise and voice make a
    /// lone sync-like pattern every few minutes, not a run on one grid.
    /// Never a signal whose voice syncs come too close together: that is
    /// one received spectrum-inverted, such as the tuner's image of a
    /// repeater on the far side of the centre frequency.
    fn detected(&self) -> Option<Mode> {
        let found = self.grid_syncs >= 3 || self.started;
        (found && self.calls.early_voice_syncs == 0).then_some(Mode::Dmr)
    }

    fn take_calls(&mut self) -> Vec<Call> {
        self.out.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dmr::burst::Source;
    use crate::dmr::tx::{self, TxCall};
    use num_complex::Complex32;

    fn run(iq: &[Complex32], rate: f64) -> DmrVoice {
        let mut d = DmrVoice::new(rate);
        let mut input = Input::new(rate);
        for c in iq.chunks(2000) {
            d.process(input.load(c), true, &mut Vec::new());
        }
        d
    }

    fn padded(mut syms: tx::Symbols) -> tx::Symbols {
        let mut v: tx::Symbols = vec![None; 2000];
        v.append(&mut syms);
        v.extend(vec![None; 2000]);
        v
    }

    #[test]
    fn finds_a_call_and_an_idle_repeater() {
        let rate = 25_000.0;
        let call = tx::call_bursts(&TxCall::group(99, 3_171_501, 2), Source::Mobile);
        let d = run(
            &tx::modulate(&padded(tx::mobile_symbols(&call)), rate, 0.5),
            rate,
        );
        assert_eq!(d.detected(), Some(Mode::Dmr));
        let idle = vec![tx::idle_burst(1); 10];
        let iq = tx::modulate(&padded(tx::base_symbols([&idle, &idle], 1, 0)), rate, 0.5);
        assert_eq!(run(&iq, rate).detected(), Some(Mode::Dmr));
    }

    #[test]
    fn an_inverted_repeater_is_not_dmr() {
        let rate = 25_000.0;
        let idle = vec![tx::idle_burst(1); 20];
        let mut iq = tx::modulate(&padded(tx::base_symbols([&idle, &idle], 1, 0)), rate, 0.5);
        for v in &mut iq {
            *v = v.conj();
        }
        // Not even for a moment, as auto-detect checks after every block.
        let mut d = DmrVoice::new(rate);
        let mut input = Input::new(rate);
        for c in iq.chunks(500) {
            d.process(input.load(c), true, &mut Vec::new());
            assert_eq!(d.detected(), None);
        }
        d.flush(&mut Vec::new());
        assert!(d.take_calls().is_empty());
    }
}
