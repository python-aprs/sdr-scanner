//! One-time codes for node commands sent over the air (`*88`, the code, the
//! command; see `tools/allstar/otp`).
//!
//! A code is the one an authenticator app shows (TOTP: SHA-1, 6 digits,
//! 30 s), or the next on a printed list (HOTP), which works when the clock
//! is wrong. Everyone can hear the digits, so each is accepted once. Nobody
//! keys who they are: the code tells. That makes a guess likelier to hit the
//! more people have codes, which is why having them is a permission
//! ([`perm::NODE_CODES`]).
//!
//! The secrets have to be readable to check a code, so unlike passwords they
//! are stored as they are. A hub gives them
//! to its sites (see [`crate::accounts::shared`]); otherwise they never leave
//! `auth.sqlite` once set up, and are not part of the access file.

use crate::accounts::Status;
use crate::auth::{AuthError, AuthStore, Result, constant_time_eq};
use crate::perm;
use hmac::{Hmac, Mac};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub const DIGITS: usize = 6;
/// Seconds per code.
const STEP: i64 = 30;
/// Codes accepted before and after the current one.
const WINDOW: i64 = 1;
/// How many of the next backup codes are accepted.
const LOOKAHEAD: i64 = 3;
/// Codes on a printed list.
const BACKUPS: i64 = 20;
/// Wrong codes, from anyone, before none are accepted for a while.
const MAX_WRONG: u32 = 5;
/// Seconds; doubles each time, until a right code.
const LOCKOUT: i64 = 300;
const LOCKOUT_MAX: i64 = 3600;

/// The accounts database's fourth migration.
pub(crate) const V4: &str = "
CREATE TABLE node_codes (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    totp_secret BLOB NOT NULL,
    totp_last INTEGER NOT NULL,
    backup_secret BLOB NOT NULL,
    backup_next INTEGER NOT NULL,
    created_ns INTEGER NOT NULL
);
";

/// RFC 4226.
fn hotp(key: &[u8], counter: i64) -> String {
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key).expect("any length works");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let o = usize::from(h[19] & 15);
    let n = u32::from_be_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]) & 0x7FFF_FFFF;
    format!("{:06}", n % 1_000_000)
}

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 without padding, as authenticator apps take it.
pub fn base32(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut bits, mut n) = (0u32, 0);
    for &b in data {
        bits = bits << 8 | u32::from(b);
        n += 8;
        while n >= 5 {
            n -= 5;
            out.push(BASE32[(bits >> n & 31) as usize] as char);
        }
    }
    if n > 0 {
        out.push(BASE32[(bits << (5 - n) & 31) as usize] as char);
    }
    out
}

fn from_base32(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut bits, mut n) = (0u32, 0);
    for c in text.trim_end_matches('=').bytes() {
        bits = bits << 5 | BASE32.iter().position(|&b| b == c.to_ascii_uppercase())? as u32;
        n += 5;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

/// A secret for an authenticator app.
pub fn new_secret() -> [u8; 20] {
    let mut b = [0; 20];
    getrandom::fill(&mut b).expect("system random numbers");
    b
}

/// The time, and how far to trust it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clock {
    /// Unix seconds.
    pub now: i64,
    /// Whether the clock has been set since boot. A Pi has no clock battery:
    /// after a power cut it starts hours behind until it reaches a time
    /// server.
    pub synced: bool,
    /// Which boot this is, and seconds since: lockouts are timed with these,
    /// because the clock jumps when it is set.
    pub boot: String,
    pub uptime: i64,
}

impl Clock {
    pub fn read() -> Clock {
        let now = crate::auth::now_ns() / 1_000_000_000;
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        let uptime = read("/proc/uptime")
            .split('.')
            .next()
            .and_then(|s| s.parse().ok());
        Clock {
            now,
            synced: clock_set(),
            boot: read("/proc/sys/kernel/random/boot_id").trim().into(),
            // Only Linux has these files; elsewhere the clock has to do.
            uptime: uptime.unwrap_or(now),
        }
    }
}

#[cfg(target_os = "linux")]
fn clock_set() -> bool {
    if std::path::Path::new("/run/systemd/timesync/synchronized").exists() {
        return true;
    }
    // chrony, or a GPS: ask the kernel.
    // SAFETY: `timex` is plain numbers, so all zeros is a valid one, and with
    // `modes` 0 adjtimex only fills it in.
    let r = unsafe {
        let mut t: libc::timex = std::mem::zeroed();
        libc::adjtimex(&mut t)
    };
    (0..libc::TIME_ERROR).contains(&r)
}

#[cfg(not(target_os = "linux"))]
fn clock_set() -> bool {
    true
}

/// What came of a code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Right, and now used up.
    Right {
        user_id: i64,
        username: String,
    },
    Wrong,
    /// Wrong, and the clock isn't set, so app codes don't work.
    ClockUnset,
    /// Too many wrong ones: none are accepted for now.
    Locked,
}

/// What someone sees of their codes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeStatus {
    pub created_ns: i64,
    pub backup_left: i64,
}

/// Wrong codes so far, kept across the short-lived processes that check them.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Wrong {
    boot: String,
    count: u32,
    lockouts: u32,
    /// Uptime when codes work again.
    until: i64,
}

const WRONG_KEY: &str = "node_codes_wrong";

/// The time step whose code is `code`, near `now`.
fn totp_step(secret: &[u8], code: &str, now: i64) -> Option<i64> {
    let at = now / STEP;
    (at - WINDOW..=at + WINDOW)
        .find(|&s| constant_time_eq(hotp(secret, s).as_bytes(), code.as_bytes()))
}

fn backup_codes(secret: &[u8]) -> Vec<String> {
    (0..BACKUPS).map(|n| hotp(secret, n)).collect()
}

/// `radio-otp`'s old state file.
#[derive(Deserialize)]
struct OldState {
    users: std::collections::BTreeMap<String, OldUser>,
}

#[derive(Deserialize)]
struct OldUser {
    totp_secret: String,
    totp_last: i64,
    backup_secret: String,
    backup_next: i64,
}

impl AuthStore {
    pub fn code_status(&self, user_id: i64) -> Result<Option<CodeStatus>> {
        Ok(self
            .db()
            .query_row(
                "SELECT created_ns, backup_next FROM node_codes WHERE user_id = ?1",
                [user_id],
                |r| {
                    Ok(CodeStatus {
                        created_ns: r.get(0)?,
                        backup_left: (BACKUPS - r.get::<_, i64>(1)?).max(0),
                    })
                },
            )
            .optional()?)
    }

    /// Who has codes.
    pub fn code_users(&self) -> Result<Vec<(String, CodeStatus)>> {
        let mut out = Vec::new();
        for u in self.users()? {
            if let Some(c) = self.code_status(u.id)? {
                out.push((u.username, c));
            }
        }
        Ok(out)
    }

    /// Turn on codes from `secret`, replacing any before, once `code` shows
    /// that the app has it. Returns the backup codes, or `None` if the code
    /// is wrong.
    pub fn set_codes(
        &self,
        user_id: i64,
        secret: &[u8],
        code: &str,
        now_ns: i64,
    ) -> Result<Option<Vec<String>>> {
        // The code just used was typed in, not sent, but there is no reason
        // to take it again.
        let Some(step) = totp_step(secret, code, now_ns / 1_000_000_000) else {
            return Ok(None);
        };
        let backup = new_secret();
        self.db().execute(
            "INSERT OR REPLACE INTO node_codes
             (user_id, totp_secret, totp_last, backup_secret, backup_next, created_ns)
             VALUES (?1, ?2, ?3, ?4, 0, ?5)",
            params![user_id, secret, step, backup, now_ns],
        )?;
        Ok(Some(backup_codes(&backup)))
    }

    /// A fresh list of backup codes; the old one stops working. `None` for
    /// someone without codes.
    pub fn new_backup_codes(&self, user_id: i64) -> Result<Option<Vec<String>>> {
        let backup = new_secret();
        let n = self.db().execute(
            "UPDATE node_codes SET backup_secret = ?2, backup_next = 0 WHERE user_id = ?1",
            params![user_id, backup],
        )?;
        Ok((n > 0).then(|| backup_codes(&backup)))
    }

    /// Someone's codes stop working. False if they had none.
    pub fn remove_codes(&self, user_id: i64) -> Result<bool> {
        Ok(self
            .db()
            .execute("DELETE FROM node_codes WHERE user_id = ?1", [user_id])?
            > 0)
    }

    /// Take over the codes in `radio-otp`'s state file, for accounts of the
    /// same name that have none yet. Returns the names taken and skipped.
    pub fn import_codes(&self, json: &str, now_ns: i64) -> Result<(Vec<String>, Vec<String>)> {
        let bad = |m: String| AuthError::Invalid(format!("not a radio-otp state file: {m}"));
        let old: OldState = serde_json::from_str(json).map_err(|e| bad(e.to_string()))?;
        let users = self.users()?;
        let (mut taken, mut skipped) = (Vec::new(), Vec::new());
        for (name, o) in old.users {
            let secret =
                |s: &str| from_base32(s).ok_or_else(|| bad("a secret isn't base32".into()));
            let (totp, backup) = (secret(&o.totp_secret)?, secret(&o.backup_secret)?);
            let n = match users
                .iter()
                .find(|u| u.username.eq_ignore_ascii_case(&name))
            {
                Some(u) => self.db().execute(
                    "INSERT OR IGNORE INTO node_codes
                     (user_id, totp_secret, totp_last, backup_secret, backup_next, created_ns)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![u.id, totp, o.totp_last, backup, o.backup_next, now_ns],
                )?,
                None => 0,
            };
            if n > 0 { &mut taken } else { &mut skipped }.push(name);
        }
        Ok((taken, skipped))
    }

    /// Whose code this is. A right one is used up, on disk, before this
    /// returns; a wrong one counts towards the lockout.
    pub fn use_code(&self, code: &str, clock: &Clock) -> Result<Outcome> {
        let mut db = self.db();
        // A code whose use isn't on disk could be replayed after a power cut.
        db.execute_batch("PRAGMA synchronous = FULL;")?;
        // One check at a time, so one code can't be accepted twice.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut wrong: Wrong = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [WRONG_KEY],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if wrong.boot != clock.boot {
            wrong = Wrong {
                boot: clock.boot.clone(),
                ..Default::default()
            };
        }
        if clock.uptime < wrong.until {
            return Ok(Outcome::Locked);
        }

        type Row = (i64, String, Vec<u8>, i64, Vec<u8>, i64);
        let rows: Vec<Row> = tx
            .prepare(
                "SELECT u.id, u.username, c.totp_secret, c.totp_last, c.backup_secret, c.backup_next
                 FROM node_codes c JOIN users u ON u.id = c.user_id
                 WHERE u.status = ?1 ORDER BY u.id",
            )?
            .query_map([Status::Active.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (user_id, username, totp, last, backup, next) in rows {
            if !crate::accounts::permissions(&tx, Some(user_id))?.has(perm::NODE_CODES) {
                continue;
            }
            let step = clock
                .synced
                .then(|| totp_step(&totp, code, clock.now))
                .flatten()
                .filter(|&s| s > last);
            let used = (next..(next + LOOKAHEAD).min(BACKUPS))
                .find(|&n| constant_time_eq(hotp(&backup, n).as_bytes(), code.as_bytes()));
            if step.is_none() && used.is_none() {
                continue;
            }
            if let Some(s) = step {
                tx.execute(
                    "UPDATE node_codes SET totp_last = ?2 WHERE user_id = ?1",
                    params![user_id, s],
                )?;
            } else if let Some(n) = used {
                tx.execute(
                    "UPDATE node_codes SET backup_next = ?2 WHERE user_id = ?1",
                    params![user_id, n + 1],
                )?;
            }
            tx.execute("DELETE FROM settings WHERE key = ?1", [WRONG_KEY])?;
            tx.commit()?;
            return Ok(Outcome::Right { user_id, username });
        }

        wrong.count += 1;
        let locked = wrong.count >= MAX_WRONG;
        if locked {
            wrong.until = clock.uptime + (LOCKOUT << wrong.lockouts.min(10)).min(LOCKOUT_MAX);
            wrong.lockouts += 1;
            wrong.count = 0;
        }
        let json = serde_json::to_string(&wrong).expect("plain values");
        crate::accounts::set_setting(&tx, WRONG_KEY, &json)?;
        tx.commit()?;
        Ok(match (locked, clock.synced) {
            (true, _) => Outcome::Locked,
            (_, true) => Outcome::Wrong,
            (_, false) => Outcome::ClockUnset,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::accounts::{ADMINS, UserEdit};

    /// The RFCs' test key.
    const KEY: &[u8] = b"12345678901234567890";
    pub(crate) const NOW: i64 = 1_800_000_000;
    const NS: i64 = 1_000_000_000;

    pub(crate) fn clock(now: i64) -> Clock {
        Clock {
            now,
            synced: true,
            boot: "a".into(),
            uptime: 1000,
        }
    }

    pub(crate) fn totp(key: &[u8], now: i64) -> String {
        hotp(key, now / STEP)
    }

    /// Two people with codes; returns their backup codes too.
    fn store() -> (AuthStore, Vec<String>, Vec<String>) {
        let s = AuthStore::in_memory().unwrap();
        let mut lists = Vec::new();
        for (name, key) in [("masen", KEY), ("sam", b"another key, 20 byte")] {
            let id = s
                .create_user(name, "long enough", &[ADMINS.into()], 1)
                .unwrap();
            let then = NOW - 3600;
            lists.push(
                s.set_codes(id, key, &totp(key, then), then * NS)
                    .unwrap()
                    .unwrap(),
            );
        }
        let sam = lists.pop().unwrap();
        (s, lists.pop().unwrap(), sam)
    }

    fn right(o: Outcome) -> Option<String> {
        match o {
            Outcome::Right { username, .. } => Some(username),
            _ => None,
        }
    }

    #[test]
    fn rfc_vectors() {
        let first: Vec<String> = (0..3).map(|n| hotp(KEY, n)).collect();
        assert_eq!(first, ["755224", "287082", "359152"]); // RFC 4226
        for (t, code) in [
            (59, "287082"),
            (1111111109, "081804"),
            (20000000000, "353130"),
        ] {
            assert_eq!(hotp(KEY, t / STEP), code); // RFC 6238
        }
        assert_eq!(base32(KEY), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(base32(b"foob"), "MZXW6YQ");
        assert_eq!(from_base32("MZXW6YQ=").unwrap(), b"foob");
        assert_eq!(from_base32("no!"), None);
    }

    #[test]
    fn a_code_tells_whose_it_is_and_works_once() {
        let (s, _, _) = store();
        let c = clock(NOW);
        let sam = totp(b"another key, 20 byte", NOW);
        assert_eq!(
            right(s.use_code(&totp(KEY, NOW), &c).unwrap()).unwrap(),
            "masen"
        );
        assert_eq!(right(s.use_code(&sam, &c).unwrap()).unwrap(), "sam");
        assert_eq!(s.use_code(&sam, &c).unwrap(), Outcome::Wrong);
        // Older than the newest used: it may have been overheard.
        let (old, new) = (totp(KEY, NOW + 90), totp(KEY, NOW + 120));
        assert!(right(s.use_code(&new, &clock(NOW + 90)).unwrap()).is_some());
        assert_eq!(s.use_code(&old, &clock(NOW + 90)).unwrap(), Outcome::Wrong);
        // Out of the window.
        assert_eq!(
            s.use_code(&totp(KEY, NOW + 300), &clock(NOW + 360))
                .unwrap(),
            Outcome::Wrong
        );
    }

    #[test]
    fn backup_codes_go_in_order_and_need_no_clock() {
        let (s, list, _) = store();
        let unset = Clock {
            synced: false,
            ..clock(NOW)
        };
        assert_eq!(
            s.use_code(&totp(KEY, NOW), &unset).unwrap(),
            Outcome::ClockUnset
        );
        assert!(right(s.use_code(&list[2], &unset).unwrap()).is_some());
        assert_eq!(s.use_code(&list[1], &unset).unwrap(), Outcome::ClockUnset);
        assert_eq!(s.use_code(&list[6], &unset).unwrap(), Outcome::ClockUnset);
        assert!(right(s.use_code(&list[3], &unset).unwrap()).is_some());
        let id = s.user_named("masen").unwrap().id;
        assert_eq!(s.code_status(id).unwrap().unwrap().backup_left, 16);
        let fresh = s.new_backup_codes(id).unwrap().unwrap();
        assert_eq!(s.use_code(&list[4], &unset).unwrap(), Outcome::ClockUnset);
        assert!(right(s.use_code(&fresh[0], &unset).unwrap()).is_some());
    }

    #[test]
    fn wrong_codes_lock_everyone_out_for_longer_each_time() {
        let (s, list, _) = store();
        // Some code that is nobody's now.
        let bad = "000000";
        assert!(!list.iter().any(|c| c == bad));
        let at = |uptime| Clock {
            uptime,
            ..clock(NOW)
        };
        for _ in 0..4 {
            assert_eq!(s.use_code(bad, &at(1000)).unwrap(), Outcome::Wrong);
        }
        assert_eq!(s.use_code(bad, &at(1000)).unwrap(), Outcome::Locked);
        // Even a right one, which isn't used up.
        let good = totp(KEY, NOW);
        assert_eq!(s.use_code(&good, &at(1299)).unwrap(), Outcome::Locked);
        for _ in 0..4 {
            assert_eq!(s.use_code(bad, &at(1300)).unwrap(), Outcome::Wrong);
        }
        assert_eq!(s.use_code(bad, &at(1300)).unwrap(), Outcome::Locked);
        assert_eq!(s.use_code(&good, &at(1899)).unwrap(), Outcome::Locked);
        assert!(right(s.use_code(&good, &at(1900)).unwrap()).is_some());
        // A right one starts the count again.
        assert_eq!(s.use_code(bad, &at(1900)).unwrap(), Outcome::Wrong);
        // So does a reboot, whose uptime starts over.
        for _ in 0..4 {
            s.use_code(bad, &at(1900)).unwrap();
        }
        assert_eq!(s.use_code(bad, &at(1901)).unwrap(), Outcome::Locked);
        let other = Clock {
            boot: "b".into(),
            ..at(5)
        };
        assert_eq!(s.use_code(bad, &other).unwrap(), Outcome::Wrong);
    }

    #[test]
    fn only_active_people_with_the_permission_have_working_codes() {
        let (s, list, sam) = store();
        let c = clock(NOW);
        let edit = |name: &str, e: UserEdit| {
            s.edit_user(s.user_named(name).unwrap().id, &e).unwrap();
        };
        edit(
            "sam",
            UserEdit {
                groups: Some(vec![]),
                ..Default::default()
            },
        );
        assert_eq!(s.use_code(&sam[0], &c).unwrap(), Outcome::Wrong);
        edit(
            "sam",
            UserEdit {
                permissions: Some(vec![perm::NODE_CODES.into()]),
                ..Default::default()
            },
        );
        assert!(right(s.use_code(&sam[0], &c).unwrap()).is_some());
        edit(
            "sam",
            UserEdit {
                status: Some(Status::Disabled),
                ..Default::default()
            },
        );
        assert_eq!(s.use_code(&sam[1], &c).unwrap(), Outcome::Wrong);
        assert!(s.remove_codes(s.user_named("masen").unwrap().id).unwrap());
        assert_eq!(s.use_code(&list[0], &c).unwrap(), Outcome::Wrong);
    }

    #[test]
    fn set_up_needs_a_right_code() {
        let (s, _, _) = store();
        let id = s.create_user("new", "long enough", &[], 1).unwrap();
        let far = totp(KEY, NOW + 600);
        assert_eq!(s.set_codes(id, KEY, &far, NOW * NS).unwrap(), None);
        assert_eq!(s.code_status(id).unwrap(), None);
        assert_eq!(s.new_backup_codes(id).unwrap(), None);
    }

    #[test]
    fn takes_over_radio_otps_state() {
        let s = AuthStore::in_memory().unwrap();
        s.create_admin("Masen", "long enough", 1).unwrap();
        let k = base32(KEY);
        let user = |last: i64| {
            format!(
                r#"{{"totp_secret":"{k}","totp_last":{last},"backup_secret":"{k}","backup_next":4}}"#
            )
        };
        let json = format!(
            r#"{{"users":{{"masen":{},"rick":{}}}}}"#,
            user(NOW / STEP),
            user(0)
        );
        let (taken, skipped) = s.import_codes(&json, 1).unwrap();
        assert_eq!(
            (taken, skipped),
            (vec!["masen".into()], vec!["rick".into()])
        );
        // What was used stays used.
        assert_eq!(
            s.use_code(&totp(KEY, NOW), &clock(NOW)).unwrap(),
            Outcome::Wrong
        );
        assert_eq!(
            s.use_code(&hotp(KEY, 3), &clock(NOW)).unwrap(),
            Outcome::Wrong
        );
        assert!(right(s.use_code(&hotp(KEY, 4), &clock(NOW)).unwrap()).is_some());
        // Not twice: that would bring used codes back.
        assert!(s.import_codes(&json, 1).unwrap().0.is_empty());
        assert!(s.import_codes("{}", 1).is_err());
    }
}
