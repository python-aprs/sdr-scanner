//! Works through the queue of recordings.

use crate::{Found, VERSION, decode};
use scanner_core::clock::now_ns;
use scanner_store::Index;
use scanner_store::data::{Job, NewData, picture_path};
use scanner_store::index::IndexError;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How often to look for something new.
const LOOK: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct Options {
    /// The recordings folder.
    pub dir: PathBuf,
    /// Also look through the recordings already there.
    pub backfill: bool,
    /// Stop once nothing waits.
    pub once: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub looked_at: u64,
    pub found: u64,
    pub failed: u64,
}

/// Work until `stop` (or, with `once`, until nothing waits).
pub fn run(o: &Options, stop: &AtomicBool) -> Result<Stats, IndexError> {
    lowest_priority();
    let path = o.dir.join("index.sqlite");
    let mut told = false;
    // The scanner creates and upgrades the index; it may start after this.
    let ix = loop {
        match Index::open_reader(&path) {
            Ok(ix) => break ix,
            Err(e) if o.once => return Err(e),
            Err(e) => {
                if !std::mem::replace(&mut told, true) {
                    eprintln!("waiting for the scanner's index: {e}");
                }
                if pause(Duration::from_secs(10), stop) {
                    return Ok(Stats::default());
                }
            }
        }
    };
    ix.resume_decode()?;
    if o.backfill {
        let n = ix.queue_backfill(VERSION, now_ns())?;
        eprintln!("{n} earlier recordings to look through");
    }
    let mut stats = Stats::default();
    let mut seen = None;
    while !stop.load(Ordering::Relaxed) {
        // Nothing was written since the queue was empty: still empty.
        let version = ix.data_version()?;
        let job = if seen == Some(version) {
            None
        } else {
            ix.next_decode()?
        };
        let Some(job) = job else {
            seen = Some(version);
            if o.once || pause(LOOK, stop) {
                break;
            }
            continue;
        };
        let started = Instant::now();
        let r = look(&o.dir, &ix, &job)?;
        stats.looked_at += 1;
        match r {
            Ok(found) => {
                stats.found += found.len() as u64;
                for f in &found {
                    eprintln!(
                        "{:.4} MHz: {} in {} ({:.1} s to decode)",
                        job.freq_hz / 1e6,
                        f.mode,
                        job.wav_path,
                        started.elapsed().as_secs_f64()
                    );
                }
            }
            Err(e) => {
                stats.failed += 1;
                eprintln!("{}: {e}", job.wav_path);
            }
        }
    }
    Ok(stats)
}

/// Wait, unless stopped; says whether it was.
fn pause(t: Duration, stop: &AtomicBool) -> bool {
    let end = Instant::now() + t;
    while Instant::now() < end {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.load(Ordering::Relaxed)
}

/// Let everything else on the machine go first.
fn lowest_priority() {
    #[cfg(unix)]
    // SAFETY: plain system call on this process.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
}

/// Look through one recording and store what is in it.
fn look(dir: &Path, ix: &Index, job: &Job) -> Result<Result<Vec<Found>, String>, IndexError> {
    let r = found_in(dir, job).and_then(|found| {
        let mut files = Vec::new();
        for f in &found {
            files.push(match &f.picture {
                Some(png) => {
                    let n = files.iter().flatten().count();
                    let rel = picture_path(&job.wav_path, n);
                    write(&dir.join(&rel), png).map_err(|e| format!("writing {rel}: {e}"))?;
                    Some((rel, png.len() as u64))
                }
                None => None,
            });
        }
        Ok((found, files))
    });
    let at = |s: f64| job.start_ns + (s * 1e9) as i64;
    let (rows, r): (Vec<NewData>, _) = match &r {
        Ok((found, files)) => (
            found
                .iter()
                .zip(files)
                .map(|(f, file)| NewData {
                    kind: f.kind,
                    mode: Some(&f.mode),
                    start_ns: at(f.start),
                    end_ns: at(f.end),
                    text: f.text.as_deref(),
                    detail: f.detail.clone(),
                    file: file.as_ref().map(|(p, n)| (p.as_str(), *n)),
                })
                .collect(),
            Ok(found.clone()),
        ),
        Err(e) => (Vec::new(), Err(e.clone())),
    };
    let stored = r.as_ref().map(|_| rows.as_slice()).map_err(String::as_str);
    for old in ix.finish_decode(job.recording, VERSION, stored, now_ns())? {
        let _ = std::fs::remove_file(dir.join(old));
    }
    Ok(r)
}

fn found_in(dir: &Path, job: &Job) -> Result<Vec<Found>, String> {
    let (rate, samples) = scanner_store::wav::read(&dir.join(&job.wav_path))
        .map_err(|e| format!("reading it: {e}"))?;
    // A decoder that breaks on one recording must not stop the others.
    std::panic::catch_unwind(|| decode(&samples, rate))
        .unwrap_or_else(|_| Err("the decoder broke on it".into()))
}

/// Written in full or not at all.
fn write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let part = path.with_extension("png.part");
    std::fs::write(&part, data)?;
    std::fs::rename(&part, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scanner_store::PacketQuery;
    use scanner_store::index::NewRow;
    use scanner_store::wav::WavWriter;

    fn record(dir: &Path, ix: &Index, start_ns: i64, samples: &[f32]) -> i64 {
        let rel = format!("2026/12/29/{start_ns}.wav");
        let mut w = WavWriter::create(&dir.join(&rel), 8000).unwrap();
        w.write(samples).unwrap();
        let (_, bytes) = w.finish(8000).unwrap();
        let id = ix
            .insert(&NewRow {
                freq_hz: 145.5e6,
                channel: None,
                origin: "grid",
                mode: "nbfm",
                start_ns,
                audio_rate: 8000,
                wav_path: &rel,
            })
            .unwrap();
        let secs = samples.len() as f64 / 8000.0;
        ix.complete(
            id,
            start_ns + (secs * 1e9) as i64,
            secs,
            secs,
            20.0,
            20.0,
            &rel,
            bytes,
        )
        .unwrap();
        id
    }

    #[test]
    fn a_queued_picture_ends_up_in_the_index_and_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
        let start = 1_798_500_000_000_000_000;
        let id = record(dir.path(), &ix, start, &crate::sstv::tests::robot36(1.0));
        let plain = record(dir.path(), &ix, start + 1, &vec![0.1; 8000 * 5]);
        let gone = record(dir.path(), &ix, start + 2, &vec![0.1; 8000 * 5]);
        std::fs::remove_file(dir.path().join(format!("2026/12/29/{}.wav", start + 2))).unwrap();
        ix.queue_decode(id, 1).unwrap();
        ix.queue_decode(plain, 2).unwrap();
        let mut o = Options {
            dir: dir.path().into(),
            backfill: false,
            once: true,
        };
        let stop = AtomicBool::new(false);
        let s = run(&o, &stop).unwrap();
        assert_eq!((s.looked_at, s.found, s.failed), (2, 1, 0));
        let all = ix
            .data(
                &[],
                &PacketQuery {
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(all.len(), 1);
        let d = &all[0];
        assert_eq!(d.recording, Some(id));
        assert_eq!(d.mode.as_deref(), Some("SSTV Robot 36"));
        assert!((d.start_ns - start - 1_000_000_000).abs() < 400_000_000);
        let file = d.file_path.as_deref().unwrap();
        assert_eq!(file, format!("2026/12/29/{start}.png"));
        let on_disk = std::fs::read(dir.path().join(file)).unwrap();
        assert!(on_disk.starts_with(b"\x89PNG"));
        assert_eq!(d.file_bytes, Some(on_disk.len() as i64));
        // The rest is looked at only when asked for. Its audio is gone.
        o.backfill = true;
        let s = run(&o, &stop).unwrap();
        assert_eq!((s.looked_at, s.found, s.failed), (1, 0, 1));
        let _ = gone;
    }
}
