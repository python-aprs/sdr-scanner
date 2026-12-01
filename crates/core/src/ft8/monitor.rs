//! An FT8 dial frequency watched all the time: its USB audio cut into
//! 15 s UTC slots by the sample clock, each decoded on a worker thread.
//!
//! FT8 signals are usually far too weak to open the detector (a decode at
//! -20 dB in 2500 Hz is routine), so unlike every other mode this one does
//! not wait for a transmission: the channel is demodulated block by block
//! from the start. The demodulation is linear USB, with none of the SSB
//! voice chain's squelch or AGC: the decoder wants the noise as it is and
//! levels each slot itself.

use super::{Decode, Decoder, SLOT_SECS};
use crate::channelizer::{Block, Extractor};
use crate::clock::SampleClock;
use crate::config::Slot;
use crate::dsp::Resampler;
use num_complex::Complex32;
use std::f64::consts::PI;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Audio rate the slots are decoded at: 3.1 kHz passband, 160 ms symbols
/// of a whole number of samples.
pub const AUDIO_RATE: u32 = 8000;

/// Slots waiting for the decoder before new ones are dropped (a slot takes
/// a fraction of a second; a backlog means the machine is far behind).
const MAX_QUEUED: usize = 4;

/// One slot's decodes.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotDecodes {
    /// When the slot started (a multiple of 15 s past the minute).
    pub start: SystemTime,
    pub decodes: Vec<Decode>,
}

struct Job {
    start: SystemTime,
    audio: Vec<f32>,
}

/// USB audio from a channel, linear: the passband low-passed out of the
/// channel IQ at the audio rate, then shifted so the dial frequency sits
/// at 0 Hz (as [`crate::demod::SsbVoice`], without its gate and AGC).
struct UsbAudio {
    re: Resampler,
    im: Resampler,
    skip: usize,
    phase: f64,
    step: f64,
    i: Vec<f32>,
    q: Vec<f32>,
    ai: Vec<f32>,
    aq: Vec<f32>,
}

impl UsbAudio {
    fn new(slot: &Slot, rate: f64) -> Self {
        let audio_rate = AUDIO_RATE as f64;
        let half = slot.bandwidth / 2.0;
        let transition = 150.0f64.min(audio_rate / 2.0 - half).max(50.0);
        let re = Resampler::new(rate, audio_rate, half + transition / 2.0, transition);
        let im = Resampler::new(rate, audio_rate, half + transition / 2.0, transition);
        UsbAudio {
            skip: re.delay_out().round() as usize,
            re,
            im,
            phase: 0.0,
            step: slot.passband_offset() / audio_rate,
            i: Vec::new(),
            q: Vec::new(),
            ai: Vec::new(),
            aq: Vec::new(),
        }
    }

    fn process(&mut self, iq: &[Complex32], audio: &mut Vec<f32>) {
        self.i.clear();
        self.q.clear();
        self.i.extend(iq.iter().map(|z| z.re));
        self.q.extend(iq.iter().map(|z| z.im));
        self.ai.clear();
        self.aq.clear();
        self.re.process(&self.i, &mut self.ai);
        self.im.process(&self.q, &mut self.aq);
        let n = self.ai.len().min(self.aq.len());
        for k in 0..n {
            let rot = Complex32::from_polar(1.0, (2.0 * PI * self.phase) as f32);
            self.phase = (self.phase + self.step).rem_euclid(1.0);
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            audio.push((Complex32::new(self.ai[k], self.aq[k]) * rot).re);
        }
    }
}

/// The scanner's watch on one FT8 slot.
pub struct Ft8Monitor {
    /// Index of the detector slot.
    pub slot: usize,
    pub tuned: Slot,
    extractor: Extractor,
    usb: UsbAudio,
    /// Input (stream) samples per audio sample.
    ratio: f64,
    /// Stream sample (input rate) of audio sample 0, set by the first block.
    audio_t0: Option<i64>,
    /// Audio sample number of `buf[0]`.
    base: u64,
    buf: Vec<f32>,
    iq: Vec<Complex32>,
    jobs: Option<mpsc::SyncSender<Job>>,
    done: mpsc::Receiver<SlotDecodes>,
    worker: Option<JoinHandle<()>>,
    /// Slots dropped because the decoder was behind.
    pub dropped: u64,
}

impl Ft8Monitor {
    pub fn new(slot: usize, tuned: Slot, extractor: Extractor) -> Self {
        let rate = extractor.output_rate();
        let ratio = rate * extractor.decimation() as f64 / AUDIO_RATE as f64;
        let (jobs, rx) = mpsc::sync_channel::<Job>(MAX_QUEUED);
        let (tx, done) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name(format!("ft8 {:.4}", tuned.freq / 1e6))
            .spawn(move || {
                let mut decoder = Decoder::new(AUDIO_RATE);
                for job in rx {
                    let decodes = decoder.decode(&job.audio);
                    if tx
                        .send(SlotDecodes {
                            start: job.start,
                            decodes,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .expect("spawning the FT8 decoder thread");
        Ft8Monitor {
            slot,
            usb: UsbAudio::new(&tuned, rate),
            tuned,
            extractor,
            ratio,
            audio_t0: None,
            base: 0,
            buf: Vec::new(),
            iq: Vec::new(),
            jobs: Some(jobs),
            done,
            worker: Some(worker),
            dropped: 0,
        }
    }

    /// Stream sample of audio sample `k`.
    fn stream_sample(&self, k: u64) -> u64 {
        let t0 = self.audio_t0.unwrap_or(0);
        (t0 + (k as f64 * self.ratio) as i64).max(0) as u64
    }

    /// Demodulate one block, and hand every slot completed by it to the
    /// decoder.
    pub fn process(&mut self, block: &Block, clock: &SampleClock) {
        if self.audio_t0.is_none() {
            self.audio_t0 = Some(self.extractor.output_start_sample(block) as i64);
        }
        self.iq.clear();
        self.extractor.process(block, &mut self.iq);
        self.usb.process(&self.iq, &mut self.buf);

        let per_slot = (SLOT_SECS * AUDIO_RATE as f64) as usize;
        loop {
            let t0 = secs(clock.time_at(self.stream_sample(self.base)));
            // The next slot boundary at or after buf[0] (within 10 ms: a
            // boundary rounded to just before buf[0] is still this one).
            let start = ((t0 - 0.01) / SLOT_SECS).ceil() * SLOT_SECS;
            let off = ((start - t0) * AUDIO_RATE as f64).round().max(0.0) as usize;
            if self.buf.len() < off + per_slot {
                // Not there yet: drop audio from before the boundary (the
                // end of a slot heard only in part).
                let drop = off.min(self.buf.len());
                self.buf.drain(..drop);
                self.base += drop as u64;
                break;
            }
            let audio = self.buf[off..off + per_slot].to_vec();
            self.buf.drain(..off + per_slot);
            self.base += (off + per_slot) as u64;
            let job = Job {
                start: UNIX_EPOCH + Duration::from_secs_f64(start.max(0.0)),
                audio,
            };
            if let Some(jobs) = &self.jobs
                && jobs.try_send(job).is_err()
            {
                self.dropped += 1;
            }
        }
    }

    /// Stop listening (the channel was locked out): drop the partial slot,
    /// so audio picked up again later is timed afresh rather than run on
    /// from where it stopped.
    pub fn pause(&mut self) {
        if self.audio_t0.is_none() {
            return;
        }
        self.audio_t0 = None;
        self.buf.clear();
        self.base = 0;
        self.usb = UsbAudio::new(&self.tuned, self.extractor.output_rate());
    }

    /// Slots decoded since the last call.
    pub fn take(&mut self) -> Vec<SlotDecodes> {
        self.done.try_iter().collect()
    }

    /// End of stream: wait for the slots still being decoded.
    pub fn finish(&mut self) -> Vec<SlotDecodes> {
        self.jobs = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        self.take()
    }
}

impl Drop for Ft8Monitor {
    fn drop(&mut self) {
        // Closing the queue ends the worker; it is not waited for.
        self.jobs = None;
    }
}

fn secs(t: SystemTime) -> f64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    }
}
