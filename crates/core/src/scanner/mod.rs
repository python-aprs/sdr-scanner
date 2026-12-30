//! The offline/online scanning pipeline: forward FFT → detector → per-slot
//! NBFM chains → transmission outputs (PLAN.md 3.2–3.4).
//!
//! [`Scanner::push`] is fed IQ samples in any chunk size and appends
//! [`Output`] records (transmission open, audio, close) for a writer to turn
//! into files.
//!
//! With `parallel` on, the work is spread over the rayon pool two ways:
//! the forward FFT of each block runs alongside the detector and channel
//! chains of the block before it (so outputs lag the input by one block),
//! and channel chains run in parallel with each other.

mod channel;
pub mod packets;

use crate::afsk::Frame;
use crate::channelizer::{Analyzer, BankParams, Block, FilterBank, ForwardFft};
use crate::clock::SampleClock;
use crate::config::{Mode, Slot, SlotOrigin, WIDE_AUDIO_RATE};
use crate::demod;
use crate::demod::CallInfo;
use crate::detector::{Detector, DetectorParams, Event, SlotState};
use crate::dmr::AmbeFrame;
use crate::ft8::monitor::Ft8Monitor;
use crate::tone::Tone;
use channel::{CallRec, Channel};
use num_complex::Complex32;
use packets::{Heard, PacketWorker};
use rayon::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::SystemTime;

/// Chains at which `on_block` processes them on the rayon pool.
const PARALLEL_CHAINS: usize = 2;

/// Audio handed to the packet decoder at a time (s), where it runs apart.
const PACKET_CHUNK_SECS: f64 = 0.1;

#[derive(Debug, Clone, PartialEq)]
pub struct ScannerConfig {
    pub detector: DetectorParams,
    pub audio_rate: u32,
    pub deemphasis: bool,
    /// De-emphasis time constant (s). 530 µs is a 300 Hz corner, matching the
    /// 6 dB/octave pre-emphasis of NBFM transmitters.
    pub deemphasis_tau: f64,
    /// Transmissions shorter than this (signal time, without pre-roll or
    /// tail), or with less unmuted audio than this, are dropped.
    pub min_len: f64,
    /// Audio kept after the signal ends (squelch tail).
    pub tail: f64,
    /// Audio level for full deviation (1.0 = full scale) when `agc` is off.
    pub audio_gain: f32,
    /// Level recorded audio automatically (see [`Agc`]) instead of using
    /// the fixed `audio_gain`.
    pub agc: bool,
    /// High-pass corner for removing CTCSS tones; 0 disables.
    pub highpass_hz: f64,
    /// Noise squelch (see [`NoiseSquelch`]): audio plays only while the
    /// discriminator's noise above the voice band is at least this many dB
    /// below pure noise, on top of the power squelch. 0 disables.
    pub noise_squelch_db: f32,
    /// Tag transmissions with their CTCSS tone or DCS code.
    pub tones: bool,
    /// Spur detection: a transmission that has stayed on this long (s)
    /// with its audio level steady to within `spur_spread_db` (standard
    /// deviation of its level in 100 ms frames) is a carrier, not a voice: its
    /// recording is thrown away and the frequency locked out. 0 disables.
    pub spur_secs: f64,
    pub spur_spread_db: f32,
    /// Lowest channel IQ rate.
    pub min_channel_rate: f64,
    /// Process channels in parallel.
    pub parallel: bool,
    /// Fallback grid slots retune to the signal's measured centre, rounded
    /// to this step (Hz). 0 keeps the grid frequency.
    pub grid_tune_step: f64,
    /// SSB grid slots retune to the carrier estimated from the edge of the
    /// speech (see [`Detector::ssb_carrier_hz`]), rounded to this step.
    /// 0 keeps the grid frequency.
    pub ssb_tune_step: f64,
    /// NBFM slots also run the DMR, System Fusion, D-STAR and AFSK1200
    /// decoders and switch to whichever finds its mode (see
    /// [`crate::demod::AutoDetect`]).
    pub auto_detect: bool,
    /// Read packets on a thread of their own rather than in the scanning
    /// loop (see [`packets`]): for a live radio, where the loop has to keep
    /// up. Packets come out a moment later then, not at the same point in
    /// every run.
    pub packets_apart: bool,
}

impl Default for ScannerConfig {
    fn default() -> Self {
        ScannerConfig {
            detector: DetectorParams::default(),
            audio_rate: 8000,
            deemphasis: true,
            deemphasis_tau: 530e-6,
            min_len: 0.3,
            tail: 0.2,
            audio_gain: 0.5,
            agc: true,
            highpass_hz: 300.0,
            // An FM signal quiets by about its SNR plus 4 dB; pure noise
            // reads 2-5 dB. 8 dB opens from about 4 dB SNR.
            noise_squelch_db: 8.0,
            tones: true,
            spur_secs: 300.0,
            spur_spread_db: 2.0,
            min_channel_rate: 25_000.0,
            parallel: true,
            grid_tune_step: 2500.0,
            ssb_tune_step: 100.0,
            auto_detect: true,
            packets_apart: false,
        }
    }
}

impl ScannerConfig {
    /// These settings with what `slot` has of its own.
    fn for_slot(&self, slot: &Slot) -> std::borrow::Cow<'_, ScannerConfig> {
        if slot.wide_audio && slot.mode == Mode::Nbfm && self.audio_rate < WIDE_AUDIO_RATE {
            std::borrow::Cow::Owned(ScannerConfig {
                audio_rate: WIDE_AUDIO_RATE,
                ..self.clone()
            })
        } else {
            std::borrow::Cow::Borrowed(self)
        }
    }
}

/// A transmission started (sent once it has passed the minimum length).
#[derive(Debug, Clone, PartialEq)]
pub struct TxStart {
    pub id: u64,
    pub slot: Slot,
    /// Stream sample index of the first audio sample.
    pub start_sample: u64,
    pub start_time: SystemTime,
    pub audio_rate: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TxEnd {
    pub id: u64,
    /// Stream sample index just past the end of the signal.
    pub end_sample: u64,
    /// Signal duration (s), without pre-roll and tail.
    pub signal_secs: f64,
    pub peak_snr_db: f32,
    pub mean_snr_db: f32,
    /// CTCSS tone or DCS code heard, if any.
    pub tone: Option<Tone>,
    /// What a digital voice call said about itself (ids, timeslot, ...).
    pub digital: Option<CallInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Open(TxStart),
    Audio {
        id: u64,
        samples: Vec<f32>,
    },
    Close(TxEnd),
    /// Throw the recording away (it turned out to be a spur).
    Discard {
        id: u64,
    },
    /// The channel an open recording is on has other names now.
    Relabel {
        id: u64,
        slot: Slot,
    },
    /// An AX.25 frame decoded on an `afsk1200` slot.
    Packet(Packet),
    /// A message decoded on an `ft8` slot.
    Ft8(Ft8Spot),
    /// A digital call's voice frames, as received (its `Audio` is what a
    /// vocoder made of them, or silence without one).
    Ambe {
        id: u64,
        codec: crate::dmr::vocoder::Codec,
        frames: Vec<AmbeFrame>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Packet {
    pub slot: Slot,
    /// When the frame ended.
    pub time: SystemTime,
    pub frame: Frame,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ft8Spot {
    /// The FT8 slot (its frequency is the dial frequency).
    pub slot: Slot,
    /// When the 15 s slot the message was sent in started.
    pub time: SystemTime,
    pub decode: crate::ft8::Decode,
}

/// Audio for live listeners, sent as soon as it is demodulated (recordings
/// hold audio back so a close can trim the hang time; live audio doesn't
/// wait, and what it sends of the hang is already squelched to silence).
#[derive(Debug, Clone, PartialEq)]
pub enum LiveAudio {
    Start {
        id: u64,
        freq: f64,
        priority: bool,
        audio_rate: u32,
    },
    Audio {
        id: u64,
        samples: Vec<f32>,
    },
    End {
        id: u64,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScannerStats {
    pub blocks: u64,
    pub samples: u64,
    pub opened: u64,
    pub recorded: u64,
    pub discarded_short: u64,
    /// Transmissions dropped because their audio stayed muted: the slot
    /// read just over the close threshold, but never steadily enough to
    /// unmute (noise, not a signal).
    pub discarded_silent: u64,
    pub not_recorded: u64,
    /// Grid detections that retuned onto a signal already being recorded.
    pub duplicates: u64,
    /// FM recordings thrown away because the transmission turned out to be
    /// digital voice, digital data or packet (see `ScannerConfig::auto_detect`).
    pub discarded_digital: u64,
    /// Steady carriers found and locked out (see `ScannerConfig::spur_secs`).
    pub spurs: u64,
    /// AX.25 frames decoded on `afsk1200` slots.
    pub packets: u64,
    /// Channel samples the packet decoder never got because it was behind.
    pub packets_dropped: u64,
    /// FT8 messages decoded on `ft8` slots.
    pub ft8: u64,
    /// FT8 slots skipped because the decoder was behind.
    pub ft8_dropped: u64,
    /// Digital voice calls recorded (also counted in `recorded`).
    pub calls: u64,
    pub max_concurrent: usize,
    /// Times the sample clock was stepped to stay within reach of the
    /// host clock (see [`Scanner::discipline_clock`]), and the net step in
    /// nanoseconds (negative: timestamps were running ahead).
    pub clock_steps: u64,
    pub clock_step_ns: i64,
}

pub struct Scanner {
    cfg: ScannerConfig,
    bank: FilterBank,
    analyzer: Analyzer,
    /// Forward FFT for the windows the analyzer cuts (`None` only while it
    /// runs on another thread).
    fft: Option<ForwardFft>,
    /// The newest block, transformed but not yet processed: with
    /// `parallel`, the next block's FFT runs while this one is processed.
    ahead: Option<Block>,
    detector: Detector,
    clock: SampleClock,
    /// Recent blocks for pre-roll, oldest first.
    /// Recent blocks with each watched slot's SNR in that block.
    history: VecDeque<(Arc<Block>, Arc<[f32]>)>,
    history_len: usize,
    spare: Vec<Vec<Complex32>>,
    chains: Vec<Channel>,
    next_id: u64,
    events: Vec<Event>,
    stats: ScannerStats,
    last_block: Option<u64>,
    /// Frequency ranges (Hz) never recorded, whichever slot hears them.
    lockouts: Vec<(f64, f64)>,
    /// A range that comes from somewhere else for now (see
    /// [`Scanner::set_elsewhere`]).
    elsewhere: Option<(f64, f64)>,
    /// Ignoring the input (see [`Scanner::set_paused`]).
    paused: bool,
    /// Live audio for listeners, when someone is listening.
    live: Option<Vec<LiveAudio>>,
    /// The ends of what was playing when live audio was turned off.
    live_ends: Vec<LiveAudio>,
    /// Spurs found since the last `take_spurs` (frequencies, Hz).
    new_spurs: Vec<f64>,
    /// FT8 slots, demodulated all the time.
    ft8: Vec<Ft8Monitor>,
    /// The packet decoder, if it runs apart from this loop.
    packets: Option<PacketWorker>,
    /// Channels it has audio of, open or just closed, by channel id.
    tapped: HashMap<u64, Tapped>,
}

/// What it takes to say where and when a frame was heard.
struct Tapped {
    slot: Slot,
    audio_t0: i64,
    rate: f64,
}

/// A monitor for each FT8 slot: the one in `old` for that channel, else a
/// new one.
fn ft8_monitors(d: &Detector, bank: &mut FilterBank, mut old: Vec<Ft8Monitor>) -> Vec<Ft8Monitor> {
    let ft8 = d.slots().iter().enumerate();
    ft8.filter(|(_, ws)| ws.slot.mode == Mode::Ft8)
        .map(
            |(i, ws)| match old.iter().position(|m| m.tuned.same_channel(&ws.slot)) {
                Some(k) => {
                    let mut m = old.swap_remove(k);
                    m.slot = i;
                    m.tuned = ws.slot.clone();
                    m
                }
                None => {
                    let ex = bank.extractor(ws.offset_hz, ws.slot.bandwidth);
                    Ft8Monitor::new(i, ws.slot.clone(), ex)
                }
            },
        )
        .collect()
}

impl Scanner {
    pub fn new(
        cfg: ScannerConfig,
        sample_rate: f64,
        center_freq: f64,
        t0: SystemTime,
        plan: &[Slot],
    ) -> Self {
        let params = BankParams::for_rate(sample_rate);
        Self::with_params(cfg, params, center_freq, t0, plan)
    }

    pub fn with_params(
        cfg: ScannerConfig,
        params: BankParams,
        center_freq: f64,
        t0: SystemTime,
        plan: &[Slot],
    ) -> Self {
        let mut detector = Detector::new(cfg.detector.clone(), params, center_freq, plan);
        detector.set_parallel(cfg.parallel);
        let history_len = detector.preroll_blocks() as usize + 1;
        let mut bank = FilterBank::new(params, cfg.min_channel_rate);
        let ft8 = ft8_monitors(&detector, &mut bank, Vec::new());
        let packets = cfg.packets_apart.then(PacketWorker::new);
        Scanner {
            packets,
            tapped: HashMap::new(),
            bank,
            analyzer: Analyzer::new(params),
            fft: Some(ForwardFft::new(params.n)),
            ahead: None,
            clock: SampleClock::new(t0, params.sample_rate),
            detector,
            history: VecDeque::with_capacity(history_len + 1),
            history_len,
            spare: Vec::new(),
            chains: Vec::new(),
            next_id: 1,
            events: Vec::new(),
            stats: ScannerStats::default(),
            last_block: None,
            lockouts: Vec::new(),
            elsewhere: None,
            paused: false,
            live: None,
            live_ends: Vec::new(),
            new_spurs: Vec::new(),
            ft8,
            cfg,
        }
    }

    pub fn params(&self) -> &BankParams {
        self.bank.params()
    }

    pub fn detector(&self) -> &Detector {
        &self.detector
    }

    pub fn stats(&self) -> ScannerStats {
        self.stats
    }

    /// Transmissions being recorded now: (frequency, current SNR dB,
    /// seconds since the transmission started, mode). The mode is the one
    /// the transmission has shown itself to be (an NBFM slot that found a
    /// digital call), else its slot's. Last the channel's name, or
    /// where several repeaters share it, of the one whose tone it carries.
    pub fn active(&self) -> Vec<(f64, f32, f64, Mode, Option<String>)> {
        let now = self.stats.samples as f64 / self.bank.params().sample_rate;
        self.chains
            .iter()
            .map(|c| {
                (
                    c.tuned.freq,
                    self.detector.snr_db(c.slot),
                    now - c.audio_t0 as f64 / self.bank.params().sample_rate,
                    c.demod.detected().unwrap_or(c.tuned.mode),
                    c.tuned.name_for(c.demod.tags().tone.as_ref()),
                )
            })
            .collect()
    }

    /// The id the next transmission will get.
    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Number transmissions from `id` on, so a scanner that replaces
    /// another (after the radio is reopened) never reuses an id.
    pub fn set_next_id(&mut self, id: u64) {
        self.next_id = self.next_id.max(id);
    }

    /// Take over what `old` learned about the band's interference (see
    /// [`Detector::carry_learning`]), for a scanner that replaces it after
    /// the radio is reopened.
    pub fn carry_learning(&mut self, old: &Scanner) {
        self.detector.carry_learning(&old.detector);
    }

    pub fn clock(&self) -> &SampleClock {
        &self.clock
    }

    /// Tie the sample clock to the host clock before pushing `pending`
    /// samples that were just read at `now` (see [`SampleClock::discipline`]).
    /// For live sources only: a file is timed by its own sample count.
    pub fn discipline_clock(
        &mut self,
        pending: usize,
        now: SystemTime,
        max_lag: std::time::Duration,
    ) -> i128 {
        let n = self.stats.samples + pending as u64;
        let step = self
            .clock
            .discipline(n, now, max_lag, std::time::Duration::from_millis(50));
        if step != 0 {
            self.stats.clock_steps += 1;
            self.stats.clock_step_ns += step as i64;
        }
        step
    }

    /// Feed IQ samples.
    pub fn push(&mut self, samples: &[Complex32], out: &mut Vec<Output>) {
        self.stats.samples += samples.len() as u64;
        let mut windows = Vec::new();
        let spare = &mut self.spare;
        self.analyzer
            .push_windows(samples, || spare.pop(), |b| windows.push(b));
        let mut fft = self.fft.take().expect("forward FFT in use");
        for mut w in windows {
            if !self.cfg.parallel {
                fft.run(&mut w);
                self.on_block(w, out);
                continue;
            }
            // The FFT and a block's processing each take a good share of a
            // core on a small machine: overlap them.
            match self.ahead.take() {
                Some(prev) => {
                    rayon::join(|| fft.run(&mut w), || self.on_block(prev, out));
                }
                None => fft.run(&mut w),
            }
            self.ahead = Some(w);
        }
        self.fft = Some(fft);
    }

    /// Process the block held back by the FFT overlap, if any.
    fn catch_up(&mut self, out: &mut Vec<Output>) {
        if let Some(b) = self.ahead.take() {
            self.on_block(b, out);
        }
    }

    /// Turn live audio on or off. Off (the default) costs nothing; turning
    /// it on picks up transmissions already open from where they are, FM
    /// and digital calls alike, and turning it off ends what was playing.
    pub fn set_live(&mut self, on: bool) {
        match (on, self.live.is_some()) {
            (true, false) => {
                // Join transmissions already open at their newest audio.
                let mut live = Vec::new();
                for c in self.chains.iter_mut().filter(|c| c.records_audio()) {
                    live.push(LiveAudio::Start {
                        id: c.id,
                        freq: c.tuned.freq,
                        priority: c.tuned.priority,
                        audio_rate: c.audio_rate,
                    });
                    c.live_sent =
                        Some(c.emitted + c.pending.len().saturating_sub(c.audio_rate as usize / 5));
                }
                for c in &mut self.chains {
                    for rec in c.calls.iter_mut().flatten() {
                        rec.live = true;
                        live.push(LiveAudio::Start {
                            id: rec.id,
                            freq: c.tuned.freq,
                            priority: c.tuned.priority,
                            audio_rate: crate::dmr::vocoder::AUDIO_RATE,
                        });
                    }
                }
                self.live = Some(live);
            }
            (false, true) => {
                // Whoever listens next must not be told these are on the air.
                self.live_ends
                    .extend(self.live.take().into_iter().flatten());
                for c in &mut self.chains {
                    if c.live_sent.take().is_some() {
                        self.live_ends.push(LiveAudio::End { id: c.id });
                    }
                    for rec in c.calls.iter_mut().flatten() {
                        if std::mem::take(&mut rec.live) {
                            self.live_ends.push(LiveAudio::End { id: rec.id });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Live audio since the last call (while live audio is off, only the
    /// ends of what was playing).
    pub fn take_live(&mut self, into: &mut Vec<LiveAudio>) {
        into.append(&mut self.live_ends);
        if let Some(l) = &mut self.live {
            into.append(l);
        }
    }

    fn feed_live(&mut self) {
        let Some(live) = &mut self.live else { return };
        for c in self.chains.iter_mut().filter(|c| c.records_audio()) {
            let sent = *c.live_sent.get_or_insert_with(|| {
                live.push(LiveAudio::Start {
                    id: c.id,
                    freq: c.tuned.freq,
                    priority: c.tuned.priority,
                    audio_rate: c.audio_rate,
                });
                // Opened while live audio is on: from its first sample.
                c.emitted
            });
            let total = c.emitted + c.pending.len();
            if total > sent {
                let from = sent.saturating_sub(c.emitted);
                live.push(LiveAudio::Audio {
                    id: c.id,
                    samples: c.pending[from..].to_vec(),
                });
                c.live_sent = Some(total);
            }
        }
    }

    /// Steady carriers found since the last call (frequencies, Hz). Each
    /// is already locked out in this scanner; keep it locked out with
    /// [`Scanner::set_lockouts`] or the slot's flags if the lockouts are
    /// set again.
    pub fn take_spurs(&mut self) -> Vec<f64> {
        std::mem::take(&mut self.new_spurs)
    }

    /// Whether `freq` falls in a lockout range (a slot's own record flag
    /// is apart from these).
    pub fn is_locked_out(&self, freq: f64) -> bool {
        self.lockouts
            .iter()
            .any(|&(lo, hi)| freq >= lo && freq <= hi)
    }

    fn locked_out(&self, freq: f64) -> bool {
        self.is_locked_out(freq) || self.is_elsewhere(freq)
    }

    /// Whether `freq` comes from somewhere else (see
    /// [`Scanner::set_elsewhere`]).
    pub fn is_elsewhere(&self, freq: f64) -> bool {
        self.elsewhere
            .is_some_and(|(lo, hi)| freq >= lo && freq <= hi)
    }

    /// A frequency range (Hz) another receiver is recording: don't record it
    /// here too. A recording in progress inside it is closed now.
    pub fn set_elsewhere(&mut self, range: Option<(f64, f64)>, out: &mut Vec<Output>) {
        if self.elsewhere == range {
            return;
        }
        self.elsewhere = range;
        if let Some((lo, hi)) = range {
            self.close_where(|c| c.tuned.freq >= lo && c.tuned.freq <= hi, out);
        }
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Ignore the input until resumed, because a transmitter next to the
    /// antenna is overloading the receiver. Time goes on, but nothing opens,
    /// and the noise floor and the interference guards learn nothing.
    /// Recordings in progress end here, and those not yet past the minimum
    /// length are dropped: they are most likely the overload itself.
    pub fn set_paused(&mut self, on: bool, out: &mut Vec<Output>) {
        if on == self.paused {
            return;
        }
        self.paused = on;
        if !on {
            return;
        }
        for mut c in std::mem::take(&mut self.chains) {
            if c.records_audio() && !c.confirmed {
                self.end_packets(&mut c);
                end_live(&mut self.live, &mut c);
            } else {
                self.chains.push(c);
            }
        }
        if let Some(last) = self.last_block {
            let mut events = std::mem::take(&mut self.events);
            events.clear();
            self.detector.finish(last, &mut events);
            for e in events.drain(..) {
                self.on_event(e, out);
            }
            self.events = events;
        }
        // Nothing that opens later may reach back into the overload.
        self.history.clear();
    }

    /// Set the lockout and priority flags of the watched slot at `freq` (Hz,
    /// within 1 Hz). A recording in progress on a slot that is locked out
    /// is closed now. Returns false if no watched slot is there.
    pub fn set_slot_flags(
        &mut self,
        freq: f64,
        locked_out: bool,
        priority: bool,
        out: &mut Vec<Output>,
    ) -> bool {
        let Some(i) = self.detector.slot_at(freq) else {
            return false;
        };
        self.detector.set_flags(i, locked_out, priority);
        if locked_out {
            self.close_where(|c| c.slot == i, out);
        }
        true
    }

    /// Frequency ranges that are never recorded, on top of the slots' own
    /// flags (for signals a grid slot retunes onto). Recordings in progress
    /// inside a range are closed now.
    pub fn set_lockouts(&mut self, ranges: Vec<(f64, f64)>, out: &mut Vec<Output>) {
        self.lockouts = ranges;
        let locked: Vec<f64> = self
            .chains
            .iter()
            .map(|c| c.tuned.freq)
            .filter(|&f| self.locked_out(f))
            .collect();
        self.close_where(|c| locked.contains(&c.tuned.freq), out);
    }

    /// Watch another channel plan, without stopping: the channel list was
    /// edited. Channels that are the same as before (their names and flags
    /// may differ) go on undisturbed, with the recordings open on them, whose
    /// new names are put into `out`. A recording on any other channel is
    /// closed now. Set the slots' flags and lockouts again afterwards.
    pub fn replan(&mut self, plan: &[Slot], out: &mut Vec<Output>) {
        let gone: Vec<bool> = self
            .detector
            .slots()
            .iter()
            .map(|w| !plan.iter().any(|s| w.slot.same_channel(s)))
            .collect();
        self.close_where(|c| gone[c.slot], out);
        let now = self.detector.replan(plan);
        let slots = self.detector.slots();
        // Closed above, or without a last block there are none.
        self.chains.retain(|c| now[c.slot].is_some());
        for c in &mut self.chains {
            c.slot = now[c.slot].expect("kept above");
            let s = &slots[c.slot].slot;
            c.tuned.priority = s.priority;
            c.tuned.pair = s.pair;
            c.tuned.transcribe = s.transcribe;
            c.tuned.decode = s.decode;
            if c.tuned.name != s.name || c.tuned.sites != s.sites {
                c.tuned.name = s.name.clone();
                c.tuned.sites = s.sites.clone();
                if let Some(t) = self.tapped.get_mut(&c.id) {
                    t.slot = c.tuned.clone();
                }
                let calls = c.calls.iter().flatten().map(|r| r.id);
                for id in calls.chain(c.confirmed.then_some(c.id)) {
                    out.push(Output::Relabel {
                        id,
                        slot: c.tuned.clone(),
                    });
                }
            }
        }
        // A new slot has no past: nothing before now opens its audio.
        for (_, snrs) in &mut self.history {
            let mut v = vec![f32::NEG_INFINITY; slots.len()];
            for (i, j) in now.iter().enumerate() {
                if let Some(j) = *j {
                    v[j] = snrs[i];
                }
            }
            *snrs = v.into();
        }
        let old = std::mem::take(&mut self.ft8);
        self.ft8 = ft8_monitors(&self.detector, &mut self.bank, old);
    }

    /// Close the transmissions of chains matching `pick` as if their signal
    /// had just stopped.
    fn close_where(&mut self, pick: impl Fn(&Channel) -> bool, out: &mut Vec<Output>) {
        let Some(last) = self.last_block else { return };
        let slots: Vec<usize> = self
            .chains
            .iter()
            .filter(|c| pick(c))
            .map(|c| c.slot)
            .collect();
        let mut events = std::mem::take(&mut self.events);
        events.clear();
        for i in slots {
            self.detector.close(i, last, &mut events);
        }
        for e in events.drain(..) {
            self.on_event(e, out);
        }
        self.events = events;
    }

    /// End of stream: close all open transmissions.
    pub fn finish(&mut self, out: &mut Vec<Output>) {
        self.catch_up(out);
        // What is still open closes knowing about its packets.
        for mut c in std::mem::take(&mut self.chains) {
            self.send_packets(&mut c, 0.0);
            self.chains.push(c);
        }
        let heard = self.packets.as_mut().map(|w| w.finish());
        self.packets_heard(heard.unwrap_or_default(), out);
        if let Some(last) = self.last_block {
            let mut events = std::mem::take(&mut self.events);
            events.clear();
            self.detector.finish(last, &mut events);
            for e in events.drain(..) {
                self.on_event(e, out);
            }
            self.events = events;
        }
        for i in 0..self.ft8.len() {
            let slots = self.ft8[i].finish();
            self.emit_ft8(i, slots, out);
        }
        let heard = self.packets.as_mut().map(|w| w.finish());
        self.packets_heard(heard.unwrap_or_default(), out);
    }

    /// Hand the packet decoder a channel's audio, if it runs apart and there
    /// are this many seconds of it.
    fn send_packets(&mut self, c: &mut Channel, at_least: f64) {
        let Some(w) = &mut self.packets else { return };
        let audio = c.demod.take_packet_audio((at_least * c.rate) as usize);
        if !audio.is_empty() {
            self.tapped.entry(c.id).or_insert_with(|| Tapped {
                slot: c.tuned.clone(),
                audio_t0: c.audio_t0,
                rate: c.rate,
            });
            w.push(c.id, c.rate, audio);
            self.stats.packets_dropped = w.dropped;
        }
    }

    /// The same for a channel about to close: the rest of its audio.
    fn end_packets(&mut self, c: &mut Channel) {
        self.send_packets(c, 0.0);
        if let Some(w) = &mut self.packets
            && self.tapped.contains_key(&c.id)
        {
            w.end(c.id);
        }
    }

    /// Put out what the packet decoder found, and tell the channels.
    fn packets_heard(&mut self, heard: Vec<(u64, Heard)>, out: &mut Vec<Output>) {
        for (id, h) in heard {
            if let Some(c) = self.chains.iter_mut().find(|c| c.id == id) {
                c.demod.packet_heard(&h);
            }
            match h {
                Heard::Preamble => {}
                Heard::Frame { frame, at_sample } => {
                    let Some(t) = self.tapped.get(&id) else {
                        continue;
                    };
                    let per = self.bank.params().sample_rate / t.rate;
                    let at = t.audio_t0 + (at_sample as f64 * per) as i64;
                    self.stats.packets += 1;
                    out.push(Output::Packet(Packet {
                        slot: t.slot.clone(),
                        time: self.clock.time_at(at.max(0) as u64),
                        frame,
                    }));
                }
                Heard::End => {
                    self.tapped.remove(&id);
                }
            }
        }
    }

    /// Feed the FT8 slots a block, and emit what their decoders finished.
    fn run_ft8(&mut self, block: &Block, out: &mut Vec<Output>) {
        for i in 0..self.ft8.len() {
            let m = &mut self.ft8[i];
            // A locked-out FT8 channel costs nothing: not even demodulated.
            if self.detector.slots()[m.slot].slot.locked_out {
                m.pause();
            } else {
                m.process(block, &self.clock);
            }
            let slots = m.take();
            self.emit_ft8(i, slots, out);
        }
    }

    fn emit_ft8(
        &mut self,
        i: usize,
        slots: Vec<crate::ft8::monitor::SlotDecodes>,
        out: &mut Vec<Output>,
    ) {
        let m = &self.ft8[i];
        self.stats.ft8_dropped = self.ft8.iter().map(|m| m.dropped).sum();
        for s in slots {
            for d in s.decodes {
                self.stats.ft8 += 1;
                out.push(Output::Ft8(Ft8Spot {
                    slot: m.tuned.clone(),
                    time: s.start,
                    decode: d,
                }));
            }
        }
    }

    fn on_block(&mut self, block: Block, out: &mut Vec<Output>) {
        self.stats.blocks += 1;
        self.last_block = Some(block.index);
        if let Some(w) = &mut self.packets {
            let heard = w.take();
            self.packets_heard(heard, out);
        }
        if self.paused {
            self.spare.push(block.bins);
            for m in &mut self.ft8 {
                m.pause();
            }
            return;
        }
        let block = Arc::new(block);

        let mut events = std::mem::take(&mut self.events);
        events.clear();
        self.detector.update(&block, &mut events);
        // Per slot, the SNR that gates its audio (see Detector::squelch_db).
        let snrs: Arc<[f32]> = (0..self.detector.slots().len())
            .map(|i| self.detector.squelch_db(i))
            .collect();
        self.history.push_back((block.clone(), snrs.clone()));
        while self.history.len() > self.history_len {
            let (old, _) = self.history.pop_front().unwrap();
            if let Ok(b) = Arc::try_unwrap(old) {
                self.spare.push(b.bins);
            }
        }

        // Existing chains process this block (new chains catch up from
        // history when they open, below).
        // A chain on an auto-detect slot runs FM plus four digital receivers,
        // a few hundred µs per block on a Pi, so even two of them are worth
        // spreading over the cores (on one thread, three linked repeaters
        // keyed together outran a Pi 4 and the input ring overflowed).
        let close = self.cfg.detector.close_db;
        if self.cfg.parallel && self.chains.len() >= PARALLEL_CHAINS {
            self.chains
                .par_iter_mut()
                .for_each(|c| c.process(&block, snrs[c.slot] >= close));
        } else {
            for c in &mut self.chains {
                c.process(&block, snrs[c.slot] >= close);
            }
        }

        if self.packets.is_some() {
            let mut chains = std::mem::take(&mut self.chains);
            for c in &mut chains {
                self.send_packets(c, PACKET_CHUNK_SECS);
            }
            self.chains = chains;
        }

        for e in events.drain(..) {
            self.on_event(e, out);
        }
        self.events = events;

        self.run_ft8(&block, out);
        self.feed_live();

        // Confirm transmissions that passed the minimum length, and stream
        // audio that can no longer be trimmed away by a close.
        let block_secs = self.bank.params().block_secs();
        let holdback = self.holdback_secs();
        let min_blocks = (self.cfg.min_len / block_secs).ceil() as u64;
        let preroll = self.detector.signal_offset_blocks();
        let mut emit = Emit {
            clock: &self.clock,
            stats: &mut self.stats,
            params: self.bank.params(),
            next_id: &mut self.next_id,
            live: &mut self.live,
        };
        for c in &mut self.chains {
            emit.packets(c, out);
            emit.calls(snrs[c.slot], c, out);
            if c.audio && !c.records_audio() {
                // Turned out digital: its FM recording is only noise.
                c.audio = false;
                emit.stats.discarded_digital += 1;
                emit.end_live(c);
                if c.confirmed {
                    out.push(Output::Discard { id: c.id });
                }
            }
            if !c.records_audio() {
                continue;
            }
            if !c.confirmed {
                // Only time with the signal present counts, not hang time.
                if let SlotState::Active { start } = self.detector.state(c.slot) {
                    if block.index + 1 >= start + preroll + min_blocks
                        && c.demod.played_secs() >= self.cfg.min_len
                    {
                        c.confirmed = true;
                        out.push(Output::Open(Self::tx_start(&self.clock, c)));
                    }
                }
            }
            if c.confirmed {
                c.drain_ready((holdback * c.audio_rate as f64).ceil() as usize, out);
            }
        }
        self.stats.max_concurrent = self.stats.max_concurrent.max(self.chains.len());
        if self.cfg.spur_secs > 0.0 {
            self.drop_spurs(out);
        }
    }

    /// Throw away recordings that turned out to be steady carriers, and
    /// lock their frequencies out.
    fn drop_spurs(&mut self, out: &mut Vec<Output>) {
        let found: Vec<usize> = self
            .chains
            .iter_mut()
            .enumerate()
            .filter_map(|(i, c)| c.demod.is_spur().then_some(i))
            .collect();
        for i in found.into_iter().rev() {
            let mut c = self.chains.swap_remove(i);
            self.end_packets(&mut c);
            end_live(&mut self.live, &mut c);
            if c.confirmed {
                out.push(Output::Discard { id: c.id });
            }
            let f = c.tuned.freq;
            let half = (self.cfg.grid_tune_step / 2.0).max(500.0);
            self.lockouts.push((f - half, f + half));
            self.new_spurs.push(f);
            self.stats.spurs += 1;
        }
    }

    /// What emitting a removed channel's outputs needs (see [`Emit`]).
    fn emitter(&mut self) -> Emit<'_> {
        Emit {
            clock: &self.clock,
            stats: &mut self.stats,
            params: self.bank.params(),
            next_id: &mut self.next_id,
            live: &mut self.live,
        }
    }

    /// Audio held back so that a close can trim the hang time.
    fn holdback_secs(&self) -> f64 {
        self.detector.hang_blocks() as f64 * self.bank.params().block_secs() + 0.1
    }

    fn tx_start(clock: &SampleClock, c: &Channel) -> TxStart {
        let s = c.audio_t0.max(0) as u64;
        TxStart {
            id: c.id,
            slot: c.tuned.clone(),
            start_sample: s,
            start_time: clock.time_at(s),
            audio_rate: c.audio_rate,
        }
    }

    fn on_event(&mut self, e: Event, out: &mut Vec<Output>) {
        match e {
            Event::Open {
                slot,
                start_block,
                block,
            } => {
                let ws = &self.detector.slots()[slot];
                if ws.slot.mode == Mode::Ft8 {
                    // Watched all the time (see `run_ft8`), not per signal.
                    return;
                }
                self.stats.opened += 1;
                if ws.slot.locked_out || !demod::supports(ws.slot.mode) {
                    self.stats.not_recorded += 1;
                    return;
                }
                let mut tuned = ws.slot.clone();
                let mut offset = ws.offset_hz;
                // Capture centre frequency.
                let fc = ws.slot.passband_centre() - ws.offset_hz;
                if ws.slot.origin == SlotOrigin::Grid
                    && ws.slot.mode.is_ssb()
                    && self.cfg.ssb_tune_step > 0.0
                {
                    // SSB: tune the carrier found from the speech's edge.
                    if let Some(carrier) = self.detector.ssb_carrier_hz(slot) {
                        let step = self.cfg.ssb_tune_step;
                        let snapped = ((fc + carrier) / step).round() * step;
                        offset += snapped - ws.slot.freq;
                        tuned.freq = snapped;
                    }
                } else if ws.slot.origin == SlotOrigin::Grid && self.cfg.grid_tune_step > 0.0 {
                    let centre = self.detector.centroid_hz(slot);
                    let rf = fc + centre;
                    let snapped = (rf / self.cfg.grid_tune_step).round() * self.cfg.grid_tune_step;
                    offset += snapped - ws.slot.freq;
                    tuned.freq = snapped;
                    // A grid slot pulled onto the tuner's DC residual (the
                    // notch's skirt) is not a transmission.
                    if offset.abs() < self.cfg.detector.dc_notch_hz {
                        self.stats.not_recorded += 1;
                        return;
                    }
                }
                if self.locked_out(tuned.freq) {
                    self.stats.not_recorded += 1;
                    return;
                }
                // A signal between two grid windows can open both; once
                // retuned they land on the same frequency. Keep the first.
                let dup = self.chains.iter().any(|c| {
                    (c.tuned.freq - tuned.freq).abs() < c.tuned.bandwidth.min(tuned.bandwidth) / 2.0
                });
                if dup {
                    self.stats.duplicates += 1;
                    return;
                }
                let ex = self.bank.extractor(offset, ws.slot.bandwidth);
                let cfg = self.cfg.for_slot(&ws.slot);
                let Some(dm) = demod::build(&ws.slot, ex.output_rate(), &cfg) else {
                    // `supports` said yes above.
                    unreachable!("no demodulator for {:?}", ws.slot.mode);
                };
                let first = self
                    .history
                    .iter()
                    .map(|(b, _)| b)
                    .find(|b| b.index >= start_block)
                    .cloned();
                let audio_t0 = match &first {
                    Some(b) => b.first_sample as i64 - (self.bank.params().overlap() / 2) as i64,
                    None => 0,
                };
                let mut c =
                    Channel::new(self.next_id, slot, tuned, ex, dm, cfg.audio_rate, audio_t0);
                self.next_id += 1;
                let close = self.cfg.detector.close_db;
                for (b, snrs) in self
                    .history
                    .iter()
                    .filter(|(b, _)| b.index >= start_block && b.index <= block)
                {
                    c.process(b, snrs[slot] >= close);
                }
                self.chains.push(c);
            }
            Event::Close {
                slot,
                start_block,
                end_block,
                peak_snr_db,
                mean_snr_db,
            } => {
                let Some(pos) = self.chains.iter().position(|c| c.slot == slot) else {
                    return;
                };
                let mut c = self.chains.swap_remove(pos);
                self.end_packets(&mut c);
                let p = *self.bank.params();
                let snr = self.detector.snr_db(c.slot);
                self.emitter().packets(&mut c, out);
                if !c.records_audio() {
                    // End digital calls still open.
                    c.flush();
                    self.emitter().calls(snr, &mut c, out);
                    return;
                }
                end_live(&mut self.live, &mut c);
                let end_sample = (end_block + 1) * p.hop as u64;
                let signal_start =
                    (start_block + self.detector.signal_offset_blocks()) * p.hop as u64;
                let signal_secs = end_sample.saturating_sub(signal_start) as f64 / p.sample_rate;
                if !c.confirmed && signal_secs < self.cfg.min_len {
                    self.stats.discarded_short += 1;
                    return;
                }
                if !c.confirmed && c.demod.played_secs() < self.cfg.min_len {
                    self.stats.discarded_silent += 1;
                    return;
                }
                if !c.confirmed {
                    out.push(Output::Open(Self::tx_start(&self.clock, &c)));
                }
                // Keep audio up to the end of the signal plus the tail.
                let keep_until = end_sample as f64 + self.cfg.tail * p.sample_rate;
                let keep_audio = ((keep_until - c.audio_t0 as f64) / p.sample_rate
                    * c.audio_rate as f64)
                    .max(0.0) as usize;
                c.flush();
                // A transmission that went from FM to digital within the
                // hang time: end its calls too.
                let mut emit = self.emitter();
                emit.packets(&mut c, out);
                emit.calls(snr, &mut c, out);
                let total = c.emitted + c.pending.len();
                if keep_audio < total {
                    let cut = keep_audio.saturating_sub(c.emitted);
                    c.pending.truncate(cut);
                }
                c.drain_ready(0, out);
                self.stats.recorded += 1;
                out.push(Output::Close(TxEnd {
                    id: c.id,
                    end_sample,
                    signal_secs,
                    peak_snr_db,
                    mean_snr_db,
                    tone: c.demod.tags().tone,
                    digital: None,
                }));
            }
        }
    }
}

/// What emitting a channel's outputs needs from the scanner, borrowed apart
/// from its chains.
struct Emit<'a> {
    clock: &'a SampleClock,
    stats: &'a mut ScannerStats,
    params: &'a BankParams,
    next_id: &'a mut u64,
    live: &'a mut Option<Vec<LiveAudio>>,
}

impl Emit<'_> {
    /// A channel's decoded packets.
    fn packets(&mut self, c: &mut Channel, out: &mut Vec<Output>) {
        let (clock, stats, p) = (self.clock, &mut *self.stats, self.params);
        for d in c.demod.take_frames() {
            let at = c.audio_t0 + (d.at_sample as f64 * p.sample_rate / c.rate) as i64;
            stats.packets += 1;
            out.push(Output::Packet(Packet {
                slot: c.tuned.clone(),
                time: clock.time_at(at.max(0) as u64),
                frame: d.frame,
            }));
        }
    }

    /// Turn a channel's digital call events into recordings: each call is
    /// its own transmission, opened as it starts (sync has already shown
    /// it is real) and streamed as its voice arrives.
    fn calls(&mut self, snr_db: f32, c: &mut Channel, out: &mut Vec<Output>) {
        let (clock, p) = (self.clock, self.params);
        let (stats, next_id, live) = (&mut *self.stats, &mut *self.next_id, &mut *self.live);
        use crate::demod::Call;
        use crate::dmr::vocoder::AUDIO_RATE;
        for rec in c.calls.iter_mut().flatten() {
            rec.peak_snr_db = rec.peak_snr_db.max(snr_db);
            rec.snr_sum += snr_db as f64;
            rec.blocks += 1;
        }
        let stream = |c: &Channel, at: u64| -> u64 {
            (c.audio_t0 + (at as f64 * p.sample_rate / c.rate) as i64).max(0) as u64
        };
        for e in c.demod.take_calls() {
            match e {
                Call::Start {
                    key,
                    at_sample,
                    info,
                } => {
                    let start = stream(c, at_sample);
                    let id = *next_id;
                    *next_id += 1;
                    // Recorded under the call's mode, whatever the slot's
                    // (an NBFM slot that found a digital call).
                    let mut slot = c.tuned.clone();
                    slot.mode = info.mode();
                    out.push(Output::Open(TxStart {
                        id,
                        slot,
                        start_sample: start,
                        start_time: clock.time_at(start),
                        audio_rate: AUDIO_RATE,
                    }));
                    if let Some(l) = live.as_mut() {
                        l.push(LiveAudio::Start {
                            id,
                            freq: c.tuned.freq,
                            priority: c.tuned.priority,
                            audio_rate: AUDIO_RATE,
                        });
                    }
                    c.calls[key as usize & 1] = Some(CallRec {
                        id,
                        start,
                        peak_snr_db: snr_db,
                        snr_sum: snr_db as f64,
                        blocks: 1,
                        live: live.is_some(),
                        codec: info.codec(),
                    });
                }
                Call::Voice { key, frames, audio } => {
                    let Some(rec) = &c.calls[key as usize & 1] else {
                        continue;
                    };
                    if rec.live
                        && let Some(l) = live.as_mut()
                    {
                        l.push(LiveAudio::Audio {
                            id: rec.id,
                            samples: audio.clone(),
                        });
                    }
                    out.push(Output::Audio {
                        id: rec.id,
                        samples: audio,
                    });
                    if !frames.is_empty() {
                        out.push(Output::Ambe {
                            id: rec.id,
                            codec: rec.codec,
                            frames,
                        });
                    }
                }
                Call::End {
                    key,
                    at_sample,
                    info,
                } => {
                    let Some(rec) = c.calls[key as usize & 1].take() else {
                        continue;
                    };
                    if rec.live
                        && let Some(l) = live.as_mut()
                    {
                        l.push(LiveAudio::End { id: rec.id });
                    }
                    let end = stream(c, at_sample).max(rec.start);
                    stats.calls += 1;
                    stats.recorded += 1;
                    out.push(Output::Close(TxEnd {
                        id: rec.id,
                        end_sample: end,
                        signal_secs: (end - rec.start) as f64 / p.sample_rate,
                        peak_snr_db: rec.peak_snr_db,
                        mean_snr_db: (rec.snr_sum / rec.blocks as f64) as f32,
                        tone: None,
                        digital: Some(info),
                    }));
                }
            }
        }
    }

    fn end_live(&mut self, c: &mut Channel) {
        end_live(self.live, c);
    }
}

/// Tell live listeners a channel's audio has ended, if they were told it
/// started.
fn end_live(live: &mut Option<Vec<LiveAudio>>, c: &mut Channel) {
    if let (Some(live), Some(_)) = (live, c.live_sent.take()) {
        live.push(LiveAudio::End { id: c.id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::Agc;
    use std::f64::consts::PI;

    fn slot(freq: f64) -> Slot {
        Slot {
            freq,
            bandwidth: 16e3,
            deviation: 5e3,
            mode: Mode::Nbfm,
            priority: false,
            locked_out: false,
            record: true,
            transcribe: false,
            wide_audio: false,
            decode: true,
            name: None,
            origin: SlotOrigin::Grid,
            pair: None,
            sites: Vec::new(),
        }
    }

    fn params() -> BankParams {
        BankParams {
            sample_rate: 2_000_000.0,
            n: 1 << 15,
            hop: (1 << 15) / 4 * 3,
        }
    }

    /// Clean FM tone transmissions plus a little deterministic noise.
    fn scene(secs: f64, sigs: &[(f64, f64, f64, f64)]) -> Vec<Complex32> {
        scene_dev(secs, sigs, 3000.0)
    }

    /// Like `scene`, with the tone at `dev` Hz deviation.
    fn scene_dev(secs: f64, sigs: &[(f64, f64, f64, f64)], dev: f64) -> Vec<Complex32> {
        scene_amp(secs, sigs, dev, 0.1)
    }

    /// Like `scene_dev`, with carriers of amplitude `amp`.
    fn scene_amp(secs: f64, sigs: &[(f64, f64, f64, f64)], dev: f64, amp: f32) -> Vec<Complex32> {
        let fs = params().sample_rate;
        let n = (secs * fs) as usize;
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut x: Vec<Complex32> = (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let a = ((seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 2e-3;
                let b = ((seed & 0xff_ffff) as f32 / (1u64 << 24) as f32 - 0.5) * 2e-3;
                Complex32::new(a, b)
            })
            .collect();
        for &(off, tone, on, offt) in sigs {
            let mut ph = 0.0f64;
            for (i, v) in x.iter_mut().enumerate() {
                let t = i as f64 / fs;
                if t >= on && t < offt {
                    let f = off + dev * (2.0 * PI * tone * t).sin();
                    ph = (ph + 2.0 * PI * f / fs).rem_euclid(2.0 * PI);
                    *v += Complex32::from_polar(amp, ph as f32);
                }
            }
        }
        x
    }

    fn collect(x: &[Complex32], plan: &[Slot], cfg: ScannerConfig) -> (Vec<Output>, ScannerStats) {
        let mut s = Scanner::with_params(cfg, params(), 0.0, SystemTime::UNIX_EPOCH, plan);
        let mut out = Vec::new();
        for c in x.chunks(50_000) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        (out, s.stats())
    }

    #[test]
    fn a_pause_ignores_what_is_on_the_air_and_resumes() {
        // On the air from 0.5 s to 5 s; paused from 2 s to 3 s. A second
        // signal is there only while paused.
        let x = scene(6.0, &[(200e3, 1000.0, 0.5, 5.0), (-300e3, 700.0, 2.1, 2.9)]);
        let plan = [slot(200e3), slot(-300e3)];
        let mut s = Scanner::with_params(
            ScannerConfig::default(),
            params(),
            0.0,
            SystemTime::UNIX_EPOCH,
            &plan,
        );
        let mut out = Vec::new();
        for (i, c) in x.chunks(50_000).enumerate() {
            let t = i as f64 * 50_000.0 / params().sample_rate;
            s.set_paused((2.0..3.0).contains(&t), &mut out);
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        let starts: Vec<(f64, f64)> = out
            .iter()
            .filter_map(|o| match o {
                Output::Open(t) => Some((
                    t.slot.freq,
                    t.start_time
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .unwrap()
                        .as_secs_f64(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert!(starts.iter().all(|&(f, _)| f == 200e3), "{starts:?}");
        assert!(starts[1].1 > 2.95, "{starts:?}");
        let closed = out.iter().filter(|o| matches!(o, Output::Close(_)));
        assert_eq!(closed.count(), 2);
    }

    #[test]
    fn a_new_plan_leaves_the_channels_that_stay_alone() {
        // All on the air from 0.5 s to 5 s. At 2.5 s the first channel gets
        // a name, the second another bandwidth, and the third is added in
        // front of them, so every slot's number changes.
        let on = |f: f64, tone: f64| (f, tone, 0.5, 5.0);
        let x = scene(
            6.0,
            &[on(200e3, 1000.0), on(300e3, 700.0), on(-300e3, 500.0)],
        );
        let named = Slot {
            name: Some("Net".into()),
            priority: true,
            ..slot(200e3)
        };
        let narrow = Slot {
            bandwidth: 11e3,
            ..slot(300e3)
        };
        let run = |replan: bool| {
            let mut s = Scanner::with_params(
                ScannerConfig::default(),
                params(),
                0.0,
                SystemTime::UNIX_EPOCH,
                &[slot(200e3), slot(300e3)],
            );
            let mut out = Vec::new();
            for (i, c) in x.chunks(50_000).enumerate() {
                if replan && i == 100 {
                    s.replan(&[slot(-300e3), named.clone(), narrow.clone()], &mut out);
                }
                s.push(c, &mut out);
            }
            s.finish(&mut out);
            out
        };
        let (before, after) = (run(false), run(true));
        let opens = |out: &[Output], f: f64| -> Vec<u64> {
            let id = |o: &Output| match o {
                Output::Open(t) if t.slot.freq == f => Some(t.id),
                _ => None,
            };
            out.iter().filter_map(id).collect()
        };
        assert_eq!(opens(&before, 200e3).len(), 1);
        let kept = opens(&after, 200e3);
        assert_eq!(kept.len(), 1);
        // Sample for sample the recording there would have been.
        let was = audio_of(&before, opens(&before, 200e3)[0]);
        assert_eq!(audio_of(&after, kept[0]), was);
        let labels: Vec<_> = after
            .iter()
            .filter_map(|o| match o {
                Output::Relabel { id, slot } => Some((*id, slot.name.as_deref())),
                _ => None,
            })
            .collect();
        assert_eq!(labels, [(kept[0], Some("Net"))]);
        assert_eq!(opens(&after, 300e3).len(), 2, "split where it changed");
        assert_eq!(opens(&after, -300e3).len(), 1, "heard once it is watched");
        let closed = after.iter().filter(|o| matches!(o, Output::Close(_)));
        assert_eq!(closed.count(), 4);
    }

    fn audio_of(out: &[Output], id: u64) -> Vec<f32> {
        out.iter()
            .filter_map(|o| match o {
                Output::Audio { id: i, samples } if *i == id => Some(samples.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn records_two_overlapping_transmissions() {
        let x = scene(4.0, &[(-200e3, 1000.0, 0.5, 2.5), (300e3, 700.0, 1.0, 3.0)]);
        let plan: Vec<Slot> = (-16..=16).map(|k| slot(k as f64 * 25e3)).collect();
        let cfg = ScannerConfig {
            detector: DetectorParams {
                hang: 0.5,
                ..Default::default()
            },
            ..Default::default()
        };
        let (out, stats) = collect(&x, &plan, cfg);
        let opens: Vec<&TxStart> = out
            .iter()
            .filter_map(|o| match o {
                Output::Open(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(opens.len(), 2, "{stats:?}");
        assert_eq!(stats.max_concurrent, 2);
        for (s, tone, on, off) in [(opens[0], 1000.0, 0.5, 2.5), (opens[1], 700.0, 1.0, 3.0)] {
            let audio = audio_of(&out, s.id);
            let start = s.start_sample as f64 / params().sample_rate;
            assert!(start > on - 0.35 && start < on, "start {start}");
            let len = audio.len() as f64 / 8000.0;
            let expect = off - start + 0.2;
            assert!((len - expect).abs() < 0.06, "len {len} expect {expect}");
            // Dominant tone via zero crossings in the middle of the signal.
            let a = ((on + 0.2 - start) * 8000.0) as usize;
            let b = ((off - 0.2 - start) * 8000.0) as usize;
            let mid = &audio[a..b];
            let zc = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
            let f = zc / ((b - a) as f64 / 8000.0);
            assert!((f - tone).abs() < 10.0, "tone {f}");
            // Level: the AGC puts a steady tone's RMS at its target.
            let rms = (mid.iter().map(|v| v * v).sum::<f32>() / mid.len() as f32).sqrt();
            assert!((rms / Agc::TARGET - 1.0).abs() < 0.12, "rms {rms}");
            let close = out
                .iter()
                .find_map(|o| match o {
                    Output::Close(e) if e.id == s.id => Some(e.clone()),
                    _ => None,
                })
                .unwrap();
            assert!((close.signal_secs - (off - on)).abs() < 0.08, "{close:?}");
        }
    }

    #[test]
    fn a_wide_audio_slot_records_past_the_voice_band() {
        // 5 kHz is above what 8 kHz audio can hold.
        let x = scene(
            3.0,
            &[(-200e3, 5000.0, 0.5, 2.5), (300e3, 5000.0, 0.5, 2.5)],
        );
        let wide = Slot {
            wide_audio: true,
            decode: true,
            ..slot(-200e3)
        };
        let (out, _) = collect(&x, &[wide, slot(300e3)], ScannerConfig::default());
        let mut seen = 0;
        for o in &out {
            let Output::Open(s) = o else { continue };
            seen += 1;
            let audio = audio_of(&out, s.id);
            let rate = s.audio_rate as f64;
            let len = audio.len() as f64 / rate;
            assert!((2.1..2.6).contains(&len), "{len} s at {rate}");
            if !s.slot.wide_audio {
                assert_eq!(s.audio_rate, 8000);
                continue;
            }
            assert_eq!(s.audio_rate, 16_000);
            let mid = &audio[rate as usize..(1.8 * rate) as usize];
            let zc = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
            assert!((zc / 0.8 - 5000.0).abs() < 20.0, "tone {}", zc / 0.8);
        }
        assert_eq!(seen, 2);
    }

    #[test]
    fn light_and_full_deviation_record_at_the_same_level() {
        // A handheld's voice can deviate ~300 Hz where a repeater's reaches
        // 3 kHz: 20 dB apart with a fixed gain, level with the AGC.
        let level = |dev: f64, agc: bool| {
            let x = scene_dev(3.0, &[(100e3, 1000.0, 0.5, 2.5)], dev);
            let cfg = ScannerConfig {
                agc,
                ..Default::default()
            };
            let (out, _) = collect(&x, &[slot(100e3)], cfg);
            let Some(Output::Open(s)) = out.iter().find(|o| matches!(o, Output::Open(_))) else {
                panic!("no transmission")
            };
            let audio = audio_of(&out, s.id);
            let start = s.start_sample as f64 / params().sample_rate;
            let mid = &audio[((1.0 - start) * 8000.0) as usize..((2.3 - start) * 8000.0) as usize];
            let rms = (mid.iter().map(|v| v * v).sum::<f32>() / mid.len() as f32).sqrt();
            20.0 * rms.log10()
        };
        let (light, full) = (level(300.0, false), level(3000.0, false));
        assert!(
            (full - light - 20.0).abs() < 1.0,
            "fixed: {light} vs {full}"
        );
        let (light, full) = (level(300.0, true), level(3000.0, true));
        assert!((full - light).abs() < 1.0, "agc: {light} vs {full}");
        let target = 20.0 * Agc::TARGET.log10();
        assert!((light - target).abs() < 1.5, "agc level {light} dBFS");
    }

    #[test]
    fn off_grid_signals_retune_to_their_own_frequency() {
        // 5 kHz off the 25 kHz grid (like 147.520 between 147.500 and
        // 147.525), modulated by a slow tone so single blocks are lopsided.
        let sigs = [(120e3, 40.0, 0.5, 1.5), (-205e3, 55.0, 0.5, 1.5)];
        let x = scene(2.0, &sigs);
        let plan: Vec<Slot> = (-16..=16).map(|k| slot(k as f64 * 25e3)).collect();
        let (out, _) = collect(&x, &plan, ScannerConfig::default());
        let mut tuned: Vec<f64> = out
            .iter()
            .filter_map(|o| match o {
                Output::Open(s) => Some(s.slot.freq),
                _ => None,
            })
            .collect();
        tuned.sort_by(f64::total_cmp);
        assert_eq!(tuned, vec![-205e3, 120e3]);
    }

    #[test]
    fn noise_outside_the_signal_is_muted() {
        let x = scene(3.0, &[(100e3, 1000.0, 1.0, 2.0)]);
        let plan = vec![slot(100e3)];
        let (out, _) = collect(&x, &plan, ScannerConfig::default());
        let Some(Output::Open(s)) = out.iter().find(|o| matches!(o, Output::Open(_))) else {
            panic!("no transmission: {out:?}")
        };
        let audio = audio_of(&out, s.id);
        let start = s.start_sample as f64 / params().sample_rate;
        let rms = |a: &[f32]| (a.iter().map(|v| v * v).sum::<f32>() / a.len().max(1) as f32).sqrt();
        // Pre-roll before key-up, and the tail after key-down, are silent.
        let pre = &audio[..((1.0 - start - 0.03) * 8000.0) as usize];
        let post = &audio[((2.0 - start + 0.05) * 8000.0) as usize..];
        let mid = &audio[((1.2 - start) * 8000.0) as usize..((1.8 - start) * 8000.0) as usize];
        assert!(!pre.is_empty() && !post.is_empty());
        assert!(rms(pre) < 1e-3, "pre {}", rms(pre));
        assert!(rms(post) < 1e-3, "post {}", rms(post));
        assert!(rms(mid) > 0.05, "mid {}", rms(mid));
    }

    #[test]
    fn no_transients_at_key_up_or_key_down() {
        // Abrupt key-up/down at several block alignments: the loudest sample
        // must be the tone itself, not a click at the squelch edges.
        for (on, off) in [
            (0.5, 1.5),
            (0.5031, 1.5044),
            (0.5077, 1.5103),
            (0.5049, 1.5021),
        ] {
            let x = scene(2.5, &[(100e3, 400.0, on, off)]);
            let (out, _) = collect(&x, &[slot(100e3)], ScannerConfig::default());
            let Some(Output::Open(s)) = out.iter().find(|o| matches!(o, Output::Open(_))) else {
                panic!("no transmission")
            };
            let audio = audio_of(&out, s.id);
            let start = s.start_sample as f64 / params().sample_rate;
            let a = ((on + 0.3 - start) * 8000.0) as usize;
            let b = ((off - 0.3 - start) * 8000.0) as usize;
            let steady = audio[a..b].iter().fold(0.0f32, |m, v| m.max(v.abs()));
            let worst = audio.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(
                worst <= steady * 1.1,
                "on {on}: worst {worst} vs steady {steady}"
            );
        }
    }

    #[test]
    fn zero_filled_gap_mid_transmission() {
        // A 60 ms overrun gap (zeros) inside a transmission: one file, no
        // NaN, no clicks, no false opens elsewhere.
        let clean = scene(3.0, &[(100e3, 1000.0, 0.5, 2.5)]);
        let mut x = clean.clone();
        let fs = params().sample_rate;
        for v in &mut x[(1.5 * fs) as usize..(1.56 * fs) as usize] {
            *v = Complex32::default();
        }
        let plan: Vec<Slot> = (-8..=8).map(|k| slot(k as f64 * 25e3)).collect();
        let worst_jump = |x: &[Complex32]| {
            let (out, stats) = collect(x, &plan, ScannerConfig::default());
            assert_eq!(stats.recorded, 1, "{stats:?}");
            let audio: Vec<f32> = out
                .iter()
                .filter_map(|o| match o {
                    Output::Audio { samples, .. } => Some(samples.clone()),
                    _ => None,
                })
                .flatten()
                .collect();
            assert!(audio.iter().all(|v| v.is_finite()));
            audio
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0f32, f32::max)
        };
        let base = worst_jump(&clean);
        let gap = worst_jump(&x);
        // A click would jump far beyond the tone's own sample-to-sample step.
        assert!(gap < base * 1.2, "gap {gap} vs clean {base}");
    }

    #[test]
    fn short_transmissions_are_discarded() {
        let x = scene(2.0, &[(100e3, 1000.0, 0.5, 0.7)]);
        let plan = vec![slot(100e3)];
        let cfg = ScannerConfig {
            min_len: 0.5,
            ..Default::default()
        };
        let (out, stats) = collect(&x, &plan, cfg);
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(stats.discarded_short, 1);
    }

    #[test]
    fn locked_out_slot_is_not_recorded() {
        let x = scene(2.0, &[(100e3, 1000.0, 0.3, 1.5)]);
        let mut s = slot(100e3);
        s.locked_out = true;
        let (out, stats) = collect(&x, &[s], ScannerConfig::default());
        assert!(out.is_empty());
        assert_eq!(stats.not_recorded, 1);
    }

    /// Run `x` in chunks, calling `edit` once after `at` seconds.
    fn collect_with_edit(
        x: &[Complex32],
        plan: &[Slot],
        at: f64,
        edit: impl FnOnce(&mut Scanner, &mut Vec<Output>),
    ) -> (Vec<Output>, ScannerStats) {
        let mut s = Scanner::with_params(
            ScannerConfig::default(),
            params(),
            0.0,
            SystemTime::UNIX_EPOCH,
            plan,
        );
        let mut out = Vec::new();
        let split = (at * params().sample_rate) as usize;
        for c in x[..split].chunks(50_000) {
            s.push(c, &mut out);
        }
        edit(&mut s, &mut out);
        for c in x[split..].chunks(50_000) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        (out, s.stats())
    }

    #[test]
    fn a_shared_channel_on_the_air_goes_by_the_tone_heard() {
        let mut s = slot(100e3);
        s.name = Some("First".into());
        s.sites = [("First", 82.5), ("Second", 103.5)]
            .map(|(name, t)| crate::config::SlotSite {
                name: name.into(),
                tone: Some(crate::tone::Tone::Ctcss(t)),
            })
            .into();
        let x = scene_dev(4.0, &[(100e3, 103.5, 0.3, 3.9)], 600.0);
        let mut names = Vec::new();
        for at in [0.8, 3.5] {
            let plan = [s.clone()];
            collect_with_edit(&x, &plan, at, |s, _| names.push(s.active()[0].4.clone()));
        }
        assert_eq!(names, ["First", "Second"].map(|n| Some(n.to_string())));
    }

    fn closes(out: &[Output]) -> Vec<&TxEnd> {
        out.iter()
            .filter_map(|o| match o {
                Output::Close(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn locking_out_mid_transmission_ends_it_and_stops_new_ones() {
        // On 0.3-3.0 s; locked out at 1.5 s, unlocked at never.
        let x = scene(4.0, &[(100e3, 1000.0, 0.3, 3.0)]);
        let (out, stats) = collect_with_edit(&x, &[slot(100e3)], 1.5, |s, out| {
            assert!(s.set_slot_flags(100e3, true, false, out));
            assert!(!s.set_slot_flags(123e3, true, false, out), "no slot there");
        });
        let ends = closes(&out);
        assert_eq!(ends.len(), 1, "{stats:?}");
        // Ended at the lockout, not at key-down (2.7 s of signal).
        assert!(ends[0].signal_secs < 1.4, "{}", ends[0].signal_secs);
        assert!(s_opens(&out) == 1);
        assert!(
            stats.not_recorded >= 1,
            "re-opened but not recorded: {stats:?}"
        );
    }

    fn s_opens(out: &[Output]) -> usize {
        out.iter().filter(|o| matches!(o, Output::Open(_))).count()
    }

    /// Frequencies recorded from `sigs` (offset Hz, tone, on, off) over a
    /// 2 m style plan around 147 MHz: repeater outputs every 20 kHz from
    /// 147.000 to 147.100, a 25 kHz grid, and optionally the 10 kHz
    /// simplex raster.
    fn recorded_on_2m_plan(sigs: &[(f64, f64, f64, f64)], amp: f32, simplex: bool) -> Vec<f64> {
        let mut toml = String::from(
            "[profiles.p]\nspan = { start = \"146.200 MHz\", stop = \"147.800 MHz\" }\n\
             spacing = \"25 kHz\"\nbandwidth = \"16 kHz\"\ndeviation = \"5 kHz\"\n",
        );
        if simplex {
            toml += "simplex_spacing = \"10 kHz\"\n";
        }
        for k in 0..6 {
            toml += &format!(
                "[[profiles.p.repeaters]]\nname = \"R{k}\"\noutput = \"{} kHz\"\noffset = \"600 kHz\"\n",
                147_000 + 20 * k
            );
        }
        let profile = crate::config::ConfigFile::parse(&toml)
            .unwrap()
            .profile("p")
            .unwrap();
        let plan = profile.channel_plan().slots;
        let x = scene_amp(2.0, sigs, 3000.0, amp);
        let cfg = ScannerConfig {
            detector: DetectorParams {
                grid_window_hz: 25e3,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut s = Scanner::with_params(cfg, params(), 147e6, SystemTime::UNIX_EPOCH, &plan);
        let mut out = Vec::new();
        for c in x.chunks(50_000) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        let mut tuned: Vec<f64> = out
            .iter()
            .filter_map(|o| match o {
                Output::Open(t) => Some((t.slot.freq / 10.0).round() * 10.0),
                _ => None,
            })
            .collect();
        tuned.sort_by(f64::total_cmp);
        tuned
    }

    #[test]
    fn signals_between_repeaters_are_recorded() {
        // 147.010 and 147.050 sit 10 kHz from a repeater on each side. Their
        // 25 kHz grid positions are inside the repeaters' channels, so only
        // a grid slot just past the repeater's edge catches them; before,
        // neither repeater (not centred) nor any grid window took them.
        for simplex in [false, true] {
            for amp in [0.0005, 0.3] {
                let sigs = [(10e3, 40.0, 0.5, 1.5), (50e3, 55.0, 0.5, 1.5)];
                assert_eq!(
                    recorded_on_2m_plan(&sigs, amp, simplex),
                    vec![147.010e6, 147.050e6],
                    "simplex {simplex} amp {amp}"
                );
            }
        }
    }

    #[test]
    fn simplex_raster_records_each_signal_once_on_its_frequency() {
        // 147.580 and 146.560 (simplex, off the 25 kHz grid), 147.575 (on
        // it) and one repeater; strong or weak, each is recorded once.
        for amp in [0.0005, 0.3] {
            let sigs = [
                (580e3, 40.0, 0.5, 1.5),
                (-440e3, 55.0, 0.5, 1.5),
                (575e3 - 300e3, 70.0, 0.5, 1.5),
                (40e3, 90.0, 0.5, 1.5),
            ];
            assert_eq!(
                recorded_on_2m_plan(&sigs, amp, true),
                vec![146.560e6, 147.040e6, 147.275e6, 147.580e6],
                "amp {amp}"
            );
        }
    }

    #[test]
    fn simplex_neighbours_20_khz_apart_both_record() {
        let sigs = [(560e3, 40.0, 0.5, 1.5), (580e3, 55.0, 0.5, 1.5)];
        assert_eq!(
            recorded_on_2m_plan(&sigs, 0.01, true),
            vec![147.560e6, 147.580e6]
        );
    }

    /// Recordings opened and not thrown away later.
    fn kept_opens(out: &[Output]) -> Vec<&TxStart> {
        let gone: Vec<u64> = out
            .iter()
            .filter_map(|o| match o {
                Output::Discard { id } => Some(*id),
                _ => None,
            })
            .collect();
        out.iter()
            .filter_map(|o| match o {
                Output::Open(s) if !gone.contains(&s.id) => Some(s),
                _ => None,
            })
            .collect()
    }

    /// The plan for a digital signal at `freq`: one slot listed with its
    /// mode, or the plain 25 kHz NBFM grid, which has to find the mode itself.
    fn digital_plan(freq: f64, mode: Mode, listed: bool) -> Vec<Slot> {
        if !listed {
            return (-8..=8).map(|k| slot(k as f64 * 25e3)).collect();
        }
        let mut s = slot(freq);
        s.mode = mode;
        s.bandwidth = 11e3;
        s.origin = SlotOrigin::Listed;
        vec![s]
    }

    #[test]
    fn lockout_ranges_catch_retuned_grid_signals() {
        // An off-grid signal at 112.5 kHz heard by the 100 kHz grid slot,
        // which retunes onto it; a lockout at 112.5 kHz +/- 5 kHz stops it.
        let x = scene(3.0, &[(112.5e3, 1000.0, 0.3, 2.5)]);
        let plan = vec![slot(100e3), slot(125e3)];
        let (out, _) = collect(&x, &plan, ScannerConfig::default());
        assert_eq!(s_opens(&out), 1);
        let (out, stats) = collect_with_edit(&x, &plan, 0.0, |s, out| {
            s.set_lockouts(vec![(107.5e3, 117.5e3)], out);
        });
        assert_eq!(s_opens(&out), 0, "{stats:?}");
        assert!(stats.not_recorded >= 1);
        // Mid-transmission: closed at the edit.
        let (out, _) = collect_with_edit(&x, &plan, 1.2, |s, out| {
            s.set_lockouts(vec![(107.5e3, 117.5e3)], out);
        });
        let ends = closes(&out);
        assert_eq!(ends.len(), 1);
        assert!(ends[0].signal_secs < 1.1, "{}", ends[0].signal_secs);
    }

    #[test]
    fn live_audio_matches_the_recording_and_ends() {
        let x = scene(3.0, &[(100e3, 1000.0, 0.5, 2.0)]);
        let mut s = Scanner::with_params(
            ScannerConfig::default(),
            params(),
            0.0,
            SystemTime::UNIX_EPOCH,
            &[slot(100e3)],
        );
        s.set_live(true);
        let (mut out, mut live) = (Vec::new(), Vec::new());
        // When each live sample arrived vs when the recording got it.
        let (mut live_at, mut rec_at) = (Vec::new(), Vec::new());
        for (k, c) in x.chunks(20_000).enumerate() {
            s.push(c, &mut out);
            s.take_live(&mut live);
            for o in out.drain(..) {
                if let Output::Audio { samples, .. } = o {
                    rec_at.extend(std::iter::repeat_n(k, samples.len()));
                }
            }
            for l in &live {
                if let LiveAudio::Audio { samples, .. } = l {
                    live_at.extend(std::iter::repeat_n(k, samples.len()));
                }
            }
            if k == 0 {
                assert!(live.is_empty());
            }
            live.retain(|l| !matches!(l, LiveAudio::Audio { .. }));
        }
        s.finish(&mut out);
        s.take_live(&mut live);
        assert!(matches!(live[0], LiveAudio::Start { freq, .. } if freq == 100e3));
        assert!(matches!(live.last(), Some(LiveAudio::End { .. })));
        // Live audio arrives well before the recording's held-back copy.
        let i = rec_at.len() / 2;
        assert!(
            live_at[i] < rec_at[i],
            "live {} vs recorded {}",
            live_at[i],
            rec_at[i]
        );
        // Off: nothing more, and no cost.
        s.set_live(false);
        let mut more = Vec::new();
        s.push(&x[..20_000], &mut out);
        s.take_live(&mut more);
        assert!(more.is_empty());
    }

    /// Add band-limited noise (random-phase tones every 125 Hz across
    /// `centre` +/- `half` Hz, total RMS `rms`) from `on` to `off` seconds.
    fn add_noise_band(x: &mut [Complex32], centre: f64, half: f64, rms: f32, on: f64, off: f64) {
        let fs = params().sample_rate;
        let k = (half / 125.0) as i64;
        let n = (2 * k + 1) as f32;
        let mut seed = 99u32;
        let tones: Vec<(f64, f64)> = (-k..=k)
            .map(|j| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (
                    centre + j as f64 * 125.0,
                    seed as f64 / u32::MAX as f64 * 2.0 * PI,
                )
            })
            .collect();
        let a = rms / n.sqrt();
        for (i, v) in x.iter_mut().enumerate() {
            let t = i as f64 / fs;
            if t >= on && t < off {
                for &(f, p) in &tones {
                    *v += Complex32::from_polar(a, (2.0 * PI * f * t + p) as f32);
                }
            }
        }
    }

    #[test]
    fn noise_squelch_keeps_wideband_noise_out() {
        // Noise filling the slot (like a switching supply's hash) lifts its
        // power well over the open threshold, but it is not an FM signal.
        let mut x = scene(2.0, &[]);
        add_noise_band(&mut x, 100e3, 7000.0, 4e-4, 0.4, 1.6);
        let plan = vec![slot(100e3)];
        let off = ScannerConfig {
            noise_squelch_db: 0.0,
            ..Default::default()
        };
        let (out, stats) = collect(&x, &plan, off);
        assert_eq!(
            s_opens(&out),
            1,
            "power squelch alone records it: {stats:?}"
        );
        let (out, stats) = collect(&x, &plan, ScannerConfig::default());
        assert_eq!(s_opens(&out), 0, "{stats:?}");
        assert_eq!(stats.discarded_silent, 1, "{stats:?}");
        // A real transmission at the same power still records.
        let x = scene_amp(2.0, &[(100e3, 1000.0, 0.4, 1.6)], 3000.0, 4e-4);
        let (out, stats) = collect(&x, &plan, ScannerConfig::default());
        assert_eq!(s_opens(&out), 1, "{stats:?}");
    }

    #[test]
    fn transmissions_are_tagged_with_their_tone() {
        let fs = params().sample_rate;
        // Voice-band tone at 3 kHz deviation, plus a sub-audible part.
        let make = |sub: &dyn Fn(f64) -> f64| {
            let mut x = scene(3.0, &[]);
            let mut ph = 0.0f64;
            for (i, v) in x.iter_mut().enumerate() {
                let t = i as f64 / fs;
                if (0.4..2.6).contains(&t) {
                    let f = 100e3 + 3000.0 * (2.0 * PI * 1000.0 * t).sin() + sub(t);
                    ph = (ph + 2.0 * PI * f / fs).rem_euclid(2.0 * PI);
                    *v += Complex32::from_polar(0.1, ph as f32);
                }
            }
            let (out, _) = collect(&x, &[slot(100e3)], ScannerConfig::default());
            closes(&out).first().map(|e| e.tone)
        };
        let ctcss = make(&|t| 600.0 * (2.0 * PI * 127.3 * t).sin());
        assert_eq!(ctcss, Some(Some(Tone::Ctcss(127.3))));
        let w = crate::tone::dcs_word(0o244);
        let dcs = make(&|t| {
            let bit = (t * crate::tone::DCS_BAUD) as usize % 23;
            if (w >> bit) & 1 == 1 { 600.0 } else { -600.0 }
        });
        assert_eq!(
            dcs,
            Some(Some(Tone::Dcs {
                code: 0o244,
                inverted: false
            }))
        );
        assert_eq!(make(&|_| 0.0), Some(None));
    }

    #[test]
    fn steady_carriers_are_dropped_and_locked_out() {
        let fs = params().sample_rate;
        let cfg = ScannerConfig {
            spur_secs: 3.0,
            ..Default::default()
        };
        // A carrier with modulation `dev(t)` from 0.3 to 6 s.
        let run = |dev: &dyn Fn(f64) -> f64| {
            let mut x = scene(7.0, &[]);
            let mut ph = 0.0f64;
            for (i, v) in x.iter_mut().enumerate() {
                let t = i as f64 / fs;
                if (0.3..6.0).contains(&t) {
                    let f = 100e3 + dev(t) * (2.0 * PI * 800.0 * t).sin();
                    ph = (ph + 2.0 * PI * f / fs).rem_euclid(2.0 * PI);
                    *v += Complex32::from_polar(0.1, ph as f32);
                }
            }
            let mut s = Scanner::with_params(
                cfg.clone(),
                params(),
                0.0,
                SystemTime::UNIX_EPOCH,
                &[slot(100e3)],
            );
            let mut out = Vec::new();
            for c in x.chunks(50_000) {
                s.push(c, &mut out);
            }
            s.finish(&mut out);
            (out, s.stats(), s.take_spurs())
        };
        // Unmodulated, and a steady tone: spurs.
        for dev in [0.0, 2000.0] {
            let (out, stats, spurs) = run(&|_| dev);
            assert_eq!(stats.spurs, 1, "{dev}: {stats:?}");
            assert_eq!(spurs, vec![100e3]);
            assert!(closes(&out).is_empty(), "{dev}");
            let id = out
                .iter()
                .find_map(|o| match o {
                    Output::Open(s) => Some(s.id),
                    _ => None,
                })
                .unwrap();
            assert!(out.contains(&Output::Discard { id }));
        }
        // Speech-like (talking in bursts with pauses): kept.
        let (out, stats, spurs) = run(&|t| if t % 0.7 < 0.4 { 3000.0 } else { 0.0 });
        assert_eq!(stats.spurs, 0, "{stats:?}");
        assert!(spurs.is_empty());
        assert_eq!(closes(&out).len(), 1);
    }

    #[test]
    fn ft8_slots_decode_utc_slots_and_record_nothing() {
        use crate::ft8::{SYMBOL_SECS, encode, tests::gauss};
        let p = BankParams {
            sample_rate: 250_000.0,
            n: 4096,
            hop: 3072,
        };
        let fs = p.sample_rate;
        // The stream starts 1 s before a slot boundary.
        let t0 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_004);
        let dial = 50e3;
        let n = (16.6 * fs) as usize;
        let mut rng = gauss(5);
        // Complex noise of total power 2e-4: 2e-4 * 2500 / fs in 2500 Hz.
        let sigma = 0.01f32;
        let mut x: Vec<Complex32> = (0..n)
            .map(|_| Complex32::new(sigma * rng(), sigma * rng()))
            .collect();
        let noise_2500 = 2.0 * (sigma as f64).powi(2) * 2500.0 / fs;
        for (text, audio_hz, snr_db) in [
            ("CQ K7ABC CN85", 800.0, 10.0),
            ("K7ABC W7XYZ -15", 1900.0, -15.0),
        ] {
            let tones = encode(text).unwrap();
            let amp = (noise_2500 * 10f64.powf(snr_db / 10.0)).sqrt() as f32;
            let start = ((1.0 + 0.5) * fs) as usize;
            let per = (SYMBOL_SECS * fs) as usize;
            let mut ph = 0.0f64;
            for (k, &t) in tones.iter().enumerate() {
                let f = dial + audio_hz + t as f64 / SYMBOL_SECS;
                for i in 0..per {
                    ph = (ph + 2.0 * PI * f / fs).rem_euclid(2.0 * PI);
                    x[start + k * per + i] += Complex32::from_polar(amp, ph as f32);
                }
            }
        }
        let mut s = slot(dial);
        s.mode = Mode::Ft8;
        s.origin = SlotOrigin::Listed;
        s.bandwidth = crate::config::FT8_BANDWIDTH;
        // Not locked out; locked out (switched off) and back before the
        // slot; switched off during it.
        for (lock, want) in [(None, 2), (Some((0.2, 0.7)), 2), (Some((5.0, 6.0)), 0)] {
            let mut sc = Scanner::with_params(ScannerConfig::default(), p, 0.0, t0, &[s.clone()]);
            let mut out = Vec::new();
            for (i, c) in x.chunks(25_000).enumerate() {
                if let Some((off, on)) = lock {
                    let t = (i * 25_000) as f64 / fs;
                    let locked = t >= off && t < on;
                    sc.set_slot_flags(dial, locked, false, &mut out);
                }
                sc.push(c, &mut out);
            }
            sc.finish(&mut out);
            let stats = sc.stats();
            let mut spots: Vec<&Ft8Spot> = out
                .iter()
                .filter_map(|o| match o {
                    Output::Ft8(s) => Some(s),
                    _ => None,
                })
                .collect();
            assert_eq!(spots.len(), want, "{lock:?}: {stats:?}");
            assert_eq!(kept_opens(&out).len(), 0, "no recordings: {stats:?}");
            assert_eq!(stats.opened, 0);
            if want == 0 {
                continue;
            }
            spots.sort_by(|a, b| a.decode.offset_hz.total_cmp(&b.decode.offset_hz));
            assert_eq!(spots[0].decode.message.text, "CQ K7ABC CN85");
            assert_eq!(spots[1].decode.message.text, "K7ABC W7XYZ -15");
            for (sp, hz, snr) in [(spots[0], 800.0, 10.0), (spots[1], 1900.0, -15.0)] {
                assert_eq!(
                    sp.time,
                    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_005)
                );
                assert!((sp.decode.offset_hz - hz).abs() < 4.0, "{sp:?}");
                assert!(sp.decode.dt.abs() < 0.2, "{lock:?}: {sp:?}");
                assert!((sp.decode.snr_db - snr).abs() <= 3.0, "{sp:?}");
                assert_eq!(sp.slot.freq, dial);
            }
            assert_eq!(stats.ft8, 2);
        }
    }

    #[test]
    fn afsk_slots_decode_packets_instead_of_recording() {
        use crate::afsk::tests::{afsk_audio, ui_frame};
        let fs = params().sample_rate;
        let frame = ui_frame("KF7HVM", "APRS", &[("WIDE2", 1, false)], b">scanner test");
        // Audio at 31.25 kHz, held per sample at 2 MS/s.
        let audio = afsk_audio(&frame, 31250.0, 0.6, 0.6);
        let mut x = scene(1.5, &[]);
        let on = (0.3 * fs) as usize;
        let mut ph = 0.0f64;
        let len = (audio.len() as f64 / 31250.0 * fs) as usize;
        for i in 0..len + (0.1 * fs) as usize {
            let a = audio
                .get((i as f64 * 31250.0 / fs) as usize)
                .copied()
                .unwrap_or(0.0);
            let f = 100e3 + 5000.0 * a as f64;
            ph = (ph + 2.0 * PI * f / fs).rem_euclid(2.0 * PI);
            x[on + i] += Complex32::from_polar(0.1, ph as f32);
        }
        for listed in [true, false] {
            let mut s = slot(100e3);
            if listed {
                s.mode = Mode::Afsk1200;
                s.origin = SlotOrigin::Listed;
            }
            for packets_apart in [false, true] {
                let cfg = ScannerConfig {
                    packets_apart,
                    ..Default::default()
                };
                let (out, stats) = collect(&x, &[s.clone()], cfg);
                let packets: Vec<&Packet> = out
                    .iter()
                    .filter_map(|o| match o {
                        Output::Packet(p) => Some(p),
                        _ => None,
                    })
                    .collect();
                assert_eq!(packets.len(), 1, "{stats:?}");
                assert_eq!(
                    packets[0].frame.tnc2(),
                    "KF7HVM-9>APRS,WIDE2-1:>scanner test"
                );
                let t = packets[0]
                    .time
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_secs_f64();
                let end = 0.3 + audio.len() as f64 / 31250.0;
                assert!((t - end).abs() < 0.05, "{t} vs {end}");
                assert_eq!(kept_opens(&out).len(), 0, "no audio files");
                assert_eq!(stats.packets, 1);
            }
        }
    }

    /// `audio` (at 31.25 kHz, +/-1 full deviation) FM-modulated onto a
    /// 100 kHz carrier from `on` seconds, in `secs` of noise.
    fn fm_audio_scene(audio: &[f32], secs: f64, on: f64) -> Vec<Complex32> {
        let mut x = scene(secs, &[]);
        add_fm_audio(&mut x, audio, on);
        x
    }

    /// Add `audio` as in [`fm_audio_scene`], keyed up 0.1 s past its end.
    fn add_fm_audio(x: &mut [Complex32], audio: &[f32], on: f64) {
        let fs = params().sample_rate;
        let on = (on * fs) as usize;
        let mut ph = 0.0f64;
        let len = (audio.len() as f64 / 31250.0 * fs) as usize;
        for i in 0..len + (0.1 * fs) as usize {
            let a = audio
                .get((i as f64 * 31250.0 / fs) as usize)
                .copied()
                .unwrap_or(0.0);
            let f = 100e3 + 5000.0 * a as f64;
            ph = (ph + 2.0 * PI * f / fs).rem_euclid(2.0 * PI);
            x[on + i] += Complex32::from_polar(0.1, ph as f32);
        }
    }

    /// Live audio from `x` on one grid slot at 100 kHz: total seconds of
    /// samples sent that are not silence, and the outputs.
    fn live_run(x: &[Complex32], packets_apart: bool) -> (f64, Vec<Output>) {
        let cfg = ScannerConfig {
            packets_apart,
            ..Default::default()
        };
        let rate = cfg.audio_rate as f64;
        let mut s =
            Scanner::with_params(cfg, params(), 0.0, SystemTime::UNIX_EPOCH, &[slot(100e3)]);
        s.set_live(true);
        let (mut out, mut live) = (Vec::new(), Vec::new());
        for c in x.chunks(20_000) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        s.take_live(&mut live);
        let loud = live
            .iter()
            .map(|l| match l {
                LiveAudio::Audio { samples, .. } => {
                    samples.iter().filter(|v| v.abs() > 0.01).count()
                }
                _ => 0,
            })
            .sum::<usize>();
        (loud as f64 / rate, out)
    }

    /// Reading packets on another thread finds the same ones, at the same
    /// times, from strong to too weak to read, on a listed packet channel
    /// and on one that is recorded.
    #[test]
    fn packets_read_apart_are_the_same_packets() {
        use crate::afsk::tests::{afsk_audio, ui_frame};
        let fs = params().sample_rate;
        let mut x = scene(16.0, &[]);
        for k in 0..20 {
            let info = format!(">packet {k} of a row that gets weaker");
            let frame = ui_frame("KF7HVM", "APRS", &[], info.as_bytes());
            let audio = afsk_audio(&frame, 31250.0, 0.6, 0.6);
            let on = ((0.3 + 0.75 * k as f64) * fs) as usize;
            let level = 0.05 * 0.7f32.powi(k);
            let mut ph = 0.0f64;
            for i in 0..(audio.len() as f64 / 31250.0 * fs) as usize {
                let a = audio[((i as f64 * 31250.0 / fs) as usize).min(audio.len() - 1)];
                ph = (ph + 2.0 * PI * (100e3 + 5000.0 * a as f64) / fs).rem_euclid(2.0 * PI);
                x[on + i] += Complex32::from_polar(level, ph as f32);
            }
        }
        for mode in [Mode::Afsk1200, Mode::Nbfm] {
            let mut found = [false, true].map(|packets_apart| {
                let mut s = slot(100e3);
                s.mode = mode;
                let cfg = ScannerConfig {
                    packets_apart,
                    ..Default::default()
                };
                let (out, stats) = collect(&x, &[s], cfg);
                assert_eq!(stats.packets_dropped, 0);
                let packets: Vec<(SystemTime, String)> = out
                    .iter()
                    .filter_map(|o| match o {
                        Output::Packet(p) => Some((p.time, p.frame.tnc2())),
                        _ => None,
                    })
                    .collect();
                (packets, kept_opens(&out).len())
            });
            found[1].0.sort();
            assert_eq!(found[0], found[1], "{mode:?}");
            let n = found[0].0.len();
            assert!((5..20).contains(&n), "{mode:?}: {n} packets");
        }
    }

    #[test]
    fn packet_bursts_are_not_heard_live_decoded_or_not() {
        use crate::afsk::tests::{afsk_audio, ui_frame};
        let frame = ui_frame(
            "KF7HVM",
            "APRS",
            &[("WIDE1", 1, false), ("WIDE2", 1, false)],
            b"!4559.61N/12302.48W-a position report long enough to hear",
        );
        let good = afsk_audio(&frame, 31250.0, 0.6, 0.6);
        // The same burst with its body broken, so the FCS fails: a weak or
        // collided packet, still a screech on the air.
        let mut bad = good.clone();
        let mid = bad.len() * 2 / 3;
        bad[mid..mid + 200].fill(0.0);
        let burst = good.len() as f64 / 31250.0;
        for (name, audio) in [("decoded", &good), ("failed FCS", &bad)] {
            for packets_apart in [false, true] {
                let x = fm_audio_scene(audio, burst + 2.5, 0.3);
                let (heard, out) = live_run(&x, packets_apart);
                let packets = out
                    .iter()
                    .filter(|o| matches!(o, Output::Packet(_)))
                    .count();
                assert_eq!(packets, (name == "decoded") as usize, "{name}");
                assert!(
                    heard < 0.06,
                    "{name}: {heard:.3} s of a {burst:.3} s packet heard live"
                );
                assert_eq!(kept_opens(&out).len(), 0, "{name}: recorded");
            }
        }
    }

    #[test]
    fn voice_around_a_packet_is_heard() {
        use crate::afsk::tests::{afsk_audio, ui_frame};
        let frame = ui_frame("KF7HVM", "APRS", &[], b">a status report");
        let mut packet = afsk_audio(&frame, 31250.0, 0.6, 0.6);
        let mid = packet.len() * 2 / 3;
        // 25 bit times lost: more than FCS repair mends.
        packet[mid..mid + 800].fill(0.0);
        let burst = packet.len() as f64 / 31250.0;
        let voice = |secs: f64| -> Vec<f32> {
            (0..(secs * 31250.0) as usize)
                .map(|i| 0.6 * (2.0 * PI * 800.0 * i as f64 / 31250.0).sin() as f32)
                .collect()
        };
        // 2 s of voice, a packet that fails its FCS on the same keyup, then
        // 0.4 s later (within the hang time) 1 s more voice.
        let mut first = voice(2.0);
        first.extend(&packet);
        let mut x = scene(2.0 + burst + 4.0, &[]);
        add_fm_audio(&mut x, &first, 0.3);
        let again = 0.3 + 2.0 + burst + 0.1 + 0.4;
        add_fm_audio(&mut x, &voice(1.0), again);
        let (heard, out) = live_run(&x, true);
        assert!(
            (2.7..3.1).contains(&heard),
            "{heard:.3} s heard of 3 s voice and a {burst:.3} s packet"
        );
        assert_eq!(kept_opens(&out).len(), 1);
    }

    #[test]
    fn voice_is_still_heard_live() {
        // A 1.5 s FM tone, and speech-like bursts: never taken for packet.
        let t = |i: usize| i as f64 / 31250.0;
        let tone: Vec<f32> = (0..(1.5 * 31250.0) as usize)
            .map(|i| 0.6 * (2.0 * PI * 1000.0 * t(i)).sin() as f32)
            .collect();
        // Alternating 1200 and 2200 Hz (the packet tones) at a syllable rate.
        let warble: Vec<f32> = (0..(1.5 * 31250.0) as usize)
            .map(|i| {
                let f = if t(i) % 0.2 < 0.1 { 1200.0 } else { 2200.0 };
                0.6 * (2.0 * PI * f * t(i)).sin() as f32
            })
            .collect();
        for (name, audio) in [("tone", &tone), ("warble", &warble)] {
            let x = fm_audio_scene(audio, 3.0, 0.3);
            let (heard, out) = live_run(&x, true);
            assert!(heard > 1.2, "{name}: only {heard:.3} s heard");
            assert_eq!(kept_opens(&out).len(), 1, "{name}");
        }
    }

    #[test]
    fn dmr_slots_record_each_call_with_its_ids() {
        use crate::dmr::burst::Source;
        use crate::dmr::tx::{self, TxCall};
        let fs = params().sample_rate;
        let mut call = TxCall::group(99, 3_171_501, 3);
        call.alias = Some("KF7HVM".into());
        let bursts = tx::call_bursts(&call, Source::Mobile);
        let bb = tx::modulate(&tx::mobile_symbols(&bursts), fs, 0.1);
        let mut x = scene(2.0, &[]);
        let on = (0.4 * fs) as usize;
        for (i, (v, b)) in x[on..].iter_mut().zip(&bb).enumerate() {
            let t = (on + i) as f64 / fs;
            let ph = (2.0 * PI * 100e3 * t).rem_euclid(2.0 * PI);
            *v += b * Complex32::from_polar(1.0, ph as f32);
        }
        {
            let listed = true;
            let plan = digital_plan(100e3, Mode::Dmr, listed);
            let (out, stats) = collect(&x, &plan, ScannerConfig::default());
            let opens = kept_opens(&out);
            assert_eq!(opens.len(), 1, "listed {listed}: {stats:?}");
            let start = opens[0];
            assert_eq!(start.slot.mode, Mode::Dmr);
            assert_eq!(start.audio_rate, 8000);
            let t0 = start
                .start_time
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            // Voice starts after the two header bursts (and their 60 ms frames).
            assert!((t0 - 0.52).abs() < 0.05, "{t0}");
            let frames: usize = out
                .iter()
                .map(|o| match o {
                    Output::Ambe { frames, .. } => frames.len(),
                    _ => 0,
                })
                .sum();
            assert_eq!(frames, 3 * 6 * 3);
            assert_eq!(audio_of(&out, start.id).len(), frames * 160);
            let ends = closes(&out);
            assert_eq!(ends.len(), 1);
            let Some(CallInfo::Dmr(info)) = ends[0].digital.as_ref() else {
                panic!("call info {:?}", ends[0].digital)
            };
            let lc = info.lc.unwrap();
            assert_eq!((lc.dst, lc.src), (99, 3_171_501));
            assert_eq!(info.alias.as_deref(), Some("KF7HVM"));
            assert!(
                (ends[0].signal_secs - 1.08).abs() < 0.1,
                "{}",
                ends[0].signal_secs
            );
            assert_eq!((stats.calls, stats.recorded), (1, 1), "{stats:?}");
        }
    }

    /// Someone who starts listening partway through a digital call is
    /// given it, and told it is over when they stop.
    #[test]
    fn listening_joins_a_digital_call_in_progress() {
        use crate::dmr::burst::Source;
        use crate::dmr::tx::{self, TxCall};
        let fs = params().sample_rate;
        let bursts = tx::call_bursts(&TxCall::group(99, 3_171_501, 8), Source::Mobile);
        let bb = tx::modulate(&tx::mobile_symbols(&bursts), fs, 0.1);
        let mut x = scene(4.0, &[]);
        let on = (0.4 * fs) as usize;
        for (i, (v, b)) in x[on..].iter_mut().zip(&bb).enumerate() {
            let ph = 2.0 * PI * 100e3 * (on + i) as f64 / fs;
            *v += b * Complex32::from_polar(1.0, ph.rem_euclid(2.0 * PI) as f32);
        }
        let plan = digital_plan(100e3, Mode::Dmr, true);
        let mut s = Scanner::with_params(
            ScannerConfig::default(),
            params(),
            0.0,
            SystemTime::UNIX_EPOCH,
            &plan,
        );
        let mut out = Vec::new();
        let mut hear = |s: &mut Scanner, from: f64, to: f64| {
            let mut live = Vec::new();
            for c in x[(from * fs) as usize..(to * fs) as usize].chunks(20_000) {
                s.push(c, &mut out);
                s.take_live(&mut live);
            }
            live
        };
        assert!(hear(&mut s, 0.0, 1.0).is_empty(), "nobody listens yet");
        s.set_live(true);
        let live = hear(&mut s, 1.0, 1.6);
        let LiveAudio::Start { id, freq, .. } = live[0] else {
            panic!("{:?}", live[0])
        };
        assert_eq!(freq, 100e3);
        let heard = live.iter().map(|l| match l {
            LiveAudio::Audio { id: i, samples } if *i == id => samples.len(),
            _ => 0,
        });
        let heard = heard.sum::<usize>() as f64 / 8000.0;
        assert!((0.4..0.8).contains(&heard), "{heard:.2} s heard of 0.6 s");
        s.set_live(false);
        assert_eq!(hear(&mut s, 1.6, 1.7), [LiveAudio::End { id }]);
        // And again, to the end of the call.
        s.set_live(true);
        let live = hear(&mut s, 1.7, 4.0);
        assert!(matches!(live[0], LiveAudio::Start { id: i, .. } if i == id));
        assert_eq!(live.last(), Some(&LiveAudio::End { id }));
    }

    #[test]
    fn unlisted_dmr_repeater_is_decoded_not_recorded_as_fm() {
        use crate::dmr::burst::Source;
        use crate::dmr::tx::{self, TxCall};
        let fs = params().sample_rate;
        // A repeater: a call on TS1 while TS2 idles, then (after the hang
        // time) a data-only stretch of idle bursts, like the ARS and GPS
        // bursts a networked repeater passes on.
        let call = tx::call_bursts(&TxCall::group(3141, 3_150_430, 3), Source::Base);
        let idle = vec![tx::idle_burst(1); call.len()];
        let keyup = tx::modulate(&tx::base_symbols([&call, &idle], 1, 4), fs, 0.1);
        let quiet = vec![tx::idle_burst(1); 40];
        let data = tx::modulate(&tx::base_symbols([&quiet, &quiet], 1, 0), fs, 0.1);
        let mut x = scene(6.0, &[]);
        for (on, bb) in [(0.4, &keyup), (3.5, &data)] {
            let on = (on * fs) as usize;
            for (i, (v, b)) in x[on..].iter_mut().zip(bb.iter()).enumerate() {
                let t = (on + i) as f64 / fs;
                let ph = (2.0 * PI * 100e3 * t).rem_euclid(2.0 * PI);
                *v += b * Complex32::from_polar(1.0, ph as f32);
            }
        }
        let plan = digital_plan(100e3, Mode::Dmr, false);
        let (out, stats) = collect(&x, &plan, ScannerConfig::default());
        let opens = kept_opens(&out);
        assert_eq!(opens.len(), 1, "{stats:?}");
        assert_eq!(opens[0].slot.mode, Mode::Dmr);
        let ends = closes(&out);
        assert_eq!(ends.len(), 1);
        let Some(CallInfo::Dmr(info)) = ends[0].digital.as_ref() else {
            panic!("call info {:?}", ends[0].digital)
        };
        assert_eq!(info.timeslot, Some(1));
        assert_eq!(info.lc.map(|l| (l.dst, l.src)), Some((3141, 3_150_430)));
        // Both keyups were FM recordings until DMR showed; neither is kept.
        assert_eq!(stats.discarded_digital, 2, "{stats:?}");
        assert_eq!((stats.calls, stats.recorded), (1, 1), "{stats:?}");

        let (_, stats) = collect(
            &x,
            &plan,
            ScannerConfig {
                auto_detect: false,
                ..Default::default()
            },
        );
        assert_eq!((stats.calls, stats.recorded), (0, 2), "{stats:?}");
    }

    #[test]
    fn fusion_repeater_keeps_fm_and_decodes_c4fm() {
        use crate::ysf::tx::{self, TxCall};
        let fs = params().sample_rate;
        // FM for 2 s, then C4FM 0.4 s later: within the hang time, so one
        // transmission as the detector sees it.
        let mut x = scene(5.0, &[(-150e3, 800.0, 0.3, 2.3)]);
        let bb = tx::modulate(
            &tx::symbols(&tx::call_frames(&TxCall::dn("KF7HVM", 10))),
            fs,
            0.1,
        );
        let on = (2.7 * fs) as usize;
        for (i, (v, b)) in x[on..].iter_mut().zip(&bb).enumerate() {
            let t = (on + i) as f64 / fs;
            let ph = (2.0 * PI * -150e3 * t).rem_euclid(2.0 * PI);
            *v += b * Complex32::from_polar(1.0, ph as f32);
        }
        let plan = digital_plan(-150e3, Mode::Ysf, false);
        let (out, stats) = collect(&x, &plan, ScannerConfig::default());
        let opens = kept_opens(&out);
        let modes: Vec<Mode> = opens.iter().map(|o| o.slot.mode).collect();
        assert_eq!(modes, [Mode::Nbfm, Mode::Ysf], "{stats:?}");
        let fm = audio_of(&out, opens[0].id);
        let secs = fm.len() as f64 / 8000.0;
        assert!(secs > 1.8, "{secs}");
        // The FM recording is muted from the C4FM on.
        let tail = &fm[((2.9 - 0.3) * 8000.0) as usize..];
        let last = fm.iter().rposition(|v| v.abs() > 1e-3).unwrap() as f64 / 8000.0;
        assert!(
            tail.iter().all(|v| v.abs() < 1e-3),
            "C4FM in the FM audio until {last} s of {secs}"
        );
        let ends = closes(&out);
        assert_eq!(ends.len(), 2);
        assert_eq!(stats.discarded_digital, 0, "{stats:?}");
    }

    #[test]
    fn ysf_slots_record_each_call_with_its_callsigns() {
        use crate::ysf::tx::{self, TxCall};
        let fs = params().sample_rate;
        let mut call = TxCall::dn("KF7HVM", 10);
        call.dg_id = 21;
        let bb = tx::modulate(&tx::symbols(&tx::call_frames(&call)), fs, 0.1);
        let mut x = scene(2.5, &[]);
        let on = (0.4 * fs) as usize;
        for (i, (v, b)) in x[on..].iter_mut().zip(&bb).enumerate() {
            let t = (on + i) as f64 / fs;
            let ph = (2.0 * PI * -150e3 * t).rem_euclid(2.0 * PI);
            *v += b * Complex32::from_polar(1.0, ph as f32);
        }
        for listed in [true, false] {
            let plan = digital_plan(-150e3, Mode::Ysf, listed);
            let (out, stats) = collect(&x, &plan, ScannerConfig::default());
            let opens = kept_opens(&out);
            assert_eq!(opens.len(), 1, "listed {listed}: {stats:?}");
            assert_eq!(opens[0].slot.mode, Mode::Ysf);
            let frames: usize = out
                .iter()
                .map(|o| match o {
                    Output::Ambe { frames, .. } => frames.len(),
                    _ => 0,
                })
                .sum();
            assert_eq!(frames, 10 * 5);
            let ends = closes(&out);
            assert_eq!(ends.len(), 1);
            let Some(CallInfo::Ysf(info)) = ends[0].digital.as_ref() else {
                panic!("call info {:?}", ends[0].digital)
            };
            assert_eq!(info.src.as_deref(), Some("KF7HVM"));
            assert_eq!(info.dg_id, Some(21));
            // Header, ten voice frames and the terminator: 1.2 s.
            assert!(
                (ends[0].signal_secs - 1.2).abs() < 0.1,
                "{}",
                ends[0].signal_secs
            );
        }
    }

    #[test]
    fn dstar_slots_record_each_call_with_its_header() {
        use crate::dstar::tx::{self, TxCall};
        let fs = params().sample_rate;
        let call = TxCall::new("KF7HVM", 50);
        let bb = tx::modulate(&tx::call_bits(&call), fs, 0.1, 0);
        let mut x = scene(2.5, &[]);
        let on = (0.4 * fs) as usize;
        for (i, (v, b)) in x[on..].iter_mut().zip(&bb).enumerate() {
            let t = (on + i) as f64 / fs;
            let ph = (2.0 * PI * 75e3 * t).rem_euclid(2.0 * PI);
            *v += b * Complex32::from_polar(1.0, ph as f32);
        }
        for listed in [true, false] {
            let plan = digital_plan(75e3, Mode::Dstar, listed);
            let (out, stats) = collect(&x, &plan, ScannerConfig::default());
            let opens = kept_opens(&out);
            assert_eq!(opens.len(), 1, "listed {listed}: {stats:?}");
            assert_eq!(opens[0].slot.mode, Mode::Dstar);
            let frames: usize = out
                .iter()
                .map(|o| match o {
                    Output::Ambe { frames, codec, .. } => {
                        assert_eq!(*codec, crate::dmr::vocoder::Codec::Ambe);
                        frames.len()
                    }
                    _ => 0,
                })
                .sum();
            assert_eq!(frames, 50);
            let ends = closes(&out);
            assert_eq!(ends.len(), 1);
            let Some(CallInfo::Dstar(info)) = ends[0].digital.as_ref() else {
                panic!("call info {:?}", ends[0].digital)
            };
            let h = info.header.as_ref().expect("header");
            assert_eq!(h.my.as_deref(), Some("KF7HVM"));
            // Header (137.5 ms) and fifty 20 ms frames.
            assert!(
                (ends[0].signal_secs - 1.14).abs() < 0.1,
                "{}",
                ends[0].signal_secs
            );
        }
    }

    #[test]
    fn serial_and_parallel_match() {
        // Enough simultaneous signals to take the parallel path (>= 12).
        let sigs: Vec<(f64, f64, f64, f64)> = (0..14)
            .map(|k| ((k as f64 - 7.0) * 50e3, 500.0 + 50.0 * k as f64, 0.3, 1.5))
            .collect();
        let x = scene(2.0, &sigs);
        let plan: Vec<Slot> = (-16..=16).map(|k| slot(k as f64 * 25e3)).collect();
        let (a, sa) = collect(&x, &plan, ScannerConfig::default());
        assert!(sa.max_concurrent >= 12, "{sa:?}");
        let (b, _) = collect(
            &x,
            &plan,
            ScannerConfig {
                parallel: false,
                ..Default::default()
            },
        );
        assert_eq!(a, b);
    }

    /// Speech-like SSB on `sideband` with its carrier at `carrier` (offset
    /// Hz): three voice tones (400, 900, 1700 Hz, the 900 strongest) in
    /// 250 ms words with 100 ms gaps, from `on` to `off`, silent over
    /// `pause`. Added to `x` at amplitude `amp`.
    fn add_ssb(
        x: &mut [Complex32],
        carrier: f64,
        sideband: Mode,
        amp: f32,
        (on, off): (f64, f64),
        pause: (f64, f64),
    ) {
        let fs = params().sample_rate;
        let sign = if sideband == Mode::Usb { 1.0 } else { -1.0 };
        for (i, v) in x.iter_mut().enumerate() {
            let t = i as f64 / fs;
            if t < on || t >= off || (t >= pause.0 && t < pause.1) {
                continue;
            }
            let w = (t - on) % 0.35;
            if w >= 0.25 {
                continue;
            }
            let env = (PI * w / 0.25).sin() as f32;
            for (f, a) in [(400.0, 0.5f32), (900.0, 1.0), (1700.0, 0.4)] {
                let ph = 2.0 * PI * (carrier + sign * f) * t;
                *v += Complex32::from_polar(amp * a * env, ph as f32);
            }
        }
    }

    fn tone_db(x: &[f32], rate: f64, f: f64) -> f64 {
        let (mut c, mut s) = (0.0f64, 0.0f64);
        for (k, &v) in x.iter().enumerate() {
            let ph = 2.0 * PI * f * k as f64 / rate;
            c += v as f64 * ph.cos();
            s += v as f64 * ph.sin();
        }
        10.0 * ((c * c + s * s) / (x.len() as f64).powi(2))
            .max(1e-30)
            .log10()
    }

    /// A profile around 144.2 MHz (capture centre 144.5 MHz) with an FM
    /// grid and a USB segment 144.150–144.250.
    fn ssb_plan(extra: &str) -> Vec<Slot> {
        let toml = format!(
            "[profiles.p]\nspan = {{ start = \"144.000 MHz\", stop = \"144.400 MHz\" }}\n\
             spacing = \"25 kHz\"\nbandwidth = \"16 kHz\"\ndeviation = \"5 kHz\"\n\
             [[profiles.p.segments]]\nstart = \"144.150 MHz\"\nstop = \"144.250 MHz\"\nmode = \"usb\"\n\
             {extra}"
        );
        crate::config::ConfigFile::parse(&toml)
            .unwrap()
            .profile("p")
            .unwrap()
            .channel_plan()
            .slots
    }

    fn ssb_run(x: &[Complex32], plan: &[Slot]) -> (Vec<Output>, ScannerStats) {
        let cfg = ScannerConfig {
            detector: DetectorParams {
                grid_window_hz: 25e3,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut s = Scanner::with_params(cfg, params(), 144.5e6, SystemTime::UNIX_EPOCH, plan);
        let mut out = Vec::new();
        for c in x.chunks(50_000) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        (out, s.stats())
    }

    #[test]
    fn ssb_segment_records_one_over_on_its_carrier() {
        let plan = ssb_plan("");
        assert!(
            plan.iter()
                .filter(|s| (144.15e6..144.25e6).contains(&s.freq))
                .all(|s| s.mode == Mode::Usb && s.bandwidth == 2700.0)
        );
        // Off any raster, with a 0.8 s pause mid-over that the hang rides.
        let dial = 144.2073e6;
        let mut x = scene(4.0, &[]);
        add_ssb(
            &mut x,
            dial - 144.5e6,
            Mode::Usb,
            1e-3,
            (0.5, 3.0),
            (1.4, 2.2),
        );
        let (out, stats) = ssb_run(&x, &plan);
        let opens = kept_opens(&out);
        assert_eq!(opens.len(), 1, "{stats:?}");
        let o = opens[0];
        assert_eq!(o.slot.mode, Mode::Usb);
        assert!((o.slot.freq - dial).abs() <= 150.0, "tuned {}", o.slot.freq);
        // The voice at its own pitch: 900 Hz loudest, nothing at the
        // pitches a kHz-off tuning would give.
        let a = audio_of(&out, o.id);
        let rate = 8000.0;
        let p900 = tone_db(&a, rate, 900.0 + (dial - o.slot.freq));
        assert!(p900 - tone_db(&a, rate, 400.0 + (dial - o.slot.freq)) > 3.0);
        assert!(p900 - tone_db(&a, rate, 1250.0) > 20.0);
        assert!(p900 - tone_db(&a, rate, 2450.0) > 20.0);
        // About the over's length, not cut at the pause.
        let secs = a.len() as f64 / rate;
        assert!((2.3..3.3).contains(&secs), "{secs} s");
    }

    #[test]
    fn ssb_noise_alone_records_nothing() {
        let plan = ssb_plan("");
        let x = scene(6.0, &[]);
        let (out, stats) = ssb_run(&x, &plan);
        assert_eq!(s_opens(&out), 0, "{stats:?}");
        assert_eq!(stats.opened, 0, "{stats:?}");
    }

    #[test]
    fn listed_lsb_and_usb_channels_record_their_own_sideband() {
        // 144.200 USB is listed (in the segment); 144.300 LSB is listed
        // outside it, among the FM grid.
        let plan = ssb_plan(
            "[[profiles.p.channels]]\nfreq = \"144.200 MHz\"\nname = \"Calling\"\n\
             [[profiles.p.channels]]\nfreq = \"144.300 MHz\"\nmode = \"lsb\"\n",
        );
        let calling = plan.iter().find(|s| s.freq == 144.2e6).unwrap();
        assert_eq!((calling.mode, calling.bandwidth), (Mode::Usb, 2700.0));
        let lsb = plan.iter().find(|s| s.freq == 144.3e6).unwrap();
        assert_eq!((lsb.mode, lsb.bandwidth), (Mode::Lsb, 2700.0));
        let mut x = scene(3.5, &[]);
        add_ssb(
            &mut x,
            144.2e6 - 144.5e6,
            Mode::Usb,
            1e-3,
            (0.5, 2.0),
            (9.0, 9.0),
        );
        add_ssb(
            &mut x,
            144.3e6 - 144.5e6,
            Mode::Lsb,
            1e-3,
            (1.0, 2.5),
            (9.0, 9.0),
        );
        let (out, stats) = ssb_run(&x, &plan);
        let opens = kept_opens(&out);
        let mut got: Vec<(f64, Mode)> = opens.iter().map(|o| (o.slot.freq, o.slot.mode)).collect();
        got.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(
            got,
            [(144.2e6, Mode::Usb), (144.3e6, Mode::Lsb)],
            "{stats:?}"
        );
        for o in opens {
            let a = audio_of(&out, o.id);
            let p900 = tone_db(&a, 8000.0, 900.0);
            assert!(
                p900 - tone_db(&a, 8000.0, 1300.0) > 20.0,
                "{:?}",
                o.slot.mode
            );
            assert!(
                p900 - tone_db(&a, 8000.0, 2200.0) > 20.0,
                "{:?}",
                o.slot.mode
            );
        }
    }
}
