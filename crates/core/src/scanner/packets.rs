//! Packet decoding on a thread of its own.
//!
//! Nobody listens to packets, so the scanning loop doesn't read them: it
//! copies the discriminator's output of each open channel that may carry
//! packets here, and gets the frames back a moment later. The decoder and
//! its input are the same as in the loop, so it finds the same frames.

use crate::afsk::{AfskDecoder, Frame};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Samples waiting for the decoder, at most: about 200 s of one channel in
/// 20 MB. Past that it is hopelessly behind, and audio is dropped.
const MAX_WAITING: usize = 5_000_000;

/// How long [`PacketWorker::finish`] waits for the decoder to catch up.
const FINISH: Duration = Duration::from_secs(10);

enum Job {
    /// A channel's next samples at this rate; its first ones start it.
    Audio {
        id: u64,
        rate: f64,
        samples: Vec<f32>,
    },
    /// This many samples of the channel were dropped here.
    Gap { id: u64, samples: u64 },
    /// The channel closed.
    End { id: u64 },
    /// Say when everything before this is done.
    Mark,
}

/// What the decoder found on a channel.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// Packet preambles, maybe of packets that can't be read.
    Preamble,
    /// A frame that ended at this sample of the channel's audio.
    Frame { frame: Frame, at_sample: u64 },
    /// All of the channel's audio was looked through.
    End,
}

enum Done {
    Heard(u64, Heard),
    Mark,
}

pub struct PacketWorker {
    jobs: Option<mpsc::Sender<Job>>,
    done: mpsc::Receiver<Done>,
    waiting: Arc<AtomicUsize>,
    worker: Option<JoinHandle<()>>,
    /// Samples dropped because the decoder was behind.
    pub dropped: u64,
}

impl Default for PacketWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketWorker {
    pub fn new() -> Self {
        let (jobs, rx) = mpsc::channel::<Job>();
        let (tx, done) = mpsc::channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let left = waiting.clone();
        let worker = std::thread::Builder::new()
            .name("packets".into())
            .spawn(move || work(rx, &tx, &left))
            .expect("spawning the packet decoder thread");
        PacketWorker {
            jobs: Some(jobs),
            done,
            waiting,
            worker: Some(worker),
            dropped: 0,
        }
    }

    fn send(&self, job: Job) {
        if let Some(j) = &self.jobs {
            // Fails only if the decoder panicked; the scanner goes on.
            let _ = j.send(job);
        }
    }

    /// Hand over the next samples of channel `id`.
    pub fn push(&mut self, id: u64, rate: f64, samples: Vec<f32>) {
        let n = samples.len();
        if n == 0 {
            return;
        }
        if self.waiting.load(Ordering::Relaxed) + n > MAX_WAITING {
            self.dropped += n as u64;
            self.send(Job::Gap {
                id,
                samples: n as u64,
            });
            return;
        }
        self.waiting.fetch_add(n, Ordering::Relaxed);
        self.send(Job::Audio { id, rate, samples });
    }

    /// Channel `id` closed.
    pub fn end(&mut self, id: u64) {
        self.send(Job::End { id });
    }

    /// What was found since the last call, without waiting.
    pub fn take(&mut self) -> Vec<(u64, Heard)> {
        self.done
            .try_iter()
            .filter_map(|d| match d {
                Done::Heard(id, h) => Some((id, h)),
                Done::Mark => None,
            })
            .collect()
    }

    /// Everything not taken yet, once the decoder has been through all it
    /// was given.
    pub fn finish(&mut self) -> Vec<(u64, Heard)> {
        self.send(Job::Mark);
        let mut out = Vec::new();
        while let Ok(d) = self.done.recv_timeout(FINISH) {
            match d {
                Done::Heard(id, h) => out.push((id, h)),
                Done::Mark => break,
            }
        }
        out
    }
}

impl Drop for PacketWorker {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// A channel being decoded.
#[derive(Default)]
struct Tap {
    /// `None` at the start and after a gap.
    decoder: Option<AfskDecoder>,
    /// Channel sample the decoder started at, and samples so far.
    base: u64,
    n: u64,
}

fn work(jobs: mpsc::Receiver<Job>, tx: &mpsc::Sender<Done>, waiting: &AtomicUsize) {
    let mut open: HashMap<u64, Tap> = HashMap::new();
    for job in jobs {
        match job {
            Job::Audio { id, rate, samples } => {
                let t = open.entry(id).or_default();
                if t.decoder.is_none() {
                    t.base = t.n;
                }
                t.n += samples.len() as u64;
                let d = t.decoder.get_or_insert_with(|| AfskDecoder::new(rate));
                let before = d.preambles;
                d.push(&samples);
                waiting.fetch_sub(samples.len(), Ordering::Relaxed);
                if d.preambles > before {
                    let _ = tx.send(Done::Heard(id, Heard::Preamble));
                }
                for f in d.take() {
                    let _ = tx.send(Done::Heard(
                        id,
                        Heard::Frame {
                            frame: f.frame,
                            at_sample: t.base + f.at_sample,
                        },
                    ));
                }
            }
            Job::Gap { id, samples } => {
                let t = open.entry(id).or_default();
                t.n += samples;
                t.decoder = None;
            }
            Job::End { id } => {
                open.remove(&id);
                let _ = tx.send(Done::Heard(id, Heard::End));
            }
            Job::Mark => {
                let _ = tx.send(Done::Mark);
            }
        }
    }
}
