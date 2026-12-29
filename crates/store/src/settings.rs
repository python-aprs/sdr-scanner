//! Settings changed while the scanner runs (from the web UI or API), kept in
//! `settings.sqlite` next to the recordings so they survive a restart. For
//! now: the channel list ([`crate::channels`]), per-frequency lockout and
//! priority overrides on top of it, the bytes the web interface sent each
//! month, and the known nets.

use crate::migrate::{self, MigrateError, Migration, Schema, Up};
use crate::nets::Schedule;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("settings database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Schema(#[from] MigrateError),
    #[error("someone else has changed {0} since")]
    Conflict(String),
}

/// The settings database's migrations; see [`crate::migrate`] for the rules.
pub static SCHEMA: Schema = Schema {
    name: "settings database",
    application_id: 0x5343_4E53, // "SCNS"
    migrations: &[
        Migration {
            description: "channel_overrides table",
            up: Up::Sql(
                "CREATE TABLE channel_overrides (
                freq_hz    INTEGER PRIMARY KEY,
                locked_out INTEGER,
                priority   INTEGER,
                updated_ns INTEGER NOT NULL,
                updated_by TEXT    NOT NULL
            );",
            ),
        },
        Migration {
            description: "egress table",
            up: Up::Sql(
                "CREATE TABLE egress (
                month TEXT    NOT NULL,
                role  TEXT    NOT NULL,
                bytes INTEGER NOT NULL,
                PRIMARY KEY (month, role)
            );",
            ),
        },
        Migration {
            description: "nets table",
            up: Up::Sql(
                "CREATE TABLE nets (
                id              INTEGER PRIMARY KEY,
                name            TEXT    NOT NULL,
                is_net          INTEGER NOT NULL,
                days            INTEGER NOT NULL,
                start_min       INTEGER NOT NULL,
                minutes         INTEGER NOT NULL,
                freqs           TEXT    NOT NULL,
                talkgroup       INTEGER,
                auto_transcribe INTEGER NOT NULL DEFAULT 0,
                note            TEXT    NOT NULL DEFAULT '',
                updated_ns      INTEGER NOT NULL,
                updated_by      TEXT    NOT NULL
            );",
            ),
        },
        Migration {
            description: "channel list, its history and comments",
            // `entry`, `before` and `after` are a `scanner_core::channels`
            // entry as JSON, so a new setting needs no new column.
            up: Up::Sql(
                "CREATE TABLE channel_profiles (
                profile   TEXT PRIMARY KEY,
                loaded_ns INTEGER NOT NULL
            );
            CREATE TABLE channel_entries (
                id         INTEGER PRIMARY KEY,
                profile    TEXT    NOT NULL,
                kind       TEXT    NOT NULL,
                freq_hz    INTEGER NOT NULL,
                entry      TEXT    NOT NULL,
                updated_ns INTEGER NOT NULL,
                updated_by TEXT    NOT NULL,
                UNIQUE (profile, kind, freq_hz)
            );
            CREATE TABLE channel_log (
                id      INTEGER PRIMARY KEY,
                profile TEXT    NOT NULL,
                freq_hz INTEGER NOT NULL,
                was_hz  INTEGER NOT NULL,
                before  TEXT,
                after   TEXT,
                at_ns   INTEGER NOT NULL,
                by      TEXT    NOT NULL
            );
            CREATE TABLE channel_comments (
                id      INTEGER PRIMARY KEY,
                freq_hz INTEGER NOT NULL,
                text    TEXT    NOT NULL,
                at_ns   INTEGER NOT NULL,
                by      TEXT    NOT NULL
            );
            CREATE INDEX channel_comments_freq ON channel_comments(freq_hz);",
            ),
        },
    ],
};

/// Bytes sent to one role in one month (`YYYY-MM`, UTC).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct EgressMonth {
    pub month: String,
    pub role: String,
    pub bytes: u64,
}

/// A lockout or priority setting for one frequency. `None` leaves the channel
/// list's value in force.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Override {
    pub freq_hz: i64,
    pub locked_out: Option<bool>,
    pub priority: Option<bool>,
    pub updated_ns: i64,
    pub updated_by: String,
}

/// A net someone has written down, or a regular conversation they've said
/// isn't one (so it isn't suggested again).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Net {
    pub id: i64,
    #[serde(flatten)]
    pub info: NetInfo,
    pub updated_ns: i64,
    pub updated_by: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NetInfo {
    pub name: String,
    /// False: looked at, and not a net.
    #[serde(default = "yes")]
    pub is_net: bool,
    #[serde(flatten)]
    pub when: Schedule,
    /// Transcribe its recordings as they come in.
    #[serde(default)]
    pub auto_transcribe: bool,
    #[serde(default)]
    pub note: String,
}

fn yes() -> bool {
    true
}

impl NetInfo {
    /// Why this can't be saved, if it can't.
    pub fn check(&self) -> Result<(), &'static str> {
        let w = &self.when;
        if self.is_net && self.name.trim().is_empty() {
            Err("the net needs a name")
        } else if self.name.chars().count() > 80 || self.note.chars().count() > 500 {
            Err("a name can have 80 characters and a note 500")
        } else if w.days == 0 || w.days > 127 {
            Err("pick at least one weekday")
        } else if w.start_min >= 1440 {
            Err("the start is a time of day, in minutes after midnight")
        } else if !(5..=360).contains(&w.minutes) {
            Err("the length is 5 minutes to 6 hours")
        } else if w.freqs.is_empty() || w.freqs.len() > 12 {
            Err("give 1 to 12 frequencies")
        } else if w
            .freqs
            .iter()
            .any(|f| !(100_000..=6_000_000_000).contains(f))
        {
            Err("frequencies are in Hz")
        } else {
            Ok(())
        }
    }
}

pub struct Settings {
    db: Mutex<Connection>,
}

impl Settings {
    pub fn open(path: &Path) -> Result<Self, SettingsError> {
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self, SettingsError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut db: Connection) -> Result<Self, SettingsError> {
        db.pragma_update(None, "journal_mode", "WAL")?;
        migrate::migrate(&mut db, &SCHEMA)?;
        Ok(Settings { db: Mutex::new(db) })
    }

    pub(crate) fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn overrides(&self) -> Result<Vec<Override>, SettingsError> {
        let db = self.db();
        let mut st = db.prepare(
            "SELECT freq_hz, locked_out, priority, updated_ns, updated_by
             FROM channel_overrides ORDER BY freq_hz",
        )?;
        let rows = st
            .query_map([], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get(&self, freq_hz: i64) -> Result<Option<Override>, SettingsError> {
        Ok(self
            .db()
            .query_row(
                "SELECT freq_hz, locked_out, priority, updated_ns, updated_by
                 FROM channel_overrides WHERE freq_hz = ?1",
                [freq_hz],
                row,
            )
            .optional()?)
    }

    /// Set the given fields (others keep their override, if any).
    pub fn set(
        &self,
        freq_hz: i64,
        locked_out: Option<bool>,
        priority: Option<bool>,
        now_ns: i64,
        by: &str,
    ) -> Result<Override, SettingsError> {
        self.db().execute(
            "INSERT INTO channel_overrides (freq_hz, locked_out, priority, updated_ns, updated_by)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (freq_hz) DO UPDATE SET
                locked_out = COALESCE(?2, locked_out),
                priority   = COALESCE(?3, priority),
                updated_ns = ?4,
                updated_by = ?5",
            params![freq_hz, locked_out, priority, now_ns, by],
        )?;
        Ok(self.get(freq_hz)?.expect("just written"))
    }

    /// Add to a month's egress count.
    pub fn add_egress(&self, month: &str, role: &str, bytes: u64) -> Result<(), SettingsError> {
        self.db().execute(
            "INSERT INTO egress (month, role, bytes) VALUES (?1, ?2, ?3)
             ON CONFLICT (month, role) DO UPDATE SET bytes = bytes + ?3",
            params![month, role, bytes as i64],
        )?;
        Ok(())
    }

    /// Egress of the latest `months` months, newest first.
    pub fn egress(&self, months: usize) -> Result<Vec<EgressMonth>, SettingsError> {
        let db = self.db();
        let mut st = db.prepare(
            "SELECT month, role, bytes FROM egress
             WHERE month IN (SELECT DISTINCT month FROM egress ORDER BY month DESC LIMIT ?1)
             ORDER BY month DESC, role",
        )?;
        let rows = st
            .query_map([months as i64], |r| {
                Ok(EgressMonth {
                    month: r.get(0)?,
                    role: r.get(1)?,
                    bytes: r.get::<_, i64>(2)?.max(0) as u64,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The nets, oldest entry first.
    pub fn nets(&self) -> Result<Vec<Net>, SettingsError> {
        let db = self.db();
        let mut st = db.prepare(
            "SELECT id, name, is_net, days, start_min, minutes, freqs, talkgroup,
                    auto_transcribe, note, updated_ns, updated_by FROM nets ORDER BY id",
        )?;
        let rows = st
            .query_map([], |r| {
                let freqs: String = r.get(6)?;
                Ok(Net {
                    id: r.get(0)?,
                    info: NetInfo {
                        name: r.get(1)?,
                        is_net: r.get(2)?,
                        when: Schedule {
                            days: r.get(3)?,
                            start_min: r.get(4)?,
                            minutes: r.get(5)?,
                            freqs: freqs.split(',').filter_map(|f| f.parse().ok()).collect(),
                            talkgroup: r.get(7)?,
                        },
                        auto_transcribe: r.get(8)?,
                        note: r.get(9)?,
                    },
                    updated_ns: r.get(10)?,
                    updated_by: r.get(11)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Save a net: a new one, or over `id`. Returns its id, or `None` when
    /// there is no net `id`.
    pub fn save_net(
        &self,
        id: Option<i64>,
        n: &NetInfo,
        now_ns: i64,
        by: &str,
    ) -> Result<Option<i64>, SettingsError> {
        let db = self.db();
        let freqs: Vec<String> = n.when.freqs.iter().map(i64::to_string).collect();
        let vals = params![
            id,
            n.name.trim(),
            n.is_net,
            n.when.days,
            n.when.start_min,
            n.when.minutes,
            freqs.join(","),
            n.when.talkgroup,
            n.auto_transcribe,
            n.note.trim(),
            now_ns,
            by
        ];
        if id.is_some() {
            let hit = db.execute(
                "UPDATE nets SET name = ?2, is_net = ?3, days = ?4, start_min = ?5, minutes = ?6,
                        freqs = ?7, talkgroup = ?8, auto_transcribe = ?9, note = ?10,
                        updated_ns = ?11, updated_by = ?12 WHERE id = ?1",
                vals,
            )?;
            return Ok(id.filter(|_| hit > 0));
        }
        db.execute(
            "INSERT INTO nets (id, name, is_net, days, start_min, minutes, freqs, talkgroup,
                    auto_transcribe, note, updated_ns, updated_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            vals,
        )?;
        Ok(Some(db.last_insert_rowid()))
    }

    /// Forget a net. False if there was none.
    pub fn delete_net(&self, id: i64) -> Result<bool, SettingsError> {
        Ok(self.db().execute("DELETE FROM nets WHERE id = ?1", [id])? > 0)
    }

    /// Back to the channel list for this frequency. False if there was no
    /// override.
    pub fn clear(&self, freq_hz: i64) -> Result<bool, SettingsError> {
        Ok(self.db().execute(
            "DELETE FROM channel_overrides WHERE freq_hz = ?1",
            [freq_hz],
        )? > 0)
    }
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Override> {
    Ok(Override {
        freq_hz: r.get(0)?,
        locked_out: r.get(1)?,
        priority: r.get(2)?,
        updated_ns: r.get(3)?,
        updated_by: r.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_merge_and_clear() {
        let s = Settings::in_memory().unwrap();
        assert!(s.overrides().unwrap().is_empty());
        let o = s.set(146_520_000, Some(true), None, 1, "masen").unwrap();
        assert_eq!((o.locked_out, o.priority), (Some(true), None));
        // Setting priority keeps the lockout.
        let o = s.set(146_520_000, None, Some(true), 2, "token:ci").unwrap();
        assert_eq!((o.locked_out, o.priority), (Some(true), Some(true)));
        assert_eq!(o.updated_by, "token:ci");
        s.set(145_212_500, Some(true), None, 3, "masen").unwrap();
        let all = s.overrides().unwrap();
        assert_eq!(
            all.iter().map(|o| o.freq_hz).collect::<Vec<_>>(),
            vec![145_212_500, 146_520_000]
        );
        assert!(s.clear(146_520_000).unwrap());
        assert!(!s.clear(146_520_000).unwrap());
        assert_eq!(s.overrides().unwrap().len(), 1);
    }

    #[test]
    fn egress_accumulates_per_month_and_role() {
        let s = Settings::in_memory().unwrap();
        s.add_egress("2026-10", "anonymous", 5).unwrap();
        s.add_egress("2026-11", "anonymous", 100).unwrap();
        s.add_egress("2026-11", "anonymous", 20).unwrap();
        s.add_egress("2026-11", "admin", 7).unwrap();
        let e = s.egress(1).unwrap();
        assert_eq!(
            e.iter()
                .map(|e| (e.month.as_str(), e.role.as_str(), e.bytes))
                .collect::<Vec<_>>(),
            vec![("2026-11", "admin", 7), ("2026-11", "anonymous", 120)]
        );
        assert_eq!(s.egress(12).unwrap().len(), 3);
    }

    #[test]
    fn nets_are_saved_changed_and_forgotten() {
        let s = Settings::in_memory().unwrap();
        let mut n = NetInfo {
            name: " ACS ".into(),
            is_net: true,
            when: Schedule {
                days: 1,
                start_min: 1200,
                minutes: 30,
                freqs: vec![147_260_000, 147_860_000],
                talkgroup: None,
            },
            auto_transcribe: false,
            note: String::new(),
        };
        let id = s.save_net(None, &n, 5, "masen").unwrap().unwrap();
        n.name = "ACS".into();
        assert_eq!(s.nets().unwrap()[0].info, n);
        n.auto_transcribe = true;
        n.when.talkgroup = Some(3);
        assert_eq!(s.save_net(Some(id), &n, 6, "rick").unwrap(), Some(id));
        assert_eq!(s.save_net(Some(99), &n, 6, "rick").unwrap(), None);
        let all = s.nets().unwrap();
        assert_eq!((all.len(), all[0].updated_by.as_str()), (1, "rick"));
        assert_eq!(all[0].info, n);
        assert!(s.delete_net(id).unwrap() && !s.delete_net(id).unwrap());

        assert!(n.check().is_ok());
        for bad in [
            NetInfo {
                name: " ".into(),
                ..n.clone()
            },
            NetInfo {
                when: Schedule {
                    days: 0,
                    ..n.when.clone()
                },
                ..n.clone()
            },
            NetInfo {
                when: Schedule {
                    start_min: 1440,
                    ..n.when.clone()
                },
                ..n.clone()
            },
            NetInfo {
                when: Schedule {
                    freqs: vec![146],
                    ..n.when.clone()
                },
                ..n.clone()
            },
        ] {
            assert!(bad.check().is_err());
        }
    }

    #[test]
    fn schema_snapshot() {
        let s = Settings::in_memory().unwrap();
        assert_eq!(
            migrate::schema_sql(&s.db()).unwrap(),
            include_str!("../schema/settings.sql")
        );
    }
}
