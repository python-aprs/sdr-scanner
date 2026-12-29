//! Copying the recordings index to another machine (the hub).
//!
//! A site keeps a log of which rows changed: triggers on each table in
//! [`TABLES`] note the row's id with the next sequence number, so a row
//! changed five times is in it once, with the last. [`Index::changes`] reads
//! the rows after a number as they are now, and [`Index::apply`] writes them
//! into a copy elsewhere, which remembers how far it got ([`Index::copied`]).
//! After any break the copy asks from there.
//!
//! Only a site with a hub keeps the log ([`Index::track`]). It has a random
//! name, its epoch: should the log start over (another index, a new schema),
//! the copy sees another epoch and starts over too.
//!
//! Rows travel with their column names. A copy ignores tables and columns
//! it doesn't know, so the hub and its sites need not be updated in one go.

use crate::index::{Index, IndexError, SCHEMA};
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::path::Path;

/// The tables copied, and each one's key.
const TABLES: &[(&str, &str)] = &[
    ("transmissions", "id"),
    ("tones", "transmission_id"),
    ("dtmf", "transmission_id"),
    ("cw", "transmission_id"),
    ("dmr_calls", "transmission_id"),
    ("ysf_calls", "transmission_id"),
    ("dstar_calls", "transmission_id"),
    ("transcripts", "transmission_id"),
    ("qso_summaries", "qso_id"),
    ("packets", "id"),
    ("ft8", "id"),
    ("data", "id"),
];

/// Most rows in one [`Changes`].
pub const MAX_ROWS: usize = 2000;

/// How far a copy got: the log's epoch and the last number applied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub epoch: String,
    pub seq: i64,
}

/// Rows of one table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rows {
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Json>>,
    /// Ids that no longer exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<i64>,
}

/// What changed after a [`Cursor`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    /// The copy starts over: it had another epoch.
    pub from_start: bool,
    /// Where the copy is once it has applied this.
    pub cursor: Cursor,
    /// There is more to ask for now.
    pub more: bool,
    pub tables: Vec<Rows>,
}

/// The newest rows a batch brought, and the files of deleted recordings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub recording: Option<i64>,
    pub packet: Option<i64>,
    pub ft8: Option<i64>,
    /// Relative paths, as the index has them.
    pub deleted: Vec<String>,
}

fn meta(db: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    db.query_row("SELECT value FROM sync_meta WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

fn set_meta(db: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO sync_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = ?2",
        [key, value],
    )?;
    Ok(())
}

const META: &str = "CREATE TABLE IF NOT EXISTS sync_meta (
    key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;";

/// A value as JSON; a blob as `{"hex": ".."}`.
fn to_json(v: ValueRef<'_>) -> Json {
    match v {
        ValueRef::Null => Json::Null,
        ValueRef::Integer(i) => i.into(),
        ValueRef::Real(f) => f.into(),
        ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
        ValueRef::Blob(b) => {
            let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
            serde_json::json!({ "hex": hex })
        }
    }
}

fn from_json(v: &Json) -> Sql {
    match v {
        Json::Bool(b) => Sql::Integer(i64::from(*b)),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Sql::Integer(i),
            None => Sql::Real(n.as_f64().unwrap_or_default()),
        },
        Json::String(s) => Sql::Text(s.clone()),
        Json::Object(o) => match o.get("hex").and_then(Json::as_str) {
            Some(h) => Sql::Blob(
                h.as_bytes()
                    .chunks_exact(2)
                    .filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
                    .collect(),
            ),
            None => Sql::Null,
        },
        Json::Null | Json::Array(_) => Sql::Null,
    }
}

impl Index {
    /// Keep the log from now on; it starts with every row there is. Does
    /// nothing if it is kept already.
    pub fn track(&self) -> Result<(), IndexError> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute_batch(META)?;
        // A migration may have rebuilt a table, triggers and all.
        let version = SCHEMA.version().to_string();
        if meta(&tx, "tracked_schema")?.as_deref() == Some(&version) {
            return Ok(());
        }
        tx.execute_batch(
            "DROP TABLE IF EXISTS changes;
             CREATE TABLE changes (
                 tbl TEXT NOT NULL, id INTEGER NOT NULL, seq INTEGER NOT NULL,
                 PRIMARY KEY (tbl, id)
             ) WITHOUT ROWID;",
        )?;
        for (t, key) in TABLES {
            tx.execute_batch(&format!(
                "INSERT INTO changes (tbl, id, seq)
                 SELECT '{t}', {key}, (SELECT COALESCE(MAX(seq), 0) FROM changes)
                        + ROW_NUMBER() OVER (ORDER BY {key}) FROM {t};"
            ))?;
            for (event, row) in [("INSERT", "NEW"), ("UPDATE", "NEW"), ("DELETE", "OLD")] {
                tx.execute_batch(&format!(
                    "DROP TRIGGER IF EXISTS {t}_{event}_change;
                     CREATE TRIGGER {t}_{event}_change AFTER {event} ON {t} BEGIN
                         INSERT INTO changes (tbl, id, seq)
                         VALUES ('{t}', {row}.{key}, (SELECT COALESCE(MAX(seq), 0) + 1 FROM changes))
                         ON CONFLICT (tbl, id) DO UPDATE SET seq = excluded.seq;
                     END;"
                ))?;
            }
        }
        // After filling: one sort instead of an insert per row.
        tx.execute_batch("CREATE UNIQUE INDEX changes_seq ON changes(seq);")?;
        let epoch: String = tx.query_row("SELECT lower(hex(randomblob(8)))", [], |r| r.get(0))?;
        set_meta(&tx, "log_epoch", &epoch)?;
        set_meta(&tx, "tracked_schema", &version)?;
        tx.commit()?;
        Ok(())
    }

    /// Up to `limit` rows changed after `after`, oldest change first.
    pub fn changes(&self, after: &Cursor, limit: usize) -> Result<Changes, IndexError> {
        let limit = limit.clamp(1, MAX_ROWS);
        // One moment of the index: a row can't change between the log and it.
        let tx = self.db.unchecked_transaction()?;
        let epoch = meta(&tx, "log_epoch")?.unwrap_or_default();
        let from_start = epoch != after.epoch;
        let mut seq = if from_start { 0 } else { after.seq };
        let log: Vec<(String, i64, i64)> = tx
            .prepare_cached(
                "SELECT tbl, id, seq FROM changes WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            )?
            .query_map(params![seq, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        if let Some(last) = log.last() {
            seq = last.2;
        }
        let mut tables = Vec::new();
        for (t, key) in TABLES {
            let ids: Vec<i64> = log.iter().filter(|c| c.0 == *t).map(|c| c.1).collect();
            if ids.is_empty() {
                continue;
            }
            let mut st = tx.prepare_cached(&format!("SELECT * FROM {t} WHERE {key} = ?1"))?;
            let columns: Vec<String> = st.column_names().iter().map(|c| c.to_string()).collect();
            let mut out = Rows {
                table: (*t).into(),
                rows: Vec::with_capacity(ids.len()),
                gone: Vec::new(),
                columns,
            };
            for id in ids {
                let n = out.columns.len();
                let row = st
                    .query_row([id], |r| {
                        (0..n).map(|i| Ok(to_json(r.get_ref(i)?))).collect()
                    })
                    .optional()?;
                match row {
                    Some(row) => out.rows.push(row),
                    None => out.gone.push(id),
                }
            }
            tables.push(out);
        }
        Ok(Changes {
            from_start,
            cursor: Cursor { epoch, seq },
            more: log.len() == limit,
            tables,
        })
    }

    /// Open (creating if needed) a copy of another index to write to.
    pub fn open_copy(path: &Path) -> Result<Self, IndexError> {
        let ix = Index::open(path)?;
        // Rows come in the order they changed, a recording's tags perhaps
        // before it; and every deletion is in the log itself.
        ix.db.pragma_update(None, "foreign_keys", false)?;
        ix.db.execute_batch(META)?;
        Ok(ix)
    }

    /// How far this copy got.
    pub fn copied(&self) -> Result<Cursor, IndexError> {
        Ok(Cursor {
            epoch: meta(&self.db, "copied_epoch")?.unwrap_or_default(),
            seq: meta(&self.db, "copied_seq")?
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
        })
    }

    /// Bring this copy up to date with `c`.
    pub fn apply(&self, c: &Changes) -> Result<Applied, IndexError> {
        let tx = self.db.unchecked_transaction()?;
        let mut out = Applied::default();
        if c.from_start {
            for (t, _) in TABLES {
                tx.execute(&format!("DELETE FROM {t}"), [])?;
            }
        }
        for rows in &c.tables {
            // Names in SQL come from the list here, never from the site.
            let Some((t, key)) = TABLES.iter().find(|(t, _)| *t == rows.table) else {
                continue;
            };
            let known: Vec<String> = tx
                .prepare(&format!("SELECT * FROM {t} LIMIT 0"))?
                .column_names()
                .iter()
                .map(|c| c.to_string())
                .collect();
            let used: Vec<(usize, &String)> = rows
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| known.contains(c))
                .collect();
            let names: Vec<&str> = used.iter().map(|(_, c)| c.as_str()).collect();
            if !names.contains(key) {
                continue;
            }
            let marks = vec!["?"; names.len()].join(", ");
            let mut put = tx.prepare(&format!(
                "INSERT OR REPLACE INTO {t} ({}) VALUES ({marks})",
                names.join(", ")
            ))?;
            let key_at = rows.columns.iter().position(|c| c == key);
            let mut newest = None;
            for row in &rows.rows {
                let null = Json::Null;
                put.execute(params_from_iter(
                    used.iter()
                        .map(|(i, _)| from_json(row.get(*i).unwrap_or(&null))),
                ))?;
                newest = newest.max(key_at.and_then(|i| row.get(i)?.as_i64()));
            }
            for id in &rows.gone {
                if *t == "transmissions" {
                    let files: Option<(String, Option<String>)> = tx
                        .query_row(
                            "SELECT wav_path, opus_path FROM transmissions WHERE id = ?1",
                            [id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    if let Some((wav, opus)) = files {
                        out.deleted.extend(opus);
                        out.deleted.push(wav);
                    }
                }
                if *t == "data" {
                    let file: Option<Option<String>> = tx
                        .query_row("SELECT file_path FROM data WHERE id = ?1", [id], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    out.deleted.extend(file.flatten().filter(|f| !f.is_empty()));
                }
                tx.execute(&format!("DELETE FROM {t} WHERE {key} = ?1"), [id])?;
            }
            match *t {
                "transmissions" => out.recording = newest,
                "packets" => out.packet = newest,
                "ft8" => out.ft8 = newest,
                _ => {}
            }
        }
        set_meta(&tx, "copied_epoch", &c.cursor.epoch)?;
        set_meta(&tx, "copied_seq", &c.cursor.seq.to_string())?;
        tx.commit()?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Query;
    use crate::index::NewRow;

    fn heard(ix: &Index, freq_hz: f64, start_ns: i64) -> i64 {
        let id = ix
            .insert(&NewRow {
                freq_hz,
                channel: Some("Repeater"),
                origin: "listed",
                mode: "nbfm",
                start_ns,
                audio_rate: 8000,
                wav_path: &format!("2026/12/23/{start_ns}.wav"),
            })
            .unwrap();
        ix.db
            .execute(
                "UPDATE transmissions SET status = 'complete', end_ns = start_ns + 1e9,
                 audio_secs = 1.5 WHERE id = ?1",
                [id],
            )
            .unwrap();
        ix.db
            .execute("INSERT INTO tones VALUES (?1, '100.0')", [id])
            .unwrap();
        id
    }

    /// Copy until there is nothing more, `limit` rows at a time, through
    /// JSON as over the wire.
    fn copy(from: &Index, to: &Index, limit: usize) -> usize {
        for n in 1.. {
            let c = from.changes(&to.copied().unwrap(), limit).unwrap();
            let c: Changes = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
            to.apply(&c).unwrap();
            if !c.more {
                return n;
            }
        }
        unreachable!()
    }

    fn all(ix: &Index) -> Vec<crate::Row> {
        let q = Query {
            limit: 1000,
            ..Default::default()
        };
        ix.search(&q).unwrap()
    }

    fn dump(ix: &Index) -> Vec<Vec<Vec<Json>>> {
        TABLES
            .iter()
            .map(|(t, key)| {
                let mut st = ix
                    .db
                    .prepare(&format!("SELECT * FROM {t} ORDER BY {key}"))
                    .unwrap();
                let n = st.column_count();
                st.query_map([], |r| (0..n).map(|i| Ok(to_json(r.get_ref(i)?))).collect())
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn a_copy_follows_the_site() {
        let dir = tempfile::tempdir().unwrap();
        let site = Index::open(&dir.path().join("site.sqlite")).unwrap();
        let hub = Index::open_copy(&dir.path().join("hub.sqlite")).unwrap();
        // Heard before there was a hub.
        let first = heard(&site, 146.52e6, 1_000_000_000);
        heard(&site, 146.94e6, 2_000_000_000);
        site.track().unwrap();
        assert!(copy(&site, &hub, 3) > 1, "in parts");
        assert_eq!(all(&site).len(), 2);
        assert_eq!(dump(&site), dump(&hub));

        // Changes, and a deletion with its tags.
        let third = heard(&site, 145.13e6, 3_000_000_000);
        site.set_starred(third, true).unwrap();
        site.db
            .execute(
                "INSERT INTO packets (time_ns, freq_hz, source, dest, path, text, raw)
                 VALUES (1, 144.39e6, 'N7ABC', 'APRS', '', 'N7ABC>APRS:hi', x'82a0ff')",
                [],
            )
            .unwrap();
        let q = "DELETE FROM transmissions WHERE id = ?1";
        site.db.execute(q, [first]).unwrap();
        // Tracking again (a restart) keeps the log.
        site.track().unwrap();
        let c = site.changes(&hub.copied().unwrap(), 100).unwrap();
        assert!(!c.from_start);
        let a = hub.apply(&c).unwrap();
        assert_eq!((a.recording, a.packet, a.ft8), (Some(third), Some(1), None));
        assert_eq!(a.deleted, ["2026/12/23/1000000000.wav"]);
        assert_eq!(dump(&site), dump(&hub));
        assert_eq!(all(&hub)[0].tone.as_deref(), Some("100.0"));

        // Nothing new.
        let c = site.changes(&hub.copied().unwrap(), 100).unwrap();
        assert!(c.tables.is_empty() && !c.more);
    }

    #[test]
    fn a_new_log_starts_the_copy_over() {
        let hub = Index::open_copy(Path::new(":memory:")).unwrap();
        for freq in [146.52e6, 146.94e6] {
            let site = Index::in_memory().unwrap();
            site.track().unwrap();
            heard(&site, freq, 1);
            copy(&site, &hub, 100);
            assert_eq!(dump(&site), dump(&hub));
        }
    }

    #[test]
    fn unknown_tables_and_columns_are_left_out() {
        let site = Index::in_memory().unwrap();
        site.track().unwrap();
        heard(&site, 146.52e6, 1);
        let mut c = site.changes(&Cursor::default(), 100).unwrap();
        for t in &mut c.tables {
            t.columns.push("from_the_future) --".into());
            t.rows.iter_mut().for_each(|r| r.push(1.into()));
        }
        c.tables.push(Rows {
            table: "sqlite_master".into(),
            columns: vec!["id".into()],
            rows: vec![vec![1.into()]],
            gone: vec![1],
        });
        let hub = Index::open_copy(Path::new(":memory:")).unwrap();
        hub.apply(&c).unwrap();
        assert_eq!(dump(&site), dump(&hub));
    }
}
