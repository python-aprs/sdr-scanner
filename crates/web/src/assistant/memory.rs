//! What the assistant remembers, in `assistant.sqlite` in the recordings
//! folder: conversations, word for word and summed up, and what it learned
//! about people.

use super::text::{Local, hide_codes, is_call};
use crate::mistral::{self, Mistral};
use rusqlite::{Connection, OptionalExtension, Row, params};
use scanner_core::clock::now_ns;
use scanner_store::migrate::{self, MigrateError, Migration, Schema, Up};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

pub const FILE: &str = "assistant.sqlite";
const KEEP_MS: i64 = 365 * 86_400_000;
/// Turned on again within this, it carries on the last conversation.
const RESUME_MS: i64 = 60 * 60_000;
/// Of a conversation's words, given to the model at once.
const RECALL: usize = 6000;
const SUM_UP: &str = include_str!("sum_up.txt");

/// The first is also what the assistant kept when it was a program of its
/// own.
static SCHEMA: Schema = Schema {
    name: "assistant's memory",
    application_id: 0x5343_4E56, // "SCNV"
    migrations: &[
        Migration {
            description: "conversations and people",
            up: Up::Sql(
                "CREATE TABLE IF NOT EXISTS conversations (
                     id INTEGER PRIMARY KEY,
                     start_ms INTEGER NOT NULL,
                     end_ms INTEGER NOT NULL,
                     calls TEXT NOT NULL,  -- ' W7ABC N7XYZ '
                     said TEXT NOT NULL,   -- JSON: [[ms, 'them' or 'you', text], ...]
                     summary TEXT          -- NULL until the chat model has written it
                 );
                 CREATE TABLE IF NOT EXISTS people (
                     call TEXT PRIMARY KEY,
                     name TEXT,
                     notes TEXT NOT NULL,
                     seen_ms INTEGER NOT NULL
                 );",
            ),
        },
        Migration {
            description: "which node a conversation was on",
            up: Up::Sql("ALTER TABLE conversations ADD COLUMN node TEXT NOT NULL DEFAULT '';"),
        },
    ],
};

/// When, `them` or `you`, and what.
pub type Said = (i64, String, String);

#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    pub id: i64,
    pub end_ms: i64,
    pub calls: Vec<String>,
    pub said: Vec<Said>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub name: Option<String>,
    pub notes: String,
}

pub struct Memory(Mutex<Connection>);

type Result<T> = rusqlite::Result<T>;

fn conversation(r: &Row) -> Result<Conversation> {
    Ok(Conversation {
        id: r.get(0)?,
        end_ms: r.get(1)?,
        calls: words(&r.get::<_, String>(2)?),
        said: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
        summary: r.get(4)?,
    })
}

const COLUMNS: &str = "SELECT id, end_ms, calls, said, summary FROM conversations";

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

fn now_ms() -> i64 {
    now_ns() / 1_000_000
}

impl Memory {
    /// Move everything into the past.
    #[cfg(test)]
    pub fn age(&self, ms: i64) {
        let sql = "UPDATE conversations SET start_ms = start_ms - ?1, end_ms = end_ms - ?1";
        self.db().execute(sql, [ms]).unwrap();
    }

    pub fn open(path: &Path) -> std::result::Result<Memory, MigrateError> {
        let m = Self::init(Connection::open(path)?)?;
        // What people said is nobody else's.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(m)
    }

    pub fn in_memory() -> Memory {
        let db = Connection::open_in_memory().map_err(MigrateError::from);
        db.and_then(Self::init).expect("a database in memory")
    }

    fn init(mut db: Connection) -> std::result::Result<Memory, MigrateError> {
        migrate::migrate(&mut db, &SCHEMA)?;
        let old = now_ms() - KEEP_MS;
        db.execute("DELETE FROM conversations WHERE end_ms < ?1", [old])?;
        db.execute("DELETE FROM people WHERE seen_ms < ?1", [old])?;
        Ok(Memory(Mutex::new(db)))
    }

    pub(super) fn db(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write the conversation so far; returns its id.
    pub fn save(&self, id: Option<i64>, node: &str, said: &[Said], calls: &[&str]) -> Result<i64> {
        let ms = |s: Option<&Said>| s.map_or(0, |s| s.0);
        let calls = format!(" {} ", calls.join(" "));
        let text = serde_json::to_string(said).unwrap_or_default();
        self.db().query_row(
            "INSERT INTO conversations (id, start_ms, end_ms, calls, said, node)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (id) DO UPDATE SET end_ms = ?3, calls = ?4, said = ?5, summary = NULL
             RETURNING id",
            params![id, ms(said.first()), ms(said.last()), calls, text, node],
            |r| r.get(0),
        )
    }

    /// The latest conversation on a node, if it is recent enough to carry on.
    pub fn last(&self, node: &str) -> Result<Option<Conversation>> {
        self.db()
            .query_row(
                &format!("{COLUMNS} WHERE node = ?1 AND end_ms > ?2 ORDER BY end_ms DESC LIMIT 1"),
                params![node, now_ms() - RESUME_MS],
                conversation,
            )
            .optional()
    }

    pub fn get(&self, id: i64) -> Result<Option<Conversation>> {
        self.db()
            .query_row(&format!("{COLUMNS} WHERE id = ?1"), [id], conversation)
            .optional()
    }

    /// Those with a call sign, or with some words in them; the latest first.
    pub fn find(
        &self,
        call: Option<&str>,
        about: Option<&str>,
        but: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Conversation>> {
        let db = self.db();
        let mut st = db.prepare_cached(&format!(
            "{COLUMNS} WHERE (?1 IS NULL OR instr(calls, ' ' || ?1 || ' '))
                AND (?2 IS NULL OR instr(lower(said || coalesce(summary, '')), lower(?2)))
                AND id IS NOT ?3 ORDER BY end_ms DESC LIMIT ?4"
        ))?;
        st.query_map(params![call, about, but, limit as i64], conversation)?
            .collect()
    }

    pub fn person(&self, call: &str) -> Result<Option<Person>> {
        self.db()
            .query_row(
                "SELECT name, notes FROM people WHERE call = ?1",
                [call],
                |r| {
                    Ok(Person {
                        name: r.get(0)?,
                        notes: r.get(1)?,
                    })
                },
            )
            .optional()
    }

    /// What to keep in mind while talking to `call`.
    pub fn about(&self, call: &str, but: Option<i64>, tz: &Local) -> Result<String> {
        let person = self.person(call)?;
        let talks = self.find(Some(call), None, but, 1)?;
        if person.is_none() && talks.is_empty() {
            return Ok(format!("{call}: nobody you remember."));
        }
        let mut text = format!("{call}: ");
        if let Some(p) = person {
            let name = p.name.unwrap_or("name unknown".into());
            text += &format!("{name}. {} ", p.notes);
        }
        if let Some(t) = talks.first() {
            text += &format!(
                "You last talked {}, conversation {}. {} It ended:\n{}",
                tz.time(t.end_ms),
                t.id,
                t.summary.as_deref().unwrap_or(""),
                t.words_up_to(600, tz)
            );
        }
        Ok(text.trim().into())
    }

    /// Have the chat model sum up the conversations that aren't yet.
    pub fn sum_up(&self, but: Option<i64>, ai: &Mistral, model: &str, station: &str, tz: &Local) {
        if let Err(e) = self.try_sum_up(but, ai, model, station, tz) {
            eprintln!("assistant: conversations not summed up: {e}");
        }
    }

    fn try_sum_up(
        &self,
        but: Option<i64>,
        ai: &Mistral,
        model: &str,
        station: &str,
        tz: &Local,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut open: Vec<Conversation> = {
            let db = self.db();
            let mut st = db.prepare(&format!(
                "{COLUMNS} WHERE summary IS NULL AND id IS NOT ?1 ORDER BY id DESC LIMIT 5"
            ))?;
            st.query_map([but], conversation)?.collect::<Result<_>>()?
        };
        open.reverse();
        for c in open {
            let mut known = serde_json::Map::new();
            for call in &c.calls {
                if let Some(p) = self.person(call)? {
                    known.insert(call.clone(), json!({ "name": p.name, "notes": p.notes }));
                }
            }
            let known = Value::Object(known);
            let m = ai.chat(&json!({
                "model": model,
                "temperature": 0.2,
                "max_tokens": 1000,
                "response_format": { "type": "json_object" },
                "messages": [
                    { "role": "system", "content": SUM_UP.replace("{station}", station) },
                    { "role": "user", "content":
                        format!("Known so far: {known}\n\n{}", c.words_up_to(20_000, tz)) },
                ],
            }))?;
            let got: Value = serde_json::from_str(&mistral::content(&m))?;
            let summary = got["summary"].as_str().ok_or("no summary in the answer")?;
            let db = self.db();
            // Unless it has gone on meanwhile.
            db.execute(
                "UPDATE conversations SET summary = ?1 WHERE id = ?2 AND end_ms = ?3",
                params![hide_codes(&start(summary, 600)), c.id, c.end_ms],
            )?;
            for p in got["people"].as_array().into_iter().flatten() {
                let call = p["callsign"].as_str().unwrap_or("").to_uppercase();
                if is_call(&call) && c.calls.contains(&call) {
                    let name = p["name"].as_str().filter(|n| !n.is_empty());
                    let notes = hide_codes(p["notes"].as_str().unwrap_or(""));
                    db.execute(
                        "INSERT OR REPLACE INTO people VALUES (?1, ?2, ?3, ?4)",
                        params![
                            call,
                            name.map(|n| start(n, 40)),
                            start(&notes, 400),
                            c.end_ms
                        ],
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn start(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl Conversation {
    pub fn words(&self, tz: &Local) -> String {
        self.words_up_to(RECALL, tz)
    }

    /// Word for word; the end of a long one.
    fn words_up_to(&self, limit: usize, tz: &Local) -> String {
        let lines: Vec<String> = self
            .said
            .iter()
            .map(|(ms, who, text)| {
                let who = if who == "you" { "You" } else { "They" };
                format!("{} {who}: {text}", tz.time(*ms))
            })
            .collect();
        let text = lines.join("\n");
        match text.char_indices().rev().nth(limit) {
            Some((i, c)) => format!("...{}", &text[i + c.len_utf8()..]),
            None => text,
        }
    }
}
