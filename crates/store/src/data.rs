//! Data modes decoded from recordings after the fact (`scanner decode`).
//!
//! The recorder queues each FM or SSB recording in `decode_jobs`. The
//! decoder, a program of its own, takes them one at a time, and stores what
//! it finds in `data`: one row for each picture or other piece of traffic.
//! Files that go with a row (a picture) are kept in the recordings folder as
//! long as the recording is.

use crate::index::{Index, IndexError, PacketQuery};
use rusqlite::{OptionalExtension, Row as SqlRow, params};
use std::path::Path;

/// Something decoded from a recording.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Data {
    pub id: i64,
    /// `picture`.
    pub kind: String,
    /// The mode it was sent with, as shown: `SSTV Robot 36`.
    pub mode: Option<String>,
    pub start_ns: i64,
    pub end_ns: i64,
    pub freq_hz: f64,
    pub channel: Option<String>,
    /// The recording it came from.
    pub recording: Option<i64>,
    /// What was read, for people and for searching.
    pub text: Option<String>,
    /// More about it, depending on the kind.
    pub detail: serde_json::Value,
    /// When it was decoded.
    pub decoded_ns: i64,
    /// The file that goes with it, inside the recordings folder. Empty once
    /// it was deleted to make space.
    #[serde(skip)]
    pub file_path: Option<String>,
    pub file_bytes: Option<i64>,
}

/// A [`Data`] to store.
#[derive(Debug, Clone, Default)]
pub struct NewData<'a> {
    pub kind: &'a str,
    pub mode: Option<&'a str>,
    pub start_ns: i64,
    pub end_ns: i64,
    pub text: Option<&'a str>,
    pub detail: serde_json::Value,
    /// Path inside the recordings folder, and size.
    pub file: Option<(&'a str, u64)>,
}

/// What a recording holds, as its row in the list says it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DataTag {
    pub id: i64,
    pub kind: String,
    pub mode: Option<String>,
}

/// A recording to look through.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub recording: i64,
    pub wav_path: String,
    pub start_ns: i64,
    pub freq_hz: f64,
    pub audio_rate: u32,
}

/// How far the decoder is behind.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct Queue {
    /// New recordings waiting.
    pub waiting: i64,
    /// When the oldest of them was queued.
    pub since_ns: Option<i64>,
    /// Older recordings waiting, from `scanner decode --backfill`.
    pub backfill: i64,
    /// Whether anything was ever decoded here.
    pub used: bool,
}

/// Packets or FT8 messages counted together.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Run {
    pub count: i64,
    pub stations: i64,
    pub start_ns: i64,
    pub end_ns: i64,
    /// Their frequency, when it is one.
    pub freq_hz: Option<f64>,
}

/// A packet of a connection between two stations.
#[derive(Debug, Clone, PartialEq)]
pub struct Connected {
    pub time_ns: i64,
    pub freq_hz: f64,
    pub source: String,
    pub dest: String,
}

/// The high-volume kinds that are shown as a [`Run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Many {
    /// APRS and other packets sent without a connection.
    Aprs,
    Ft8,
}

impl Many {
    /// Its table, the column naming the sender, the one searched, and which
    /// of its rows.
    fn sql(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Many::Aprs => ("packets", "source", "text", "ui = 1"),
            Many::Ft8 => ("ft8", "call_de", "message", "1"),
        }
    }

    fn filter(self) -> String {
        let (_, _, text, which) = self.sql();
        format!(
            "{which} AND (?1 IS NULL OR freq_hz >= ?1) AND (?2 IS NULL OR freq_hz <= ?2)
             AND (?3 IS NULL OR time_ns >= ?3) AND (?4 IS NULL OR time_ns < ?4)
             AND (?5 IS NULL OR instr(lower({text}), lower(?5)) > 0)"
        )
    }
}

fn data(r: &SqlRow) -> rusqlite::Result<Data> {
    let detail: Option<String> = r.get("detail")?;
    Ok(Data {
        id: r.get("id")?,
        kind: r.get("kind")?,
        mode: r.get("mode")?,
        start_ns: r.get("start_ns")?,
        end_ns: r.get("end_ns")?,
        freq_hz: r.get("freq_hz")?,
        channel: r.get("channel")?,
        recording: r.get("transmission_id")?,
        text: r.get("text")?,
        detail: detail
            .and_then(|d| serde_json::from_str(&d).ok())
            .unwrap_or_default(),
        decoded_ns: r.get("decoded_ns")?,
        file_path: r.get("file_path")?,
        file_bytes: r.get("file_bytes")?,
    })
}

/// Shortest recording worth looking through (s): the quickest picture takes
/// longer.
const MIN_SECS: f64 = 2.0;

/// The recordings that may hold data: FM and SSB ones that aren't a digital
/// voice call.
const DECODABLE: &str = "status = 'complete' AND mode IN ('nbfm', 'usb', 'lsb')";

impl Index {
    // ---- the queue ----

    /// Note that a recording is not to be looked through, as its channel is
    /// set not to be (`decode = false`), so that a backfill leaves it alone.
    pub fn skip_decode(&self, recording: i64, now_ns: i64) -> Result<(), IndexError> {
        self.db.execute(
            "INSERT OR IGNORE INTO decode_jobs (transmission_id, status, backfill, queued_ns)
             VALUES (?1, 'skipped', 0, ?2)",
            params![recording, now_ns],
        )?;
        Ok(())
    }

    /// Queue a recording for the decoder, if it may hold data.
    pub fn queue_decode(&self, recording: i64, now_ns: i64) -> Result<(), IndexError> {
        self.db.execute(
            &format!(
                "INSERT OR IGNORE INTO decode_jobs (transmission_id, status, backfill, queued_ns)
                 SELECT id, 'pending', 0, ?2 FROM transmissions
                 WHERE id = ?1 AND {DECODABLE} AND audio_secs >= ?3"
            ),
            params![recording, now_ns, MIN_SECS],
        )?;
        Ok(())
    }

    /// Queue every recording still on disk that wasn't looked through by
    /// this `version` of the decoder, for when nothing newer waits. Returns
    /// how many.
    pub fn queue_backfill(&self, version: i64, now_ns: i64) -> Result<usize, IndexError> {
        Ok(self.db.execute(
            &format!(
                "INSERT INTO decode_jobs (transmission_id, status, backfill, queued_ns)
                 SELECT id, 'pending', 1, ?2 FROM transmissions
                 WHERE {DECODABLE} AND audio_secs >= ?3
                 ON CONFLICT (transmission_id) DO UPDATE
                     SET status = 'pending', backfill = 1, queued_ns = ?2, tries = 0
                     WHERE status IN ('done', 'failed') AND version < ?1"
            ),
            params![version, now_ns, MIN_SECS],
        )?)
    }

    /// The decoder started: what an earlier run was at when it ended is tried
    /// once more, and after that given up on, as it may be what ended it.
    pub fn resume_decode(&self) -> Result<(), IndexError> {
        self.db.execute(
            "UPDATE decode_jobs SET
                 status = CASE WHEN tries < 2 THEN 'pending' ELSE 'failed' END,
                 error = CASE WHEN tries < 2 THEN NULL ELSE 'the decoder stopped while on it' END
             WHERE status = 'running'",
            [],
        )?;
        Ok(())
    }

    /// Take the next recording to look through: new ones as they came, then
    /// old ones, newest first.
    pub fn next_decode(&self) -> Result<Option<Job>, IndexError> {
        for (backfill, order) in [(0, "j.queued_ns, t.id"), (1, "t.id DESC")] {
            let job = self
                .db
                .prepare_cached(&format!(
                    "SELECT t.id, t.wav_path, t.start_ns, t.freq_hz, t.audio_rate
                     FROM decode_jobs j JOIN transmissions t ON t.id = j.transmission_id
                     WHERE j.status = 'pending' AND j.backfill = ?1 AND t.status = 'complete'
                     ORDER BY {order} LIMIT 1"
                ))?
                .query_row([backfill], |r| {
                    Ok(Job {
                        recording: r.get(0)?,
                        wav_path: r.get(1)?,
                        start_ns: r.get(2)?,
                        freq_hz: r.get(3)?,
                        audio_rate: r.get(4)?,
                    })
                })
                .optional()?;
            if let Some(j) = job {
                self.db.execute(
                    "UPDATE decode_jobs SET status = 'running', tries = tries + 1
                     WHERE transmission_id = ?1",
                    [j.recording],
                )?;
                return Ok(Some(j));
            }
        }
        Ok(None)
    }

    /// Store what was found in a recording, or why it couldn't be looked
    /// through, in place of what an earlier look found. Returns the files
    /// that were stored for it before and are not any more.
    pub fn finish_decode(
        &self,
        recording: i64,
        version: i64,
        found: Result<&[NewData], &str>,
        now_ns: i64,
    ) -> Result<Vec<String>, IndexError> {
        let tx = self.db.unchecked_transaction()?;
        let mut old = Vec::new();
        if let Ok(found) = found {
            old = tx
                .prepare(
                    "SELECT file_path FROM data WHERE transmission_id = ?1 AND file_path > ''",
                )?
                .query_map([recording], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            old.retain(|f: &String| !found.iter().any(|d| d.file.is_some_and(|(p, _)| p == f)));
            tx.execute("DELETE FROM data WHERE transmission_id = ?1", [recording])?;
            for d in found {
                let detail = (!d.detail.is_null()).then(|| d.detail.to_string());
                tx.execute(
                    "INSERT INTO data (kind, mode, start_ns, end_ns, freq_hz, channel,
                         transmission_id, text, detail, decoded_ns, file_path, file_bytes)
                     SELECT ?2, ?3, ?4, ?5, freq_hz, channel, id, ?6, ?7, ?8, ?9, ?10
                     FROM transmissions WHERE id = ?1",
                    params![
                        recording,
                        d.kind,
                        d.mode,
                        d.start_ns,
                        d.end_ns,
                        d.text,
                        detail,
                        now_ns,
                        d.file.map(|f| f.0),
                        d.file.map(|f| f.1 as i64),
                    ],
                )?;
            }
        }
        tx.execute(
            "UPDATE decode_jobs SET status = ?2, version = ?3, done_ns = ?4, error = ?5
             WHERE transmission_id = ?1",
            params![
                recording,
                if found.is_ok() { "done" } else { "failed" },
                version,
                now_ns,
                found.err()
            ],
        )?;
        tx.commit()?;
        Ok(old)
    }

    pub fn decode_queue(&self) -> Result<Queue, IndexError> {
        let mut q = self.db.query_row(
            "SELECT COALESCE(SUM(j.backfill = 0), 0), MIN(CASE j.backfill WHEN 0 THEN j.queued_ns END),
                    COALESCE(SUM(j.backfill), 0)
             FROM decode_jobs j JOIN transmissions t ON t.id = j.transmission_id
             WHERE j.status IN ('pending', 'running') AND t.status = 'complete'",
            [],
            |r| {
                Ok(Queue {
                    waiting: r.get(0)?,
                    since_ns: r.get(1)?,
                    backfill: r.get(2)?,
                    used: false,
                })
            },
        )?;
        q.used = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM decode_jobs WHERE status = 'done')",
            [],
            |r| r.get(0),
        )?;
        Ok(q)
    }

    /// Changes whenever another connection writes to the index.
    pub fn data_version(&self) -> Result<i64, IndexError> {
        Ok(self
            .db
            .pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    // ---- what was found ----

    /// The newest [`Data`]'s id, 0 without any.
    pub fn last_data(&self) -> Result<i64, IndexError> {
        Ok(self
            .db
            .query_row("SELECT COALESCE(MAX(id), 0) FROM data", [], |r| r.get(0))?)
    }

    pub fn data_by_id(&self, id: i64) -> Result<Option<Data>, IndexError> {
        Ok(self
            .db
            .query_row("SELECT * FROM data WHERE id = ?1", [id], data)
            .optional()?)
    }

    /// Data of these kinds (any, when empty) matching `q`, newest first.
    /// Of `q`, the ids aren't used: page with `until_ns`.
    pub fn data(&self, kinds: &[&str], q: &PacketQuery) -> Result<Vec<Data>, IndexError> {
        let kinds = serde_json::json!(kinds).to_string();
        let mut st = self.db.prepare_cached(
            "SELECT * FROM data
             WHERE (?1 IS NULL OR freq_hz >= ?1) AND (?2 IS NULL OR freq_hz <= ?2)
               AND (?3 IS NULL OR start_ns >= ?3) AND (?4 IS NULL OR start_ns < ?4)
               AND (?5 IS NULL OR instr(lower(COALESCE(text, '') || ' ' || COALESCE(mode, '')
                                              || ' ' || COALESCE(channel, '')), lower(?5)) > 0)
               AND (?6 = '[]' OR kind IN (SELECT value FROM json_each(?6)))
             ORDER BY start_ns DESC, id DESC LIMIT ?7",
        )?;
        Ok(st
            .query_map(
                params![
                    q.freq_min,
                    q.freq_max,
                    q.since_ns,
                    q.until_ns,
                    q.text,
                    kinds,
                    q.limit.min(Self::TIMELINE_MAX) as i64
                ],
                data,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Everything of one kind matching `q`, counted; `None` if nothing does.
    pub fn run(&self, what: Many, q: &PacketQuery) -> Result<Option<Run>, IndexError> {
        let (table, from, ..) = what.sql();
        let mut st = self.db.prepare_cached(&format!(
            "SELECT COUNT(*), COUNT(DISTINCT {from}), MIN(time_ns), MAX(time_ns),
                    MIN(freq_hz), MAX(freq_hz)
             FROM {table} WHERE {}",
            what.filter()
        ))?;
        Ok(st.query_row(
            params![q.freq_min, q.freq_max, q.since_ns, q.until_ns, q.text],
            |r| {
                let count: i64 = r.get(0)?;
                if count == 0 {
                    return Ok(None);
                }
                let (lo, hi): (f64, f64) = (r.get(4)?, r.get(5)?);
                Ok(Some(Run {
                    count,
                    stations: r.get(1)?,
                    start_ns: r.get(2)?,
                    end_ns: r.get(3)?,
                    freq_hz: (hi - lo < 1.0).then_some(hi),
                }))
            },
        )?)
    }

    /// When the newest one of a kind matching `q` was heard.
    pub fn newest(&self, what: Many, q: &PacketQuery) -> Result<Option<i64>, IndexError> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT time_ns FROM {} WHERE {} ORDER BY time_ns DESC LIMIT 1",
            what.sql().0,
            what.filter()
        ))?;
        Ok(st
            .query_row(
                params![q.freq_min, q.freq_max, q.since_ns, q.until_ns, q.text],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The packets of connections matching `q`, newest first, at most
    /// [`Self::TIMELINE_MAX`].
    pub fn connected(&self, q: &PacketQuery) -> Result<Vec<Connected>, IndexError> {
        let mut st = self.db.prepare_cached(
            "SELECT time_ns, freq_hz, source, dest FROM packets
             WHERE ui = 0 AND (?1 IS NULL OR freq_hz >= ?1) AND (?2 IS NULL OR freq_hz <= ?2)
               AND (?3 IS NULL OR time_ns >= ?3) AND (?4 IS NULL OR time_ns < ?4)
               AND (?5 IS NULL OR instr(lower(text), lower(?5)) > 0)
             ORDER BY time_ns DESC LIMIT ?6",
        )?;
        Ok(st
            .query_map(
                params![
                    q.freq_min,
                    q.freq_max,
                    q.since_ns,
                    q.until_ns,
                    q.text,
                    q.limit.min(Self::TIMELINE_MAX) as i64
                ],
                |r| {
                    Ok(Connected {
                        time_ns: r.get(0)?,
                        freq_hz: r.get(1)?,
                        source: r.get(2)?,
                        dest: r.get(3)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// How many of a kind were heard in each `step_ns` of time: the start of
    /// the step and the count, oldest first.
    pub fn counts(
        &self,
        what: Many,
        q: &PacketQuery,
        step_ns: i64,
    ) -> Result<Vec<(i64, i64)>, IndexError> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT time_ns / ?6 * ?6 AS step, COUNT(*) FROM {} WHERE {}
             GROUP BY step ORDER BY step",
            what.sql().0,
            what.filter()
        ))?;
        Ok(st
            .query_map(
                params![
                    q.freq_min,
                    q.freq_max,
                    q.since_ns,
                    q.until_ns,
                    q.text,
                    step_ns.max(1)
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    // ---- its files ----

    /// Bytes of the files that go with [`Data`].
    pub fn data_bytes(&self) -> Result<u64, IndexError> {
        let n: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(file_bytes), 0) FROM data WHERE file_path > ''",
            [],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// The files of a recording's data, with their sizes.
    pub fn data_files(&self, recording: i64) -> Result<Vec<(String, u64)>, IndexError> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT file_path, COALESCE(file_bytes, 0) FROM data
                 WHERE transmission_id = ?1 AND file_path > ''",
            )?
            .query_map([recording], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The files of a recording's data were deleted.
    pub fn data_files_gone(&self, recording: i64) -> Result<(), IndexError> {
        self.db.execute(
            "UPDATE data SET file_path = '', file_bytes = 0
             WHERE transmission_id = ?1 AND file_path > ''",
            [recording],
        )?;
        Ok(())
    }
}

/// The file for the `n`th (from 0) of a recording's pictures.
pub fn picture_path(wav_rel: &str, n: usize) -> String {
    let stem = wav_rel.strip_suffix(".wav").unwrap_or(wav_rel);
    match n {
        0 => format!("{stem}.png"),
        n => format!("{stem}-{}.png", n + 1),
    }
}

/// Delete a file of the recordings folder; returns the bytes freed. Paths
/// that lead out of the folder are left alone.
pub(crate) fn delete_file(root: &Path, rel: &str) -> u64 {
    let p = Path::new(rel);
    let inside = !p.is_absolute()
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
    let f = root.join(p);
    match std::fs::symlink_metadata(&f) {
        Ok(m) if inside && m.is_file() && std::fs::remove_file(&f).is_ok() => m.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::NewRow;

    fn recording(ix: &Index, start_ns: i64, mode: &str, secs: f64) -> i64 {
        let id = ix
            .insert(&NewRow {
                freq_hz: 145.5e6,
                channel: Some("SSTV"),
                origin: "listed",
                mode,
                start_ns,
                audio_rate: 8000,
                wav_path: "2026/12/29/x.wav",
            })
            .unwrap();
        let end = start_ns + (secs * 1e9) as i64;
        ix.complete(
            id,
            end,
            secs,
            secs,
            20.0,
            20.0,
            &format!("2026/12/29/{id}.wav"),
            10,
        )
        .unwrap();
        id
    }

    #[test]
    fn new_recordings_go_before_old_ones() {
        let ix = Index::in_memory().unwrap();
        let old = [
            recording(&ix, 1, "nbfm", 40.0),
            recording(&ix, 2, "usb", 40.0),
        ];
        // Digital voice and blips hold no data.
        recording(&ix, 3, "dmr", 40.0);
        recording(&ix, 4, "nbfm", 0.5);
        assert_eq!(ix.queue_backfill(1, 10).unwrap(), 2);
        assert_eq!(ix.queue_backfill(1, 10).unwrap(), 0, "queued already");
        let new = recording(&ix, 5, "nbfm", 40.0);
        ix.queue_decode(new, 20).unwrap();
        let q = ix.decode_queue().unwrap();
        assert_eq!(
            (q.waiting, q.since_ns, q.backfill, q.used),
            (1, Some(20), 2, false)
        );
        let mut order = Vec::new();
        while let Some(j) = ix.next_decode().unwrap() {
            order.push(j.recording);
            ix.finish_decode(j.recording, 1, Ok(&[]), 30).unwrap();
        }
        assert_eq!(order, [new, old[1], old[0]]);
        assert!(ix.decode_queue().unwrap().used);
        // The next version of the decoder looks again.
        assert_eq!(ix.queue_backfill(1, 40).unwrap(), 0);
        assert_eq!(ix.queue_backfill(2, 40).unwrap(), 3);
    }

    #[test]
    fn a_second_look_replaces_the_first() {
        let ix = Index::in_memory().unwrap();
        let id = recording(&ix, 1_000, "nbfm", 40.0);
        ix.queue_decode(id, 1).unwrap();
        let picture = |file| NewData {
            kind: "picture",
            mode: Some("SSTV Robot 36"),
            start_ns: 1_500,
            end_ns: 2_000,
            detail: serde_json::json!({ "width": 320 }),
            file: Some((file, 100)),
            ..Default::default()
        };
        assert!(
            ix.finish_decode(id, 1, Ok(&[picture("a.png"), picture("b.png")]), 5)
                .unwrap()
                .is_empty()
        );
        assert_eq!(ix.data_bytes().unwrap(), 200);
        // A failure leaves what there is.
        ix.finish_decode(id, 1, Err("no such file"), 6).unwrap();
        assert_eq!(ix.data_files(id).unwrap().len(), 2);
        assert_eq!(
            ix.finish_decode(id, 2, Ok(&[picture("a.png")]), 7).unwrap(),
            ["b.png"]
        );
        let all = ix
            .data(
                &["picture"],
                &PacketQuery {
                    limit: 9,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].freq_hz, all[0].recording), (145.5e6, Some(id)));
        assert_eq!(all[0].detail["width"], 320);
        let row = ix.get(id).unwrap().unwrap();
        assert_eq!(row.data.unwrap().mode.as_deref(), Some("SSTV Robot 36"));
        // It goes with its recording.
        ix.delete(id).unwrap();
        assert_eq!(ix.last_data().unwrap(), 0);
    }

    #[test]
    fn a_recording_that_ends_the_decoder_is_given_up_on() {
        let ix = Index::in_memory().unwrap();
        let id = recording(&ix, 1, "nbfm", 40.0);
        ix.queue_decode(id, 1).unwrap();
        for _ in 0..2 {
            assert_eq!(ix.next_decode().unwrap().unwrap().recording, id);
            assert_eq!(ix.next_decode().unwrap(), None, "taken");
            ix.resume_decode().unwrap();
        }
        assert_eq!(ix.next_decode().unwrap(), None);
        assert_eq!(ix.decode_queue().unwrap().waiting, 0);
    }

    #[test]
    fn picture_files_sit_next_to_the_recording() {
        assert_eq!(picture_path("a/b.wav", 0), "a/b.png");
        assert_eq!(picture_path("a/b.wav", 1), "a/b-2.png");
    }
}
