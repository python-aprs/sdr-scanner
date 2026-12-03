//! Transcripts: speech to text of a recording, asked for from the web UI and
//! done by a worker (`scanner_web::transcribe`) one at a time.
//!
//! A transcript is `pending` until the worker gets to it, then `done` with
//! the text and its timed segments, or `failed` with why. One asked for with
//! `follow` carries on along its QSO: each new over that joins that QSO is
//! asked for too (see [`Index::follows`]).
//!
//! A QSO's summary (a chat model's overview of its transcript) is kept under
//! the QSO's id, its first over's recording, with how many overs it read.

use crate::index::{Index, IndexError};
use rusqlite::{OptionalExtension, params};

/// One timed piece of a transcript, in seconds from the recording's start.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Transcript {
    pub id: i64,
    pub status: String,
    pub follow: bool,
    pub model: Option<String>,
    pub text: Option<String>,
    pub segments: Vec<Segment>,
    pub error: Option<String>,
}

impl Index {
    /// Ask for these recordings' transcripts. One already done or waiting
    /// stays as it is (taking on `follow` if asked); a failed one is tried
    /// again. Returns how many are newly waiting.
    pub fn request_transcripts(
        &self,
        ids: &[i64],
        follow: bool,
        now_ns: i64,
    ) -> Result<usize, IndexError> {
        let tx = self.db.unchecked_transaction()?;
        let mut n = 0;
        {
            let mut st = tx.prepare(
                "INSERT INTO transcripts (transmission_id, status, follow, requested_ns)
                 SELECT id, 'pending', ?2, ?3 FROM transmissions
                  WHERE id = ?1 AND status = 'complete'
                 ON CONFLICT (transmission_id) DO UPDATE SET
                    follow = MAX(follow, excluded.follow),
                    status = CASE status WHEN 'failed' THEN 'pending' ELSE status END,
                    requested_ns = CASE status WHEN 'failed' THEN excluded.requested_ns
                                   ELSE requested_ns END,
                    error = CASE status WHEN 'failed' THEN NULL ELSE error END",
            )?;
            let mut pending =
                tx.prepare("SELECT status FROM transcripts WHERE transmission_id = ?1")?;
            for id in ids {
                let before: Option<String> = pending.query_row([id], |r| r.get(0)).optional()?;
                let changed = st.execute(params![id, follow, now_ns])?;
                if changed > 0 && !matches!(before.as_deref(), Some("pending" | "done")) {
                    n += 1;
                }
            }
        }
        tx.commit()?;
        Ok(n)
    }

    /// The transcript waiting longest: its id and WAV path.
    pub fn next_transcript(&self) -> Result<Option<(i64, String)>, IndexError> {
        Ok(self
            .db
            .query_row(
                "SELECT t.id, t.wav_path FROM transcripts tr
                   JOIN transmissions t ON t.id = tr.transmission_id
                  WHERE tr.status = 'pending'
                  ORDER BY tr.requested_ns, t.id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Store what the worker made of a transcript: the model, text and
    /// segments, or why it failed.
    pub fn finish_transcript(
        &self,
        id: i64,
        result: Result<(&str, &str, &[Segment]), &str>,
        now_ns: i64,
    ) -> Result<(), IndexError> {
        match result {
            Ok((model, text, segments)) => self.db.execute(
                "UPDATE transcripts SET status = 'done', done_ns = ?2, model = ?3, text = ?4,
                        segments = ?5, error = NULL
                  WHERE transmission_id = ?1",
                params![
                    id,
                    now_ns,
                    model,
                    text,
                    serde_json::to_string(segments).unwrap_or_default()
                ],
            )?,
            Err(e) => self.db.execute(
                "UPDATE transcripts SET status = 'failed', done_ns = ?2, error = ?3
                  WHERE transmission_id = ?1",
                params![id, now_ns, e],
            )?,
        };
        Ok(())
    }

    /// These recordings' transcripts (ones never asked for are left out).
    pub fn transcripts(&self, ids: &[i64]) -> Result<Vec<Transcript>, IndexError> {
        let list: Vec<String> = ids.iter().map(i64::to_string).collect();
        let mut st = self.db.prepare(
            "SELECT transmission_id, status, follow, model, text, segments, error
               FROM transcripts WHERE transmission_id IN (SELECT value FROM json_each(?1))",
        )?;
        Ok(st
            .query_map([format!("[{}]", list.join(","))], |r| {
                let segments: Option<String> = r.get(5)?;
                Ok(Transcript {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    follow: r.get(2)?,
                    model: r.get(3)?,
                    text: r.get(4)?,
                    segments: segments
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default(),
                    error: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Whether any of these recordings' transcripts was asked for with
    /// `follow`: a QSO being transcribed as it goes.
    pub fn follows(&self, ids: &[i64]) -> Result<bool, IndexError> {
        let list: Vec<String> = ids.iter().map(i64::to_string).collect();
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM transcripts WHERE follow
                 AND transmission_id IN (SELECT value FROM json_each(?1)))",
            [format!("[{}]", list.join(","))],
            |r| r.get(0),
        )?)
    }
}

/// A QSO's summary.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Summary {
    pub qso_id: i64,
    /// How many transcribed overs it was made from.
    pub overs: i64,
    pub model: Option<String>,
    pub text: String,
    pub created_ns: i64,
}

impl Index {
    /// Keep (or replace) a QSO's summary.
    pub fn set_summary(&self, s: &Summary) -> Result<(), IndexError> {
        self.db.execute(
            "INSERT INTO qso_summaries (qso_id, overs, model, text, created_ns)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (qso_id) DO UPDATE SET overs = excluded.overs,
                model = excluded.model, text = excluded.text, created_ns = excluded.created_ns",
            params![s.qso_id, s.overs, s.model, s.text, s.created_ns],
        )?;
        Ok(())
    }

    /// The summaries of these QSOs (by id) that have one.
    pub fn summaries(&self, qso_ids: &[i64]) -> Result<Vec<Summary>, IndexError> {
        let list: Vec<String> = qso_ids.iter().map(i64::to_string).collect();
        let mut st = self.db.prepare(
            "SELECT qso_id, overs, model, text, created_ns FROM qso_summaries
              WHERE qso_id IN (SELECT value FROM json_each(?1))",
        )?;
        Ok(st
            .query_map([format!("[{}]", list.join(","))], |r| {
                Ok(Summary {
                    qso_id: r.get(0)?,
                    overs: r.get(1)?,
                    model: r.get(2)?,
                    text: r.get(3)?,
                    created_ns: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

/// A transcript as SubRip (`.srt`), its times shifted by `offset` seconds.
/// Numbering starts at `first`, so several can be joined into one file.
pub fn srt(segments: &[Segment], offset: f64, first: usize) -> String {
    fn ts(t: f64) -> String {
        let ms = (t.max(0.0) * 1000.0).round() as u64;
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    }
    let mut out = String::new();
    for (i, s) in segments.iter().enumerate() {
        out += &format!(
            "{}\n{} --> {}\n{}\n\n",
            first + i,
            ts(s.start + offset),
            ts(s.end + offset),
            s.text.trim()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::NewRow;

    fn recording(ix: &Index, at: i64) -> i64 {
        let id = ix
            .insert(&NewRow {
                freq_hz: 146.52e6,
                channel: None,
                origin: "listed",
                mode: "nbfm",
                start_ns: at,
                audio_rate: 8000,
                wav_path: "a.wav",
            })
            .unwrap();
        ix.complete(id, at + 5_000_000_000, 5.0, 5.0, 20.0, 15.0, "a.wav", 14)
            .unwrap();
        id
    }

    #[test]
    fn asked_for_waits_then_is_done_or_failed_and_a_failure_is_retried() {
        let ix = Index::in_memory().unwrap();
        let a = recording(&ix, 1_000);
        let b = recording(&ix, 2_000);
        assert_eq!(ix.request_transcripts(&[a, b, 999], false, 10).unwrap(), 2);
        assert_eq!(ix.request_transcripts(&[a], true, 11).unwrap(), 0);
        assert!(ix.follows(&[a]).unwrap());
        assert!(!ix.follows(&[b]).unwrap());
        assert_eq!(ix.next_transcript().unwrap(), Some((a, "a.wav".into())));
        let seg = [Segment {
            start: 0.5,
            end: 2.0,
            text: " CQ CQ".into(),
        }];
        ix.finish_transcript(a, Ok(("m", "CQ CQ", &seg)), 20)
            .unwrap();
        ix.finish_transcript(b, Err("HTTP 500"), 21).unwrap();
        assert_eq!(ix.next_transcript().unwrap(), None);
        let t = ix.transcripts(&[a, b]).unwrap();
        let ta = t.iter().find(|t| t.id == a).unwrap();
        assert_eq!(
            (ta.status.as_str(), ta.segments.as_slice()),
            ("done", &seg[..])
        );
        assert_eq!(
            ix.get(a).unwrap().unwrap().transcript.as_deref(),
            Some("done")
        );
        assert_eq!(
            ix.get(b).unwrap().unwrap().transcript.as_deref(),
            Some("failed")
        );
        // Asking again retries the failed one only.
        assert_eq!(ix.request_transcripts(&[a, b], false, 30).unwrap(), 1);
        assert_eq!(ix.next_transcript().unwrap(), Some((b, "a.wav".into())));
        // A summary is kept under the QSO's first over, replaced when
        // made again.
        let mut s = Summary {
            qso_id: a,
            overs: 1,
            model: None,
            text: "one".into(),
            created_ns: 1,
        };
        ix.set_summary(&s).unwrap();
        s.overs = 2;
        s.text = "two".into();
        ix.set_summary(&s).unwrap();
        assert_eq!(ix.summaries(&[a, b]).unwrap(), vec![s]);
        // They go with their recording.
        ix.delete(a).unwrap();
        assert!(ix.transcripts(&[a]).unwrap().is_empty());
        assert!(ix.summaries(&[a]).unwrap().is_empty());
    }

    #[test]
    fn srt_numbers_and_shifts() {
        let seg = [
            Segment {
                start: 0.8,
                end: 3.5,
                text: "N7BLU, KM7DXL.".into(),
            },
            Segment {
                start: 61.0,
                end: 62.25,
                text: " How you doing?".into(),
            },
        ];
        assert_eq!(
            srt(&seg, 3600.0, 5),
            "5\n01:00:00,800 --> 01:00:03,500\nN7BLU, KM7DXL.\n\n\
             6\n01:01:01,000 --> 01:01:02,250\nHow you doing?\n\n"
        );
    }
}
