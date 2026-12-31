//! Works through the queue of recordings.

use crate::lines::{self, Track};
use crate::modem::Programs;
use crate::session::{self, Sessions};
use crate::{Found, Sounds, VERSION, data_sounds, decode, sounds};
use scanner_core::clock::now_ns;
use scanner_store::Index;
use scanner_store::data::{Data, Job, NewData, Part, picture_path};
use scanner_store::index::IndexError;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How often to look for something new.
const LOOK: Duration = Duration::from_secs(2);
/// How often to see whether a session is over when nothing new comes.
const LOOK_HELD: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct Options {
    /// The recordings folder.
    pub dir: PathBuf,
    /// Also look through the recordings already there.
    pub backfill: bool,
    /// Stop once nothing waits.
    pub once: bool,
    pub programs: Programs,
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
    let mut looked = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        // Nothing was written since the queue was empty: still empty, unless
        // a session is over by now.
        let version = ix.data_version()?;
        let mut work = None;
        if seen != Some(version) || looked.elapsed() >= LOOK_HELD {
            looked = Instant::now();
            for backfill in [false, true] {
                if let Some(job) = ix.next_decode(backfill)? {
                    work = Some(Work::Recording(job));
                } else if let Some(parts) = ix.next_held(backfill, now_ns())? {
                    work = Some(Work::Session(parts));
                }
                if work.is_some() {
                    break;
                }
            }
        }
        let Some(work) = work else {
            seen = Some(version);
            if o.once || pause(LOOK, stop) {
                break;
            }
            continue;
        };
        let job = match work {
            Work::Recording(job) => job,
            Work::Session(parts) => {
                read_session(o, &ix, &parts, stop, &mut stats)?;
                continue;
            }
        };
        let started = Instant::now();
        let r = look(o, &ix, &job)?;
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

enum Work {
    Recording(Job),
    Session(Vec<Part>),
}

/// Decode a session and store it.
fn read_session(
    o: &Options,
    ix: &Index,
    parts: &[Part],
    stop: &AtomicBool,
    stats: &mut Stats,
) -> Result<(), IndexError> {
    let started = Instant::now();
    let rest = read_pictures(o, ix, parts, stats)?;
    // Which kind it is was found when each part was looked through; cheaper
    // to find again than to keep.
    let like: Vec<Sounds> = rest
        .iter()
        .map(|p| {
            scanner_store::wav::read(&o.dir.join(&p.job.wav_path))
                .map_or(Sounds::Other, |(rate, x)| data_sounds(&x, rate))
        })
        .collect();
    let is_vara = like.contains(&Sounds::Vara);
    let r = if like.iter().all(|l| *l == Sounds::Other) {
        Ok(Sessions::default())
    } else {
        std::panic::catch_unwind(|| session::decode(&o.dir, &rest, is_vara, &o.programs, stop))
            .unwrap_or_else(|_| Err("the decoder broke on it".into()))
    };
    if stop.load(Ordering::Relaxed) && r.is_err() {
        // Taken up again next time.
        return Ok(());
    }
    let found = r.as_ref().map_err(String::as_str);
    let mut rows: Vec<(i64, NewData)> = found
        .map(|f| f.sessions.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|s| {
            let d = NewData {
                kind: "session",
                mode: Some(&s.mode),
                start_ns: s.start_ns,
                end_ns: s.end_ns,
                text: s.text.as_deref(),
                detail: s.detail.clone(),
                file: None,
            };
            (s.recording, d)
        })
        .collect();
    if let Ok(Sessions {
        unidentified: Some(u),
        ..
    }) = &r
    {
        let d = NewData {
            kind: "unidentified",
            start_ns: u.start_ns,
            end_ns: u.end_ns,
            detail: u.detail.clone(),
            ..Default::default()
        };
        rows.push((u.recording, d));
    }
    let stored = found.map(|f| (rows.as_slice(), f.packets.as_slice()));
    ix.finish_session(parts, VERSION, stored, now_ns())?;
    let mhz = parts[0].job.freq_hz / 1e6;
    match r {
        Ok(Sessions {
            sessions,
            unidentified,
            ..
        }) => {
            stats.found += sessions.len() as u64;
            if let Some(u) = unidentified {
                stats.found += 1;
                eprintln!("{mhz:.4} MHz: unidentified data {}", u.detail);
            }
            for s in &sessions {
                eprintln!(
                    "{mhz:.4} MHz: {} {} in {} recordings ({:.1} s to decode)",
                    s.mode,
                    s.detail["type"].as_str().unwrap_or_default(),
                    parts.len(),
                    started.elapsed().as_secs_f64()
                );
            }
        }
        Err(e) => {
            stats.failed += 1;
            eprintln!("{mhz:.4} MHz, from {}: {e}", parts[0].job.wav_path);
        }
    }
    Ok(())
}

/// Read the pictures in a session's recordings joined together, in place of
/// the parts of them that were found in single ones. Returns the recordings
/// without a picture.
fn read_pictures(
    o: &Options,
    ix: &Index,
    parts: &[Part],
    stats: &mut Stats,
) -> Result<Vec<Part>, IndexError> {
    let all = ix.with_neighbours(parts)?;
    let ids: Vec<i64> = all.iter().map(|p| p.job.recording).collect();
    let mut old = ix.pictures_of(&ids)?;
    let base = all[0].job.start_ns;
    let secs = |ns: i64| (ns - base) as f64 / 1e9;
    let lines = |d: &serde_json::Value| d["lines"].as_u64().unwrap_or(0);
    let whole: Vec<(f64, f64)> = old
        .iter()
        .filter(|d| lines(&d.detail) >= d.detail["height"].as_u64().unwrap_or(0))
        .map(|d| (secs(d.start_ns), secs(d.end_ns)))
        .collect();
    let found = std::panic::catch_unwind(|| {
        let tracks = all.iter().filter_map(|p| {
            // One whose audio is gone leaves a gap.
            let (rate, x) = scanner_store::wav::read(&o.dir.join(&p.job.wav_path)).ok()?;
            Track::new(secs(p.job.start_ns), &x, rate)
        });
        lines::pictures(tracks.collect(), &whole)
    })
    .unwrap_or_default();
    for f in found {
        let at = |s: f64| base + (s * 1e9) as i64;
        let (start_ns, end_ns) = (at(f.start), at(f.end));
        let over = |d: &Data| d.start_ns < end_ns && start_ns < d.end_ns;
        if old
            .iter()
            .any(|d| over(d) && lines(&d.detail) >= lines(&f.detail))
        {
            continue;
        }
        let Some(png) = &f.picture else { continue };
        let first = all
            .iter()
            .find(|p| p.job.end_ns > start_ns)
            .unwrap_or(&all[0]);
        let taken = |rel: &String| old.iter().any(|d| d.file_path.as_ref() == Some(rel));
        let rel = (0..)
            .map(|n| picture_path(&first.job.wav_path, n))
            .find(|rel| !taken(rel))
            .unwrap_or_default();
        if let Err(e) = write(&o.dir.join(&rel), png) {
            eprintln!("writing {rel}: {e}");
            stats.failed += 1;
            continue;
        }
        let new = NewData {
            kind: f.kind,
            mode: Some(&f.mode),
            start_ns,
            end_ns,
            text: None,
            detail: f.detail.clone(),
            file: Some((&rel, png.len() as u64)),
        };
        let gone: Vec<i64> = old.iter().filter(|d| over(d)).map(|d| d.id).collect();
        for file in ix.replace_pictures(&gone, first.job.recording, &new, now_ns())? {
            let _ = std::fs::remove_file(o.dir.join(file));
        }
        old = ix.pictures_of(&ids)?;
        stats.found += 1;
        eprintln!(
            "{:.4} MHz: {} from {} of its lines, in {rel}",
            first.job.freq_hz / 1e6,
            f.mode,
            lines(&f.detail)
        );
    }
    let free = |p: &&Part| {
        !old.iter()
            .any(|d| d.start_ns < p.job.end_ns && p.job.start_ns < d.end_ns)
    };
    Ok(parts.iter().filter(free).cloned().collect())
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
fn look(o: &Options, ix: &Index, job: &Job) -> Result<Result<Vec<Found>, String>, IndexError> {
    let dir = &o.dir;
    let mut like = Sounds::Other;
    let r = found_in(dir, job).and_then(|(found, sounds)| {
        like = sounds;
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
    let hold = match like {
        Sounds::Vara | Sounds::Picture => true,
        // Packet radio is as steady, and the scanner read it already.
        Sounds::Data { lasting } if lasting || o.programs.modem73.is_some() => {
            !ix.has_packets(job.freq_hz, job.start_ns, job.end_ns)?
        }
        _ => false,
    };
    if hold && r.is_ok() {
        ix.hold_decode(job.recording)?;
    }
    Ok(r)
}

fn found_in(dir: &Path, job: &Job) -> Result<(Vec<Found>, Sounds), String> {
    let (rate, samples) = scanner_store::wav::read(&dir.join(&job.wav_path))
        .map_err(|e| format!("reading it: {e}"))?;
    // A decoder that breaks on one recording must not stop the others.
    std::panic::catch_unwind(|| {
        let found = decode(&samples, rate)?;
        let like = sounds(&samples, rate, &found);
        Ok((found, like))
    })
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
        record_on(145.5e6, dir, ix, start_ns, samples)
    }

    fn record_on(freq_hz: f64, dir: &Path, ix: &Index, start_ns: i64, samples: &[f32]) -> i64 {
        let rel = format!("2026/12/29/{start_ns}.wav");
        let mut w = WavWriter::create(&dir.join(&rel), 8000).unwrap();
        w.write(samples).unwrap();
        let (_, bytes) = w.finish(8000).unwrap();
        let id = ix
            .insert(&NewRow {
                freq_hz,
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
            programs: Programs::default(),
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

    #[test]
    fn a_picture_in_several_recordings_replaces_its_parts() {
        const S: i64 = 1_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
        let start = 1_798_400_000 * S;
        let x = crate::lines::tests::sent("Scottie 2");
        // The first part is a picture cut short, and was a little off.
        let ids = [(0, 25, 145.4975e6), (27, 60, 145.5e6)].map(|(from, to, hz)| {
            let part = &x[from * 8000..to * 8000];
            let id = record_on(hz, dir.path(), &ix, start + from as i64 * S, part);
            ix.queue_decode(id, 1).unwrap();
            id
        });
        let o = Options {
            dir: dir.path().into(),
            backfill: false,
            once: true,
            programs: Programs::default(),
        };
        run(&o, &AtomicBool::new(false)).unwrap();
        let q = PacketQuery {
            limit: 10,
            ..Default::default()
        };
        let all = ix.data(&[], &q).unwrap();
        assert_eq!(all.len(), 1, "{all:?}");
        let d = &all[0];
        assert_eq!((d.recording, d.kind.as_str()), (Some(ids[0]), "picture"));
        assert_eq!(d.mode.as_deref(), Some("SSTV Scottie 2"));
        assert!(d.end_ns > start + 59 * S);
        let lines = d.detail["lines"].as_i64().unwrap();
        assert!((200..210).contains(&lines), "{lines}");
        // Only its own file is left.
        let day = dir.path().join("2026/12/29");
        let files = std::fs::read_dir(day).unwrap();
        let pngs: Vec<_> = files
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|f| f.ends_with(".png"))
            .collect();
        assert_eq!(pngs.len(), 1);
        assert!(d.file_path.as_ref().unwrap().ends_with(&pngs[0]));
        // Looked through again, it is found again, once.
        ix.queue_backfill(VERSION + 1, 1).unwrap();
        let mut o = o;
        o.backfill = true;
        run(&o, &AtomicBool::new(false)).unwrap();
        let again = ix.data(&[], &q).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].detail, d.detail);
    }

    #[test]
    fn data_nobody_can_read_is_listed_once_a_session() {
        const S: i64 = 1_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
        let start = 1_798_400_000 * S;
        let rtty = crate::unknown::tests::rtty(6);
        // Two overs, a blip that isn't worth a line alone, and another
        // time later.
        let ids = [0, 16, 32, 3600].map(|at| {
            let x = if at == 32 { &rtty[..20_000] } else { &rtty[..] };
            let id = record(dir.path(), &ix, start + at * S, x);
            ix.queue_decode(id, 1).unwrap();
            id
        });
        let o = Options {
            dir: dir.path().into(),
            backfill: false,
            once: true,
            programs: Programs::default(),
        };
        let s = run(&o, &AtomicBool::new(false)).unwrap();
        assert_eq!((s.looked_at, s.found, s.failed), (4, 2, 0));
        let q = PacketQuery {
            limit: 10,
            ..Default::default()
        };
        let all = ix.data(&["unidentified"], &q).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].recording, Some(ids[3]));
        let d = &all[1];
        assert_eq!(d.recording, Some(ids[0]));
        assert_eq!((d.start_ns, d.end_ns), (start, start + 22 * S));
        assert_eq!((&d.detail["count"], d.mode.as_deref()), (&2.into(), None));
        assert_eq!(d.detail["secs"], 12.0);
    }
}
