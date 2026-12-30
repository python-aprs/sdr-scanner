//! The channel list in the settings database: what each frequency is, who
//! changed it and when, and what people have said about it.
//!
//! The config file fills it once per band profile ([`Settings::load_channels`]);
//! from then on the database is the list, and files are for moving it.
//! Lockouts and priorities set with one click stay apart from it, as
//! [`crate::settings::Override`]s.

use crate::settings::{Settings, SettingsError};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use scanner_core::channels::{Change, Entry, Lists};
use serde::Serialize;

/// An entry of the channel list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Listed {
    pub id: i64,
    pub entry: Entry,
    pub updated_ns: i64,
    pub updated_by: String,
}

/// A change made to the list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Logged {
    pub id: i64,
    #[serde(flatten)]
    pub change: Change,
    pub at_ns: i64,
    pub by: String,
}

/// Something said about a frequency.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comment {
    pub id: i64,
    pub freq_hz: i64,
    pub text: String,
    pub at_ns: i64,
    pub by: String,
}

fn json(e: &Entry) -> String {
    serde_json::to_string(e).expect("entries are plain data")
}

/// An entry as stored. One a newer scanner wrote with settings this one
/// doesn't know is left out, not lost.
fn read(profile: &str, id: i64, text: &str) -> Option<Entry> {
    serde_json::from_str(text)
        .inspect_err(|e| eprintln!("channel list {profile}: entry {id} can't be read: {e}"))
        .ok()
}

fn find(db: &Connection, profile: &str, e: &Entry) -> rusqlite::Result<Option<(i64, String)>> {
    db.query_row(
        "SELECT id, entry FROM channel_entries WHERE profile = ?1 AND kind = ?2 AND freq_hz = ?3",
        params![profile, e.kind(), e.freq_hz()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

impl Settings {
    /// Fill the list for `profile` from its config file, unless that has
    /// been done. Returns `None` if it had, else what was left out: a second
    /// entry of a kind on one frequency.
    pub fn load_channels(
        &self,
        profile: &str,
        file: Lists,
        now_ns: i64,
    ) -> Result<Option<Vec<String>>, SettingsError> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let new = tx.execute(
            "INSERT OR IGNORE INTO channel_profiles (profile, loaded_ns) VALUES (?1, ?2)",
            params![profile, now_ns],
        )?;
        if new == 0 {
            return Ok(None);
        }
        let mut left_out = Vec::new();
        for e in file.into_entries() {
            let added = tx.execute(
                "INSERT OR IGNORE INTO channel_entries
                     (profile, kind, freq_hz, entry, updated_ns, updated_by)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'config file')",
                params![profile, e.kind(), e.freq_hz(), json(&e), now_ns],
            )?;
            if added == 0 {
                left_out.push(e.title());
            }
        }
        tx.commit()?;
        Ok(Some(left_out))
    }

    /// The profiles with a list here.
    pub fn channel_profiles(&self) -> Result<Vec<String>, SettingsError> {
        let db = self.db();
        let mut st = db.prepare("SELECT profile FROM channel_profiles ORDER BY profile")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The list, by frequency.
    pub fn channels(&self, profile: &str) -> Result<Vec<Listed>, SettingsError> {
        let db = self.db();
        let mut st = db.prepare(
            "SELECT id, entry, updated_ns, updated_by FROM channel_entries
             WHERE profile = ?1 ORDER BY freq_hz, id",
        )?;
        let rows = st
            .query_map([profile], |r| {
                let (id, text): (i64, String) = (r.get(0)?, r.get(1)?);
                Ok(read(profile, id, &text).map(|entry| (id, entry, r.get(2), r.get(3))))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .flatten()
            .map(|(id, entry, at, by)| {
                Ok(Listed {
                    id,
                    entry,
                    updated_ns: at?,
                    updated_by: by?,
                })
            })
            .collect()
    }

    /// Make `changes`, all or none, and log them. Each `before` must be what
    /// the list has now ([`SettingsError::Conflict`] otherwise).
    pub fn change_channels(
        &self,
        profile: &str,
        changes: &[Change],
        now_ns: i64,
        by: &str,
    ) -> Result<(), SettingsError> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Out first, so that two entries can trade places.
        let mut ids = Vec::new();
        for c in changes {
            let Some(b) = &c.before else {
                ids.push(None);
                continue;
            };
            let id = find(&tx, profile, b)?
                .filter(|(id, text)| read(profile, *id, text).is_some_and(|e| e.same(b)))
                .map(|(id, _)| id)
                .ok_or_else(|| SettingsError::Conflict(b.title()))?;
            tx.execute("DELETE FROM channel_entries WHERE id = ?1", [id])?;
            ids.push(Some(id));
        }
        for (c, id) in changes.iter().zip(ids) {
            if let Some(a) = &c.after {
                if find(&tx, profile, a)?.is_some() {
                    return Err(SettingsError::Conflict(a.title()));
                }
                tx.execute(
                    "INSERT INTO channel_entries
                         (id, profile, kind, freq_hz, entry, updated_ns, updated_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![id, profile, a.kind(), a.freq_hz(), json(a), now_ns, by],
                )?;
            }
            let (Some(at), Some(was)) = (
                c.after.as_ref().or(c.before.as_ref()),
                c.before.as_ref().or(c.after.as_ref()),
            ) else {
                continue;
            };
            tx.execute(
                "INSERT INTO channel_log (profile, freq_hz, was_hz, before, after, at_ns, by)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    profile,
                    at.freq_hz(),
                    was.freq_hz(),
                    c.before.as_ref().map(json),
                    c.after.as_ref().map(json),
                    now_ns,
                    by
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Changes to the list, newest first: all, or those at `freqs`; only
    /// those before the change `before`, if given.
    pub fn channel_log(
        &self,
        profile: &str,
        freqs: &[i64],
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Logged>, SettingsError> {
        let db = self.db();
        // Numbers only, so they can go into the statement.
        let list = freqs.iter().map(i64::to_string).collect::<Vec<_>>();
        let at = match list.join(",") {
            l if l.is_empty() => String::new(),
            l => format!("AND (freq_hz IN ({l}) OR was_hz IN ({l}))"),
        };
        let mut st = db.prepare(&format!(
            "SELECT id, before, after, at_ns, by FROM channel_log
             WHERE profile = ?1 AND id < ?2 {at} ORDER BY id DESC LIMIT ?3"
        ))?;
        let rows = st
            .query_map(
                params![profile, before.unwrap_or(i64::MAX), limit as i64],
                |r| {
                    let id = r.get(0)?;
                    let entry = |t: Option<String>| t.and_then(|t| read(profile, id, &t));
                    Ok(Logged {
                        id,
                        change: Change {
                            before: entry(r.get(1)?),
                            after: entry(r.get(2)?),
                        },
                        at_ns: r.get(3)?,
                        by: r.get(4)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// One change from the log.
    pub fn channel_change(&self, profile: &str, id: i64) -> Result<Option<Logged>, SettingsError> {
        let found = self.channel_log(profile, &[], id.checked_add(1), 1)?;
        Ok(found.into_iter().find(|l| l.id == id))
    }

    /// What was said about `freqs`, oldest first.
    pub fn comments(&self, freqs: &[i64]) -> Result<Vec<Comment>, SettingsError> {
        let db = self.db();
        let list = freqs.iter().map(i64::to_string).collect::<Vec<_>>();
        let mut st = db.prepare(&format!(
            "SELECT id, freq_hz, text, at_ns, by FROM channel_comments
             WHERE freq_hz IN ({}) ORDER BY id",
            list.join(",")
        ))?;
        let rows = st
            .query_map([], comment)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// How many comments each frequency has.
    pub fn comment_counts(&self) -> Result<Vec<(i64, i64)>, SettingsError> {
        let db = self.db();
        let mut st = db.prepare("SELECT freq_hz, count(*) FROM channel_comments GROUP BY 1")?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn add_comment(
        &self,
        freq_hz: i64,
        text: &str,
        now_ns: i64,
        by: &str,
    ) -> Result<Comment, SettingsError> {
        let db = self.db();
        db.execute(
            "INSERT INTO channel_comments (freq_hz, text, at_ns, by) VALUES (?1, ?2, ?3, ?4)",
            params![freq_hz, text, now_ns, by],
        )?;
        Ok(Comment {
            id: db.last_insert_rowid(),
            freq_hz,
            text: text.into(),
            at_ns: now_ns,
            by: by.into(),
        })
    }

    pub fn comment(&self, id: i64) -> Result<Option<Comment>, SettingsError> {
        Ok(self
            .db()
            .query_row(
                "SELECT id, freq_hz, text, at_ns, by FROM channel_comments WHERE id = ?1",
                [id],
                comment,
            )
            .optional()?)
    }

    pub fn delete_comment(&self, id: i64) -> Result<bool, SettingsError> {
        Ok(self
            .db()
            .execute("DELETE FROM channel_comments WHERE id = ?1", [id])?
            > 0)
    }
}

fn comment(r: &rusqlite::Row) -> rusqlite::Result<Comment> {
    Ok(Comment {
        id: r.get(0)?,
        freq_hz: r.get(1)?,
        text: r.get(2)?,
        at_ns: r.get(3)?,
        by: r.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use scanner_core::config::ConfigFile;

    fn file() -> Lists {
        let text = r#"
[[profiles.p.channels]]
freq = "146.52 MHz"
name = "Calling"
[[profiles.p.channels]]
freq = "146.52 MHz"
name = "Twice"
[[profiles.p.repeaters]]
name = "W7XYZ"
output = "146.84 MHz"
offset = "-600 kHz"
"#;
        ConfigFile::parse(text).unwrap().lists("p").unwrap()
    }

    fn channel(freq: &str, name: &str) -> Entry {
        serde_json::from_value(serde_json::json!({"kind": "channel", "freq": freq, "name": name}))
            .unwrap()
    }

    fn change(before: Option<&Entry>, after: Option<&Entry>) -> Change {
        Change {
            before: before.cloned(),
            after: after.cloned(),
        }
    }

    #[test]
    fn the_file_fills_the_list_once() {
        let s = Settings::in_memory().unwrap();
        let left_out = s.load_channels("p", file(), 1).unwrap().unwrap();
        assert_eq!(left_out, ["146.5200 MHz Twice"]);
        let all = s.channels("p").unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].updated_by, "config file");
        let gone = change(Some(&all[0].entry), None);
        s.change_channels("p", &[gone], 2, "masen").unwrap();
        // A restart doesn't bring back what was removed.
        assert_eq!(s.load_channels("p", file(), 3).unwrap(), None);
        assert_eq!(s.channels("p").unwrap().len(), 1);
        // Another band has a list of its own.
        assert!(s.channels("q").unwrap().is_empty());
        assert!(s.load_channels("q", file(), 3).unwrap().is_some());
        assert_eq!(s.channel_profiles().unwrap(), ["p", "q"]);
    }

    #[test]
    fn changes_are_logged_and_refuse_to_undo_someone_elses() {
        let s = Settings::in_memory().unwrap();
        s.load_channels("p", file(), 1).unwrap();
        let old = s.channels("p").unwrap().remove(0);
        let new = channel("146.52 MHz", "National simplex");
        let moved = channel("146.58 MHz", "National simplex");
        s.change_channels("p", &[change(Some(&old.entry), Some(&new))], 2, "masen")
            .unwrap();
        // Rick still had the old one on the screen.
        let e = s
            .change_channels("p", &[change(Some(&old.entry), Some(&moved))], 3, "rick")
            .unwrap_err();
        assert!(matches!(e, SettingsError::Conflict(_)));
        // All or none: the first of these would have been fine.
        let taken = channel("146.52 MHz", "Me too");
        let add = [
            change(None, Some(&channel("147.42 MHz", "Net"))),
            change(None, Some(&taken)),
        ];
        assert!(s.change_channels("p", &add, 3, "rick").is_err());
        assert_eq!(s.channels("p").unwrap().len(), 2);
        s.change_channels("p", &[change(Some(&new), Some(&moved))], 4, "rick")
            .unwrap();
        let now = &s.channels("p").unwrap()[0];
        assert_eq!((now.id, &now.entry), (old.id, &moved), "the same entry");

        // The move shows at both frequencies.
        let log = |f: &[i64]| s.channel_log("p", f, None, 10).unwrap();
        assert_eq!(log(&[]).len(), 2);
        assert_eq!(log(&[146_520_000]).len(), 2);
        assert_eq!(log(&[146_580_000]).len(), 1);
        let last = log(&[]).remove(0);
        assert_eq!((last.by.as_str(), last.at_ns), ("rick", 4));
        assert_eq!(last.change, change(Some(&new), Some(&moved)));
        assert_eq!(s.channel_change("p", last.id).unwrap(), Some(last.clone()));
        assert_eq!(s.channel_change("q", last.id).unwrap(), None);
        assert_eq!(s.channel_change("p", 99).unwrap(), None);
        assert_eq!(s.channel_log("p", &[], Some(last.id), 10).unwrap().len(), 1);
    }

    #[test]
    fn comments_stay_with_the_frequency() {
        let s = Settings::in_memory().unwrap();
        let a = s.add_comment(146_520_000, "Busy", 1, "masen").unwrap();
        s.add_comment(147_420_000, "Net on Monday", 2, "rick")
            .unwrap();
        assert_eq!(
            s.comments(&[146_520_000]).unwrap(),
            std::slice::from_ref(&a)
        );
        assert_eq!(s.comments(&[]).unwrap(), []);
        assert_eq!(s.comment(a.id).unwrap(), Some(a.clone()));
        assert_eq!(
            s.comment_counts().unwrap(),
            [(146_520_000, 1), (147_420_000, 1)]
        );
        assert!(s.delete_comment(a.id).unwrap() && !s.delete_comment(a.id).unwrap());
    }
}
