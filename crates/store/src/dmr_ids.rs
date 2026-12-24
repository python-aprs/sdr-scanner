//! Names for DMR ids: radio ids to callsigns (radioid.net's user list) and
//! talkgroup numbers to names (PNWDigital's list and BrandMeister's). Kept
//! in `dmr_ids.sqlite` next to the recordings and refreshed from files
//! downloaded now and then (`scanner dmr-ids import`, see
//! `tools/dmr-ids/refresh.sh`), so looking a call up never waits on the
//! network. The web API adds the names to the DMR recordings it lists.
//!
//! Talkgroup numbers mean different things on different networks; where
//! both lists name one, PNWDigital's name wins, since that's the network the
//! local repeaters are on.

use crate::migrate::{self, MigrateError, Migration, Schema, Up};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;

/// The database's file name in the recordings folder.
pub const FILE: &str = "dmr_ids.sqlite";

#[derive(Debug, thiserror::Error)]
pub enum DmrIdsError {
    #[error("DMR id database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Schema(#[from] MigrateError),
    #[error("reading {0}: {1}")]
    Read(&'static str, std::io::Error),
    #[error("{0}: {1}")]
    Format(&'static str, String),
}

/// The DMR id database's migrations; see [`crate::migrate`] for the rules.
pub static SCHEMA: Schema = Schema {
    name: "DMR id database",
    application_id: 0x5343_4E44, // "SCND"
    migrations: &[Migration {
        description: "users, talkgroups and sources tables",
        up: Up::Sql(
            "CREATE TABLE users (
                id       INTEGER PRIMARY KEY,
                callsign TEXT    NOT NULL,
                name     TEXT,
                city     TEXT,
                state    TEXT,
                country  TEXT
             );
             CREATE INDEX users_callsign ON users(callsign COLLATE NOCASE);
             CREATE TABLE talkgroups (
                source TEXT    NOT NULL,
                id     INTEGER NOT NULL,
                name   TEXT    NOT NULL,
                PRIMARY KEY (id, source)
             );
             CREATE TABLE sources (
                name       TEXT    PRIMARY KEY,
                rows       INTEGER NOT NULL,
                updated_ns INTEGER NOT NULL
             );",
        ),
    }],
};

/// Where a list came from. The order is the talkgroup preference: the first
/// list naming a talkgroup wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// radioid.net's `user.csv`: radio ids to callsigns.
    RadioId,
    /// PNWDigital's talkgroup CSV (`Name TS,number` lines, no header).
    Pnw,
    /// BrandMeister's talkgroup list (`{"91": "World-wide", ...}`, as
    /// `api.brandmeister.network/v2/talkgroup` serves it).
    BrandMeister,
}

impl Source {
    pub fn key(self) -> &'static str {
        match self {
            Source::RadioId => "radioid",
            Source::Pnw => "pnw",
            Source::BrandMeister => "brandmeister",
        }
    }
}

/// A radio id's registration.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct User {
    pub id: u32,
    pub callsign: String,
    /// First and last name as registered.
    pub name: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
}

/// A talkgroup's name, and which list it came from (`pnw`,
/// `brandmeister`).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Talkgroup {
    pub id: u32,
    pub name: String,
    pub source: &'static str,
}

/// When a list was last imported and how many rows it had.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SourceInfo {
    pub name: String,
    pub rows: i64,
    pub updated_ns: i64,
}

pub struct DmrIds {
    db: Connection,
}

/// Talkgroup sources in order of preference.
const TG_PREFERENCE: &str = "CASE source WHEN 'pnw' THEN 0 ELSE 1 END";

impl DmrIds {
    /// Open for writing (an import), creating or migrating the file.
    pub fn open(path: &Path) -> Result<Self, DmrIdsError> {
        Self::init(Connection::open(path)?)
    }

    /// Open for lookups. Fails if the file is missing or from another
    /// version: the web API then just leaves the names out.
    pub fn open_reader(path: &Path) -> Result<Self, DmrIdsError> {
        Ok(DmrIds {
            db: migrate::open_current(path, &SCHEMA)?,
        })
    }

    pub fn in_memory() -> Result<Self, DmrIdsError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut db: Connection) -> Result<Self, DmrIdsError> {
        db.pragma_update(None, "journal_mode", "WAL")?;
        migrate::migrate(&mut db, &SCHEMA)?;
        Ok(DmrIds { db })
    }

    /// Replace one list with what `input` holds, in one transaction: readers
    /// see the old list or the new one, never half. Returns the rows kept.
    /// A list with no rows is refused, so a failed download can't wipe the
    /// last good one.
    pub fn import(
        &mut self,
        source: Source,
        input: impl BufRead,
        now_ns: i64,
    ) -> Result<usize, DmrIdsError> {
        let tx = self.db.transaction()?;
        let n = match source {
            Source::RadioId => {
                let users = parse_radioid(input)?;
                tx.execute("DELETE FROM users", [])?;
                let mut st = tx.prepare(
                    "INSERT OR REPLACE INTO users (id, callsign, name, city, state, country)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for u in &users {
                    st.execute(params![
                        u.id, u.callsign, u.name, u.city, u.state, u.country
                    ])?;
                }
                users.len()
            }
            Source::Pnw | Source::BrandMeister => {
                let tgs = if source == Source::Pnw {
                    parse_pnw(input)?
                } else {
                    parse_brandmeister(input)?
                };
                tx.execute("DELETE FROM talkgroups WHERE source = ?1", [source.key()])?;
                let mut st = tx.prepare(
                    "INSERT OR REPLACE INTO talkgroups (source, id, name) VALUES (?1, ?2, ?3)",
                )?;
                for (id, name) in &tgs {
                    st.execute(params![source.key(), id, name])?;
                }
                tgs.len()
            }
        };
        tx.execute(
            "INSERT OR REPLACE INTO sources (name, rows, updated_ns) VALUES (?1, ?2, ?3)",
            params![source.key(), n as i64, now_ns],
        )?;
        tx.commit()?;
        Ok(n)
    }

    pub fn sources(&self) -> Result<Vec<SourceInfo>, DmrIdsError> {
        let mut st = self
            .db
            .prepare("SELECT name, rows, updated_ns FROM sources ORDER BY name")?;
        let rows = st
            .query_map([], |r| {
                Ok(SourceInfo {
                    name: r.get(0)?,
                    rows: r.get(1)?,
                    updated_ns: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn user(&self, id: u32) -> Result<Option<User>, DmrIdsError> {
        Ok(self
            .db
            .query_row(
                "SELECT id, callsign, name, city, state, country FROM users WHERE id = ?1",
                [id],
                user_row,
            )
            .optional()?)
    }

    pub fn talkgroup(&self, id: u32) -> Result<Option<Talkgroup>, DmrIdsError> {
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT id, name, source FROM talkgroups WHERE id = ?1
                     ORDER BY {TG_PREFERENCE} LIMIT 1"
                ),
                [id],
                tg_row,
            )
            .optional()?)
    }

    /// The registrations of these ids (ids nobody registered are left out).
    pub fn users(&self, ids: &[u32]) -> Result<HashMap<u32, User>, DmrIdsError> {
        let mut out = HashMap::new();
        let mut st = self.db.prepare_cached(
            "SELECT id, callsign, name, city, state, country FROM users WHERE id = ?1",
        )?;
        for &id in ids {
            if out.contains_key(&id) {
                continue;
            }
            if let Some(u) = st.query_row([id], user_row).optional()? {
                out.insert(id, u);
            }
        }
        Ok(out)
    }

    /// The names of these talkgroups, PNWDigital's first.
    pub fn talkgroups(&self, ids: &[u32]) -> Result<HashMap<u32, Talkgroup>, DmrIdsError> {
        let mut out = HashMap::new();
        let mut st = self.db.prepare_cached(&format!(
            "SELECT id, name, source FROM talkgroups WHERE id = ?1
             ORDER BY {TG_PREFERENCE} LIMIT 1"
        ))?;
        for &id in ids {
            if out.contains_key(&id) {
                continue;
            }
            if let Some(t) = st.query_row([id], tg_row).optional()? {
                out.insert(id, t);
            }
        }
        Ok(out)
    }

    /// The radio ids registered to a callsign (any case). One ham often has
    /// several, one per radio.
    pub fn ids_for_callsign(&self, callsign: &str) -> Result<Vec<u32>, DmrIdsError> {
        let mut st = self
            .db
            .prepare("SELECT id FROM users WHERE callsign = ?1 COLLATE NOCASE ORDER BY id")?;
        let ids = st
            .query_map([callsign.trim()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }
}

fn user_row(r: &rusqlite::Row) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        callsign: r.get(1)?,
        name: r.get(2)?,
        city: r.get(3)?,
        state: r.get(4)?,
        country: r.get(5)?,
    })
}

fn tg_row(r: &rusqlite::Row) -> rusqlite::Result<Talkgroup> {
    let source: String = r.get(2)?;
    Ok(Talkgroup {
        id: r.get(0)?,
        name: r.get(1)?,
        source: match source.as_str() {
            "pnw" => Source::Pnw.key(),
            _ => Source::BrandMeister.key(),
        },
    })
}

/// DMR ids are 24 bits.
const MAX_ID: u32 = 0xFF_FFFF;

fn parse_id(s: &str) -> Option<u32> {
    s.trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| n > 0 && n <= MAX_ID)
}

fn nonempty(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// One CSV record's fields: commas split, double quotes group (`""` is a
/// quote). Good enough for these lists, whose records are one line each.
fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// A field as [`csv_fields`] reads it back: quoted when it has to be.
fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// These registrations in the layout of radioid.net's `user.csv`, for tools
/// that load that file. Names are kept here as one string, so the first
/// word goes in `FIRST_NAME` and the rest in `LAST_NAME`.
pub fn users_csv<'a>(users: impl IntoIterator<Item = &'a User>) -> String {
    let mut out = String::from("RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n");
    for u in users {
        let name = u.name.as_deref().unwrap_or("");
        let (first, last) = name.split_once(' ').unwrap_or((name, ""));
        let text = |s: &Option<String>| csv_field(s.as_deref().unwrap_or(""));
        out.push_str(&format!(
            "{},{},{},{},{},{},{}\n",
            u.id,
            csv_field(&u.callsign),
            csv_field(first),
            csv_field(last),
            text(&u.city),
            text(&u.state),
            text(&u.country),
        ));
    }
    out
}

/// radioid.net's `user.csv`: a header naming the columns (`RADIO_ID`,
/// `CALLSIGN`, `FIRST_NAME`, `LAST_NAME`, `CITY`, `STATE`, `COUNTRY`), then
/// one registration per line. Lines without an id or callsign are skipped.
fn parse_radioid(input: impl BufRead) -> Result<Vec<User>, DmrIdsError> {
    let mut lines = input.lines();
    let header = match lines.next() {
        Some(h) => h.map_err(|e| DmrIdsError::Read("radioid", e))?,
        None => return Err(DmrIdsError::Format("radioid", "empty file".into())),
    };
    let cols: Vec<String> = csv_fields(header.trim_start_matches('\u{feff}'))
        .into_iter()
        .map(|c| c.trim().to_ascii_uppercase())
        .collect();
    let col = |name: &str| cols.iter().position(|c| c == name);
    let (Some(id_c), Some(call_c)) = (col("RADIO_ID"), col("CALLSIGN")) else {
        return Err(DmrIdsError::Format(
            "radioid",
            format!("no RADIO_ID and CALLSIGN columns in header {header:?}"),
        ));
    };
    let (first_c, last_c) = (col("FIRST_NAME"), col("LAST_NAME"));
    let (city_c, state_c, country_c) = (col("CITY"), col("STATE"), col("COUNTRY"));
    let mut out = Vec::new();
    for line in lines {
        let line = line.map_err(|e| DmrIdsError::Read("radioid", e))?;
        let f = csv_fields(line.trim_end_matches('\r'));
        let get = |c: Option<usize>| c.and_then(|c| f.get(c)).map(String::as_str).unwrap_or("");
        let (Some(id), Some(callsign)) = (parse_id(get(Some(id_c))), nonempty(get(Some(call_c))))
        else {
            continue;
        };
        let name = [get(first_c).trim(), get(last_c).trim()]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        out.push(User {
            id,
            callsign: callsign.to_ascii_uppercase(),
            name: nonempty(&name),
            city: nonempty(get(city_c)),
            state: nonempty(get(state_c)),
            country: nonempty(get(country_c)),
        });
    }
    if out.is_empty() {
        return Err(DmrIdsError::Format("radioid", "no registrations".into()));
    }
    Ok(out)
}

/// PNWDigital's talkgroup CSV: `Name TS,number` per line, no header. The
/// name is kept as written (`PNW 2`, `TAC 1-2`): it's what their codeplugs
/// call the channel, timeslot and all.
fn parse_pnw(input: impl BufRead) -> Result<Vec<(u32, String)>, DmrIdsError> {
    let mut out = Vec::new();
    for line in input.lines() {
        let line = line.map_err(|e| DmrIdsError::Read("pnw", e))?;
        let f = csv_fields(line.trim_start_matches('\u{feff}').trim_end_matches('\r'));
        if f.len() < 2 {
            continue;
        }
        if let (Some(name), Some(id)) = (nonempty(&f[0]), parse_id(&f[1])) {
            out.push((id, name));
        }
    }
    if out.is_empty() {
        return Err(DmrIdsError::Format("pnw", "no talkgroups".into()));
    }
    Ok(out)
}

/// BrandMeister's talkgroup list: one JSON object of number to name.
fn parse_brandmeister(mut input: impl BufRead) -> Result<Vec<(u32, String)>, DmrIdsError> {
    let mut s = String::new();
    input
        .read_to_string(&mut s)
        .map_err(|e| DmrIdsError::Read("brandmeister", e))?;
    let map: HashMap<String, serde_json::Value> =
        serde_json::from_str(&s).map_err(|e| DmrIdsError::Format("brandmeister", e.to_string()))?;
    let mut out: Vec<(u32, String)> = map
        .into_iter()
        .filter_map(|(k, v)| Some((parse_id(&k)?, nonempty(v.as_str()?)?)))
        .collect();
    out.sort();
    if out.is_empty() {
        return Err(DmrIdsError::Format("brandmeister", "no talkgroups".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USERS: &str = "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\r\n\
        3171501,KF7HVM,Masen,,Longview,Washington,United States\r\n\
        3171502,kf7hvm,Masen,,Longview,Washington,United States\r\n\
        1023007,VA3BOC,Hans,\"Smith, Jr\",Cornwall,Ontario,Canada\r\n\
        notanid,N0CALL,,,,,\r\n\
        3100000,,Nobody,,,,\r\n";

    const BM: &str = r#"{"91":"World-wide","93":"North America","3153":"Washington",
        "3187":"BM PNW","x":"junk","98":""}"#;

    fn loaded() -> DmrIds {
        let mut ids = DmrIds::in_memory().unwrap();
        assert_eq!(ids.import(Source::RadioId, USERS.as_bytes(), 1).unwrap(), 3);
        let pnw = include_str!("../tests/data/pnw-talkgroups.csv");
        assert_eq!(ids.import(Source::Pnw, pnw.as_bytes(), 2).unwrap(), 49);
        assert_eq!(
            ids.import(Source::BrandMeister, BM.as_bytes(), 3).unwrap(),
            4
        );
        ids
    }

    #[test]
    fn looks_up_callsigns() {
        let ids = loaded();
        let u = ids.user(3171501).unwrap().unwrap();
        assert_eq!(u.callsign, "KF7HVM");
        assert_eq!(u.name.as_deref(), Some("Masen"));
        assert_eq!(u.state.as_deref(), Some("Washington"));
        // A quoted comma stays in the field.
        let u = ids.user(1023007).unwrap().unwrap();
        assert_eq!(u.name.as_deref(), Some("Hans Smith, Jr"));
        assert_eq!(u.country.as_deref(), Some("Canada"));
        assert!(ids.user(3100000).unwrap().is_none());
        // Callsigns are stored upper case and found in any case.
        assert_eq!(
            ids.ids_for_callsign(" Kf7hvm").unwrap(),
            vec![3171501, 3171502]
        );
        let m = ids.users(&[3171501, 3171501, 42]).unwrap();
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn writes_users_as_radioid_does() {
        let users = parse_radioid(USERS.as_bytes()).unwrap();
        let csv = users_csv(&users);
        assert_eq!(
            csv.lines().collect::<Vec<_>>(),
            [
                "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY",
                "3171501,KF7HVM,Masen,,Longview,Washington,United States",
                "3171502,KF7HVM,Masen,,Longview,Washington,United States",
                "1023007,VA3BOC,Hans,\"Smith, Jr\",Cornwall,Ontario,Canada",
            ]
        );
        assert_eq!(parse_radioid(csv.as_bytes()).unwrap(), users);
        assert_eq!(csv_fields(&csv_field("a \"b\", c")), ["a \"b\", c"]);
    }

    #[test]
    fn pnw_names_win_over_brandmeister() {
        let ids = loaded();
        let tg = |n| ids.talkgroup(n).unwrap().map(|t| (t.name, t.source));
        assert_eq!(tg(3187), Some(("PNW 1".into(), "pnw")));
        assert_eq!(tg(3153), Some(("Washington 1".into(), "pnw")));
        assert_eq!(tg(103187), Some(("PNW 2".into(), "pnw")));
        assert_eq!(tg(93), Some(("North America".into(), "brandmeister")));
        // "Simplex 99, 99": the space before the number is fine.
        assert_eq!(tg(99), Some(("Simplex 99".into(), "pnw")));
        assert_eq!(tg(5), None);
        let m = ids.talkgroups(&[3187, 91, 5]).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[&91].name, "World-wide");
    }

    #[test]
    fn import_replaces_one_list_and_refuses_empty_ones() {
        let mut ids = loaded();
        ids.import(Source::BrandMeister, r#"{"91":"Worldwide"}"#.as_bytes(), 4)
            .unwrap();
        assert!(ids.talkgroup(93).unwrap().is_none());
        assert_eq!(ids.talkgroup(91).unwrap().unwrap().name, "Worldwide");
        // PNW's list is untouched.
        assert_eq!(ids.talkgroup(3166).unwrap().unwrap().name, "Metro 2");
        // An empty or broken download keeps the last good list.
        assert!(
            ids.import(Source::BrandMeister, "{}".as_bytes(), 5)
                .is_err()
        );
        assert!(ids.import(Source::RadioId, "<html>".as_bytes(), 5).is_err());
        assert!(ids.import(Source::Pnw, "".as_bytes(), 5).is_err());
        assert_eq!(ids.talkgroup(91).unwrap().unwrap().name, "Worldwide");
        assert!(ids.user(3171501).unwrap().is_some());
        let s = ids.sources().unwrap();
        assert_eq!(
            s.iter()
                .map(|s| (s.name.as_str(), s.rows, s.updated_ns))
                .collect::<Vec<_>>(),
            vec![("brandmeister", 1, 4), ("pnw", 49, 2), ("radioid", 3, 1)]
        );
    }

    #[test]
    fn schema_snapshot() {
        let ids = DmrIds::in_memory().unwrap();
        assert_eq!(
            migrate::schema_sql(&ids.db).unwrap(),
            include_str!("../schema/dmr_ids.sql")
        );
    }
}
