//! Users, groups and what they may do, kept in `auth.sqlite` beside the
//! logins (see [`crate::auth`]).
//!
//! An account has the permissions (see [`crate::perm`]) of the `anonymous`
//! group, which is every visitor's, of each group it is in, and its own.
//! Three groups always exist or start out:
//!
//! - `admins` has every permission, and can't be changed or deleted. At
//!   least one active account stays in it.
//! - `anonymous` is anyone who isn't signed in. It has no members and can't
//!   be deleted. [`AuthStore::seed_anonymous`] fills it the first time.
//! - `members` is where sign-ups start. It is an ordinary group.
//!
//! [`Acl`] is all of that but the accounts themselves, as a TOML file to
//! keep in version control or copy to another scanner.

pub mod shared;

use crate::auth::{
    AuthError, AuthStore, Result, check_password_rules, check_username, hash_password,
};
use crate::perm::{self, Perms};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ADMINS: &str = "admins";
pub const ANONYMOUS: &str = "anonymous";
/// What the voice assistant may see, and so tell anyone on the air. Nobody
/// is in it.
pub const ASSISTANT: &str = "assistant";
/// The groups that are always there.
const BUILT_IN: [&str; 3] = [ADMINS, ANONYMOUS, ASSISTANT];
pub const MEMBERS: &str = "members";

/// A sign-up nobody approved is forgotten after this long (30 days).
const PENDING_NS: i64 = 30 * DAY_NS;
const DAY_NS: i64 = 24 * 3600 * 1_000_000_000;

/// Names a sign-up can't take: they read as someone in charge, or as
/// something else in the activity log.
const RESERVED: &[&str] = &[
    "admin",
    "administrator",
    "anonymous",
    "cli",
    "moderator",
    "operator",
    "root",
    "scanner",
    "support",
    "system",
];

/// The accounts database's third migration. Everyone who had an account was
/// an admin.
pub(crate) const V3: &str = "
ALTER TABLE admins RENAME TO users;
ALTER TABLE sessions RENAME COLUMN admin_id TO user_id;
ALTER TABLE users ADD COLUMN status TEXT NOT NULL DEFAULT 'active';
ALTER TABLE users ADD COLUMN callsign TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN note TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN signed_up INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN last_login_ns INTEGER;
ALTER TABLE api_tokens ADD COLUMN user_id INTEGER REFERENCES users(id) ON DELETE CASCADE;
ALTER TABLE api_tokens ADD COLUMN scope TEXT;
CREATE TABLE groups (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT ''
);
CREATE TABLE group_perms (
    group_id INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    perm TEXT NOT NULL,
    PRIMARY KEY (group_id, perm)
);
CREATE TABLE user_groups (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    group_id INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, group_id)
);
CREATE TABLE user_perms (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    perm TEXT NOT NULL,
    PRIMARY KEY (user_id, perm)
);
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
INSERT INTO groups (id, name, description) VALUES
    (1, 'admins', 'Everything, including what is added later'),
    (2, 'anonymous', 'Anyone who is not signed in. Every account has these too'),
    (3, 'members', 'Where new sign-ups start');
INSERT INTO group_perms (group_id, perm) VALUES
    (1, '*'),
    (3, 'live.view'), (3, 'live.listen'),
    (3, 'recordings.view'), (3, 'recordings.play'),
    (3, 'tones.view'), (3, 'dtmf.view'), (3, 'transcripts.view'),
    (3, 'packets.view'), (3, 'winlink.view'), (3, 'ft8.view'),
    (3, 'channels.view'), (3, 'node.view');
INSERT INTO user_groups (user_id, group_id) SELECT id, 1 FROM users;
";

/// The nets are worked out from the recordings, so whoever may see those
/// starts out seeing the nets.
pub(crate) const NETS_VIEW: &str = "
INSERT OR IGNORE INTO group_perms (group_id, perm)
    SELECT group_id, 'nets.view' FROM group_perms WHERE perm = 'recordings.view';
INSERT OR IGNORE INTO user_perms (user_id, perm)
    SELECT user_id, 'nets.view' FROM user_perms WHERE perm = 'recordings.view';
";

/// Pictures and the like are worked out from the recordings too.
pub(crate) const DATA_VIEW: &str = "
INSERT OR IGNORE INTO group_perms (group_id, perm)
    SELECT group_id, 'data.view' FROM group_perms WHERE perm = 'recordings.view';
INSERT OR IGNORE INTO user_perms (user_id, perm)
    SELECT user_id, 'data.view' FROM user_perms WHERE perm = 'recordings.view';
";

/// The voice assistant's group. Someone's own of that name becomes it.
pub(crate) const ASSISTANT_GROUP: &str = "
INSERT INTO groups (name, description)
    VALUES ('assistant', 'What the voice assistant may look up, and so tell anyone on the air')
    ON CONFLICT (name) DO UPDATE SET description = excluded.description;
DELETE FROM user_groups WHERE group_id = (SELECT id FROM groups WHERE name = 'assistant');
DELETE FROM group_perms WHERE group_id = (SELECT id FROM groups WHERE name = 'assistant');
INSERT INTO group_perms (group_id, perm)
    SELECT g.id, p.value FROM groups g, json_each('[\"live.view\", \"recordings.view\",
        \"nets.view\", \"tones.view\", \"transcripts.view\", \"transcripts.request\",
        \"packets.view\", \"winlink.view\", \"ft8.view\", \"channels.view\", \"node.view\"]') p
    WHERE g.name = 'assistant';
";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    /// Signed up and waiting for someone to approve it.
    Pending,
    Disabled,
}

impl Status {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Status::Active => "active",
            Status::Pending => "pending",
            Status::Disabled => "disabled",
        }
    }

    fn parse(s: &str) -> Status {
        match s {
            "active" => Status::Active,
            "pending" => Status::Pending,
            // Anything unknown can't log in.
            _ => Status::Disabled,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub callsign: String,
    /// What they said about themselves when signing up.
    pub note: String,
    pub status: Status,
    /// Signed up by themselves.
    pub signed_up: bool,
    pub created_ns: i64,
    pub last_login_ns: Option<i64>,
    /// Has one-time codes for node commands (see [`crate::otp`]).
    pub codes: bool,
    pub groups: Vec<String>,
    /// Their own permissions, on top of their groups'.
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    pub name: String,
    pub description: String,
    pub permissions: Vec<String>,
    pub members: i64,
}

/// A change to an account; what is left out stays.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserEdit {
    pub status: Option<Status>,
    pub callsign: Option<String>,
    pub note: Option<String>,
    pub groups: Option<Vec<String>>,
    pub permissions: Option<Vec<String>>,
}

/// A change to a group; what is left out stays.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupEdit {
    pub description: Option<String>,
    pub permissions: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignUps {
    Closed,
    /// Anyone may ask; an account works once someone approves it.
    Approval,
    /// An account works at once.
    Open,
}

/// Who may sign up, and what they get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub mode: SignUps,
    /// The groups a new account is in.
    pub groups: Vec<String>,
    /// Sign-ups accepted in any 24 hours, from everyone together.
    #[serde(default = "Registration::per_day")]
    pub per_day: u32,
    /// Sign-ups that may wait for approval at once.
    #[serde(default = "Registration::max_pending")]
    pub max_pending: u32,
}

impl Registration {
    fn per_day() -> u32 {
        20
    }
    fn max_pending() -> u32 {
        50
    }
}

impl Default for Registration {
    fn default() -> Self {
        Registration {
            mode: SignUps::Closed,
            groups: vec![MEMBERS.into()],
            per_day: Self::per_day(),
            max_pending: Self::max_pending(),
        }
    }
}

/// Groups, permissions and memberships as a file. Passwords, tokens and
/// codes are never in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acl {
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<Registration>,
    #[serde(default)]
    pub groups: BTreeMap<String, AclGroup>,
    #[serde(default)]
    pub users: BTreeMap<String, AclUser>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AclGroup {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AclUser {
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
}

/// What an import did, or would do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Imported {
    /// One line per change.
    pub changes: Vec<String>,
    /// Users in the file who have no account here.
    pub missing_users: Vec<String>,
}

fn invalid<T>(m: impl Into<String>) -> Result<T> {
    Err(AuthError::Invalid(m.into()))
}

fn check_group_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        invalid("a group's name is 1-40 lowercase letters, digits, '-' or '_'")
    }
}

fn check_perms(perms: &[String]) -> Result<()> {
    match perms.iter().find(|p| !perm::valid_key(p)) {
        Some(p) => invalid(format!("{p:?} is not a permission")),
        None => Ok(()),
    }
}

/// One line of someone's own text, without control characters.
fn tidy(text: &str, max: usize) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

fn strings(db: &Connection, sql: &str, id: Option<i64>) -> Result<Vec<String>> {
    let mut st = db.prepare_cached(sql)?;
    let rows = st.query_map([id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn user_groups(db: &Connection, id: i64) -> Result<Vec<String>> {
    strings(
        db,
        "SELECT g.name FROM user_groups ug JOIN groups g ON g.id = ug.group_id
         WHERE ug.user_id = ?1 ORDER BY g.name",
        Some(id),
    )
}

fn user_perms(db: &Connection, id: i64) -> Result<Vec<String>> {
    strings(
        db,
        "SELECT perm FROM user_perms WHERE user_id = ?1 ORDER BY perm",
        Some(id),
    )
}

pub(crate) fn permissions(db: &Connection, user: Option<i64>) -> Result<Perms> {
    Ok(strings(
        db,
        "SELECT gp.perm FROM group_perms gp JOIN groups g ON g.id = gp.group_id
           WHERE g.name = 'anonymous'
              OR g.id IN (SELECT group_id FROM user_groups WHERE user_id = ?1)
         UNION SELECT perm FROM user_perms WHERE user_id = ?1",
        user,
    )?
    .into_iter()
    .collect())
}

fn group_id(db: &Connection, name: &str) -> Result<i64> {
    db.query_row("SELECT id FROM groups WHERE name = ?1", [name], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or_else(|| AuthError::Invalid(format!("no group named {name:?}")))
}

fn group_perms(db: &Connection, name: &str) -> Result<Perms> {
    let id = group_id(db, name)?;
    Ok(strings(
        db,
        "SELECT perm FROM group_perms WHERE group_id = ?1",
        Some(id),
    )?
    .into_iter()
    .collect())
}

fn set_user_groups(db: &Connection, id: i64, groups: &[String]) -> Result<()> {
    db.execute("DELETE FROM user_groups WHERE user_id = ?1", [id])?;
    for g in groups {
        if g == ANONYMOUS {
            return invalid("everyone already has the anonymous group's permissions");
        }
        if g == ASSISTANT {
            return invalid("the assistant group is only for the voice assistant");
        }
        db.execute(
            "INSERT OR IGNORE INTO user_groups (user_id, group_id) VALUES (?1, ?2)",
            [id, group_id(db, g)?],
        )?;
    }
    Ok(())
}

fn set_user_perms(db: &Connection, id: i64, perms: &[String]) -> Result<()> {
    check_perms(perms)?;
    db.execute("DELETE FROM user_perms WHERE user_id = ?1", [id])?;
    for p in perms {
        db.execute(
            "INSERT OR IGNORE INTO user_perms (user_id, perm) VALUES (?1, ?2)",
            params![id, p],
        )?;
    }
    Ok(())
}

fn set_group_perms(db: &Connection, name: &str, perms: &[String]) -> Result<()> {
    if name == ADMINS {
        return invalid("the admins group always has every permission");
    }
    check_perms(perms)?;
    let id = group_id(db, name)?;
    db.execute("DELETE FROM group_perms WHERE group_id = ?1", [id])?;
    for p in perms {
        db.execute(
            "INSERT OR IGNORE INTO group_perms (group_id, perm) VALUES (?1, ?2)",
            params![id, p],
        )?;
    }
    Ok(())
}

fn active_admins(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT COUNT(*) FROM users u JOIN user_groups ug ON ug.user_id = u.id
         JOIN groups g ON g.id = ug.group_id WHERE g.name = 'admins' AND u.status = 'active'",
        [],
        |r| r.get(0),
    )?)
}

fn registration(db: &Connection) -> Result<Registration> {
    let v: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key = 'registration'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    // An unreadable setting must not let anyone in.
    Ok(v.and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn set_registration(db: &Connection, r: &Registration) -> Result<()> {
    for g in &r.groups {
        if BUILT_IN.contains(&g.as_str()) {
            return invalid(format!("sign-ups can't start in {g}"));
        }
        group_id(db, g)?;
    }
    set_setting(
        db,
        "registration",
        &serde_json::to_string(r).unwrap_or_default(),
    )
}

pub(crate) fn set_setting(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = ?2",
        [key, value],
    )?;
    Ok(())
}

fn insert_user(
    db: &Connection,
    username: &str,
    hash: &str,
    status: Status,
    signed_up: bool,
    now: i64,
) -> Result<i64> {
    let taken = db
        .query_row(
            "SELECT 1 FROM users WHERE username = ?1 COLLATE NOCASE",
            [username],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if taken {
        return invalid(format!("the username {username:?} is taken"));
    }
    db.execute(
        "INSERT INTO users (username, password_hash, created_ns, status, signed_up)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![username, hash, now, status.as_str(), signed_up],
    )?;
    Ok(db.last_insert_rowid())
}

const USERS: &str = "SELECT id, username, callsign, note, status, signed_up, created_ns,
    last_login_ns,
     EXISTS (SELECT 1 FROM node_codes WHERE user_id = users.id) FROM users";

fn user_row(r: &rusqlite::Row) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        username: r.get(1)?,
        callsign: r.get(2)?,
        note: r.get(3)?,
        status: Status::parse(&r.get::<_, String>(4)?),
        signed_up: r.get(5)?,
        created_ns: r.get(6)?,
        last_login_ns: r.get(7)?,
        codes: r.get(8)?,
        groups: Vec::new(),
        permissions: Vec::new(),
    })
}

fn users(db: &Connection) -> Result<Vec<User>> {
    let mut st = db.prepare_cached(&format!("{USERS} ORDER BY username COLLATE NOCASE"))?;
    let mut v = st
        .query_map([], user_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for u in &mut v {
        u.groups = user_groups(db, u.id)?;
        u.permissions = user_perms(db, u.id)?;
    }
    Ok(v)
}

fn groups(db: &Connection) -> Result<Vec<Group>> {
    let mut st = db.prepare_cached(
        "SELECT g.name, g.description,
            (SELECT COUNT(*) FROM user_groups ug WHERE ug.group_id = g.id)
         FROM groups g ORDER BY g.id",
    )?;
    let mut v = st
        .query_map([], |r| {
            Ok(Group {
                name: r.get(0)?,
                description: r.get(1)?,
                members: r.get(2)?,
                permissions: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for g in &mut v {
        g.permissions = group_perms(db, &g.name)?.iter().map(String::from).collect();
    }
    Ok(v)
}

fn acl(db: &Connection) -> Result<Acl> {
    Ok(Acl {
        version: 1,
        registration: Some(registration(db)?),
        groups: groups(db)?
            .into_iter()
            .map(|g| {
                (
                    g.name,
                    AclGroup {
                        description: g.description,
                        permissions: g.permissions,
                    },
                )
            })
            .collect(),
        users: users(db)?
            .into_iter()
            .filter(|u| u.status != Status::Pending)
            .map(|u| {
                (
                    u.username,
                    AclUser {
                        groups: u.groups,
                        permissions: u.permissions,
                    },
                )
            })
            .collect(),
    })
}

impl Acl {
    pub fn to_toml(&self) -> Result<String> {
        let body = toml::to_string_pretty(self)
            .map_err(|e| AuthError::Invalid(format!("writing the access file: {e}")))?;
        Ok(format!(
            "# Who may do what on the scanner: groups, their permissions, and who is in\n\
             # them. No passwords or codes. Load it with `scanner admin acl import`, or on\n\
             # the web UI's Admin page. Groups that aren't in it are deleted; users who\n\
             # aren't in it keep their groups.\n\n{body}"
        ))
    }

    pub fn from_toml(text: &str) -> Result<Acl> {
        let a: Acl = toml::from_str(text)
            .map_err(|e| AuthError::Invalid(format!("reading the access file: {e}")))?;
        if a.version != 1 {
            return invalid(format!("access file version {} isn't known", a.version));
        }
        Ok(a)
    }
}

/// `+a, -b`: what turns `old` into `new`.
fn delta(old: &[String], new: &[String]) -> Option<String> {
    let plus = new.iter().filter(|x| !old.contains(x));
    let minus = old.iter().filter(|x| !new.contains(x));
    let v: Vec<String> = plus
        .map(|x| format!("+{x}"))
        .chain(minus.map(|x| format!("-{x}")))
        .collect();
    (!v.is_empty()).then(|| v.join(", "))
}

fn describe(old: &Acl, new: &Acl) -> Vec<String> {
    let mut out = Vec::new();
    if old.registration != new.registration
        && let Some(r) = &new.registration
    {
        out.push(format!(
            "sign-ups: {:?}, into {}; at most {} a day and {} waiting",
            r.mode,
            if r.groups.is_empty() {
                "no group".into()
            } else {
                r.groups.join(", ")
            },
            r.per_day,
            r.max_pending
        ));
    }
    for (name, g) in &new.groups {
        match old.groups.get(name) {
            None => out.push(format!(
                "new group {name}: {}",
                delta(&[], &g.permissions).unwrap_or_else(|| "no permissions".into())
            )),
            Some(o) => {
                if let Some(d) = delta(&o.permissions, &g.permissions) {
                    out.push(format!("group {name}: {d}"));
                }
                if o.description != g.description {
                    out.push(format!("group {name}: description changed"));
                }
            }
        }
    }
    for name in old.groups.keys().filter(|n| !new.groups.contains_key(*n)) {
        out.push(format!("group {name} deleted"));
    }
    let none = AclUser::default();
    for (name, u) in &new.users {
        let o = old.users.get(name).unwrap_or(&none);
        if let Some(d) = delta(&o.groups, &u.groups) {
            out.push(format!("user {name}: groups {d}"));
        }
        if let Some(d) = delta(&o.permissions, &u.permissions) {
            out.push(format!("user {name}: {d}"));
        }
    }
    out
}

impl AuthStore {
    /// Run `f` in a transaction that must leave an active admin if there
    /// was one.
    fn change<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let had = active_admins(&tx)? > 0;
        let out = f(&tx)?;
        if had && active_admins(&tx)? == 0 {
            return invalid("that would leave no active account in the admins group");
        }
        tx.commit()?;
        Ok(out)
    }

    /// What `user` may do, or a visitor who isn't signed in.
    pub fn permissions(&self, user: Option<i64>) -> Result<Perms> {
        permissions(&self.db(), user)
    }

    /// Give visitors `perms`, once: later calls change nothing, so what an
    /// admin set stays. False if it had been done before.
    pub fn seed_anonymous(&self, perms: &Perms) -> Result<bool> {
        self.change(|db| {
            let done = db
                .query_row(
                    "SELECT 1 FROM settings WHERE key = 'anonymous_seeded'",
                    [],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if done {
                return Ok(false);
            }
            let list: Vec<String> = perms.iter().map(String::from).collect();
            set_group_perms(db, ANONYMOUS, &list)?;
            set_setting(db, "anonymous_seeded", "1")?;
            Ok(true)
        })
    }

    // ---- users ----

    /// An active account in the admins group.
    pub fn create_admin(&self, username: &str, password: &str, now: i64) -> Result<i64> {
        self.create_user(username, password, &[ADMINS.into()], now)
    }

    /// An active account in `groups`. CPU-heavy, like
    /// [`verify_password`](Self::verify_password).
    pub fn create_user(
        &self,
        username: &str,
        password: &str,
        groups: &[String],
        now: i64,
    ) -> Result<i64> {
        check_username(username)?;
        check_password_rules(password)?;
        let hash = hash_password(password)?;
        self.change(|db| {
            let id = insert_user(db, username, &hash, Status::Active, false, now)?;
            set_user_groups(db, id, groups)?;
            Ok(id)
        })
    }

    /// Someone signs up. Refused when sign-ups are closed or the limits
    /// in [`Registration`] are reached; those are checked before the
    /// password is hashed, and again with it in hand.
    pub fn sign_up(
        &self,
        username: &str,
        password: &str,
        callsign: &str,
        note: &str,
        now: i64,
    ) -> Result<User> {
        check_username(username)?;
        check_password_rules(password)?;
        if RESERVED.contains(&username.to_ascii_lowercase().as_str()) {
            return invalid(format!("the username {username:?} is taken"));
        }
        self.may_sign_up(&self.db(), now)?;
        let hash = hash_password(password)?;
        self.change(|db| {
            db.execute(
                "DELETE FROM users WHERE status = 'pending' AND created_ns < ?1",
                [now - PENDING_NS],
            )?;
            let r = self.may_sign_up(db, now)?;
            let status = match r.mode {
                SignUps::Open => Status::Active,
                _ => Status::Pending,
            };
            let id = insert_user(db, username, &hash, status, true, now)?;
            db.execute(
                "UPDATE users SET callsign = ?2, note = ?3 WHERE id = ?1",
                params![id, tidy(callsign, 16).to_uppercase(), tidy(note, 300)],
            )?;
            set_user_groups(db, id, &r.groups)?;
            one_user(db, id)
        })
    }

    /// Whether [`sign_up`](Self::sign_up) would take anyone now: sign-ups
    /// are on and their limits aren't reached.
    pub fn takes_sign_ups(&self, now: i64) -> Result<()> {
        self.may_sign_up(&self.db(), now).map(drop)
    }

    fn may_sign_up(&self, db: &Connection, now: i64) -> Result<Registration> {
        let r = registration(db)?;
        if r.mode == SignUps::Closed {
            return invalid("sign-ups are closed on this scanner");
        }
        let count = |sql: &str, t: i64| db.query_row(sql, [t], |r| r.get::<_, i64>(0));
        let today = count(
            "SELECT COUNT(*) FROM users WHERE signed_up AND created_ns > ?1",
            now - DAY_NS,
        )?;
        let waiting = count(
            "SELECT COUNT(*) FROM users WHERE status = 'pending' AND created_ns >= ?1",
            now - PENDING_NS,
        )?;
        if today >= r.per_day.into()
            || (r.mode == SignUps::Approval && waiting >= r.max_pending.into())
        {
            return invalid("too many people have signed up lately; try again tomorrow");
        }
        Ok(r)
    }

    pub fn users(&self) -> Result<Vec<User>> {
        users(&self.db())
    }

    pub fn user(&self, id: i64) -> Result<Option<User>> {
        match one_user(&self.db(), id) {
            Ok(u) => Ok(Some(u)),
            Err(AuthError::Db(rusqlite::Error::QueryReturnedNoRows)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn user_named(&self, username: &str) -> Result<User> {
        let db = self.db();
        let id = db
            .query_row(
                "SELECT id FROM users WHERE username = ?1",
                [username],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => one_user(&db, id),
            None => invalid(format!("no user named {username:?}")),
        }
    }

    /// Change an account. Unless it is active afterwards, its sessions end.
    pub fn edit_user(&self, id: i64, e: &UserEdit) -> Result<User> {
        self.change(|db| {
            if let Some(s) = e.status {
                db.execute(
                    "UPDATE users SET status = ?2 WHERE id = ?1",
                    params![id, s.as_str()],
                )?;
                if s != Status::Active {
                    db.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
                }
            }
            if let Some(c) = &e.callsign {
                db.execute(
                    "UPDATE users SET callsign = ?2 WHERE id = ?1",
                    params![id, tidy(c, 16).to_uppercase()],
                )?;
            }
            if let Some(n) = &e.note {
                db.execute(
                    "UPDATE users SET note = ?2 WHERE id = ?1",
                    params![id, tidy(n, 300)],
                )?;
            }
            if let Some(g) = &e.groups {
                set_user_groups(db, id, g)?;
            }
            if let Some(p) = &e.permissions {
                set_user_perms(db, id, p)?;
            }
            one_user(db, id)
        })
    }

    pub fn delete_user(&self, id: i64) -> Result<()> {
        self.change(|db| {
            if db.execute("DELETE FROM users WHERE id = ?1", [id])? == 0 {
                return invalid("no such user");
            }
            Ok(())
        })
    }

    pub fn logged_in(&self, id: i64, now: i64) -> Result<()> {
        self.db().execute(
            "UPDATE users SET last_login_ns = ?2 WHERE id = ?1",
            [id, now],
        )?;
        Ok(())
    }

    /// Whether anyone can manage this scanner over the web.
    pub fn has_admins(&self) -> Result<bool> {
        Ok(active_admins(&self.db())? > 0)
    }

    // ---- groups ----

    pub fn groups(&self) -> Result<Vec<Group>> {
        groups(&self.db())
    }

    pub fn group_perms(&self, name: &str) -> Result<Perms> {
        group_perms(&self.db(), name)
    }

    pub fn create_group(&self, name: &str, e: &GroupEdit) -> Result<()> {
        check_group_name(name)?;
        self.change(|db| {
            let n = db.execute("INSERT OR IGNORE INTO groups (name) VALUES (?1)", [name])?;
            if n == 0 {
                return invalid(format!("there is already a group named {name:?}"));
            }
            edit_group(db, name, e)
        })
    }

    pub fn edit_group(&self, name: &str, e: &GroupEdit) -> Result<()> {
        self.change(|db| edit_group(db, name, e))
    }

    pub fn delete_group(&self, name: &str) -> Result<()> {
        self.change(|db| delete_group(db, name))
    }

    // ---- sign-ups ----

    pub fn registration(&self) -> Result<Registration> {
        registration(&self.db())
    }

    pub fn set_registration(&self, r: &Registration) -> Result<()> {
        self.change(|db| set_registration(db, r))
    }

    // ---- the access file ----

    pub fn acl(&self) -> Result<Acl> {
        acl(&self.db())
    }

    /// Make groups, permissions and memberships match `a`. Groups it
    /// leaves out are deleted (but for the built-in ones); users it leaves
    /// out keep what they have. With `dry_run`, only say what would change.
    pub fn import_acl(&self, a: &Acl, dry_run: bool) -> Result<Imported> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let before = acl(&tx)?;
        let had = active_admins(&tx)? > 0;
        for (name, g) in &a.groups {
            check_group_name(name)?;
            tx.execute("INSERT OR IGNORE INTO groups (name) VALUES (?1)", [name])?;
            let admins = name == ADMINS;
            if admins && g.permissions != [perm::ALL] {
                return invalid("the admins group always has every permission (\"*\")");
            }
            edit_group(
                &tx,
                name,
                &GroupEdit {
                    description: Some(g.description.clone()),
                    permissions: (!admins).then(|| g.permissions.clone()),
                },
            )?;
        }
        let mut out = Imported::default();
        for (name, u) in &a.users {
            let id: Option<i64> = tx
                .query_row("SELECT id FROM users WHERE username = ?1", [name], |r| {
                    r.get(0)
                })
                .optional()?;
            match id {
                Some(id) => {
                    set_user_groups(&tx, id, &u.groups)?;
                    set_user_perms(&tx, id, &u.permissions)?;
                }
                None => out.missing_users.push(name.clone()),
            }
        }
        if let Some(r) = &a.registration {
            set_registration(&tx, r)?;
        }
        for name in before.groups.keys() {
            if !a.groups.contains_key(name) && !BUILT_IN.contains(&name.as_str()) {
                delete_group(&tx, name)?;
            }
        }
        if a.groups.contains_key(ANONYMOUS) {
            set_setting(&tx, "anonymous_seeded", "1")?;
        }
        if had && active_admins(&tx)? == 0 {
            return invalid("that would leave no active account in the admins group");
        }
        out.changes = describe(&before, &acl(&tx)?);
        if !dry_run {
            tx.commit()?;
        }
        Ok(out)
    }
}

fn one_user(db: &Connection, id: i64) -> Result<User> {
    let mut u = db.query_row(&format!("{USERS} WHERE id = ?1"), [id], user_row)?;
    u.groups = user_groups(db, id)?;
    u.permissions = user_perms(db, id)?;
    Ok(u)
}

fn edit_group(db: &Connection, name: &str, e: &GroupEdit) -> Result<()> {
    let id = group_id(db, name)?;
    if let Some(d) = &e.description {
        db.execute(
            "UPDATE groups SET description = ?2 WHERE id = ?1",
            params![id, tidy(d, 200)],
        )?;
    }
    if let Some(p) = &e.permissions {
        set_group_perms(db, name, p)?;
    }
    Ok(())
}

fn delete_group(db: &Connection, name: &str) -> Result<()> {
    if BUILT_IN.contains(&name) {
        return invalid(format!("the {name} group can't be deleted"));
    }
    if registration(db)?.groups.iter().any(|g| g == name) {
        return invalid(format!(
            "sign-ups start in {name}; choose another group for them first"
        ));
    }
    db.execute("DELETE FROM groups WHERE id = ?1", [group_id(db, name)?])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PW: &str = "correct horse battery";

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn store() -> (AuthStore, i64) {
        let a = AuthStore::in_memory().unwrap();
        let id = a.create_admin("masen", PW, 0).unwrap();
        (a, id)
    }

    #[test]
    fn permissions_add_up() {
        let (a, _) = store();
        a.create_group(
            "ops",
            &GroupEdit {
                permissions: Some(v(&["channels.edit"])),
                ..Default::default()
            },
        )
        .unwrap();
        let id = a.create_user("rick", PW, &v(&["ops"]), 0).unwrap();
        a.edit_user(
            id,
            &UserEdit {
                permissions: Some(v(&["node.run.link"])),
                ..Default::default()
            },
        )
        .unwrap();
        a.seed_anonymous(&["live.view"].into_iter().collect())
            .unwrap();
        assert_eq!(
            a.permissions(Some(id)).unwrap(),
            ["channels.edit", "live.view", "node.run.link"]
                .into_iter()
                .collect()
        );
        assert_eq!(
            a.permissions(None).unwrap(),
            ["live.view"].into_iter().collect()
        );
        // Seeding is once only.
        assert!(!a.seed_anonymous(&Perms::default()).unwrap());
        assert!(a.permissions(None).unwrap().has("live.view"));
        // A group's change reaches its members; its end does too.
        a.edit_group(
            "ops",
            &GroupEdit {
                permissions: Some(v(&["channels.view"])),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!a.permissions(Some(id)).unwrap().has("channels.edit"));
        a.delete_group("ops").unwrap();
        assert!(!a.permissions(Some(id)).unwrap().has("channels.view"));
    }

    #[test]
    fn an_admin_always_remains() {
        let (a, id) = store();
        let off = UserEdit {
            status: Some(Status::Disabled),
            ..Default::default()
        };
        let demote = UserEdit {
            groups: Some(vec![]),
            ..Default::default()
        };
        assert!(a.edit_user(id, &off).is_err());
        assert!(a.edit_user(id, &demote).is_err());
        assert!(a.delete_user(id).is_err());
        assert!(a.permissions(Some(id)).unwrap().is_all());
        let r = a.create_admin("rick", PW, 0).unwrap();
        a.edit_user(id, &off).unwrap();
        assert!(a.delete_user(r).is_err(), "the disabled one doesn't count");
        assert!(a.delete_group(ADMINS).is_err());
        assert!(a.delete_group(ANONYMOUS).is_err());
        assert!(
            a.edit_group(
                ADMINS,
                &GroupEdit {
                    permissions: Some(vec![]),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn everything_ends_with_the_account() {
        let (a, _) = store();
        let id = a.create_user("rick", PW, &[], 0).unwrap();
        let s = a.create_session(id, 0).unwrap();
        let (_, t) = a.create_token_for(Some(id), None, "t", None, 0).unwrap();
        assert!(a.token(&t, 1).unwrap().is_some());
        a.edit_user(
            id,
            &UserEdit {
                status: Some(Status::Disabled),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(a.session(&s.secret, 1).unwrap().is_none());
        assert!(a.token(&t, 1).unwrap().is_none());
        a.delete_user(id).unwrap();
        assert!(a.tokens().unwrap().is_empty());
    }

    #[test]
    fn sign_ups_are_limited() {
        let (a, _) = store();
        let up = |n: &str, t| a.sign_up(n, PW, "kf7hvm", "hi\nthere", t);
        assert!(up("sam", 0).is_err(), "closed at first");
        let mut r = Registration {
            mode: SignUps::Approval,
            max_pending: 2,
            per_day: 3,
            ..Default::default()
        };
        a.set_registration(&r).unwrap();
        let u = up("sam", 0).unwrap();
        assert_eq!((u.status, u.callsign.as_str()), (Status::Pending, "KF7HVM"));
        assert_eq!((u.note.as_str(), u.groups), ("hi there", v(&["members"])));
        assert!(up("SAM", 0).is_err(), "same name in another case");
        assert!(up("Masen", 0).is_err());
        assert!(up("Admin", 0).is_err(), "reserved");
        up("ann", 0).unwrap();
        assert!(up("bob", 0).is_err(), "two already wait");
        r.mode = SignUps::Open;
        a.set_registration(&r).unwrap();
        assert_eq!(up("bob", 0).unwrap().status, Status::Active);
        assert!(up("cat", 0).is_err(), "three today");
        up("cat", DAY_NS + 1).unwrap();
        // Requests nobody answered are forgotten.
        up("dan", PENDING_NS + 1).unwrap();
        let names: Vec<_> = a.users().unwrap().into_iter().map(|u| u.username).collect();
        assert_eq!(names, ["bob", "cat", "dan", "masen"]);
        r.groups = v(&["admins"]);
        assert!(a.set_registration(&r).is_err());
    }

    #[test]
    fn access_file_round_trips_and_copies() {
        let (a, _) = store();
        a.create_group(
            "ops",
            &GroupEdit {
                description: Some("Net control".into()),
                permissions: Some(v(&["channels.edit", "node.run.other-site"])),
            },
        )
        .unwrap();
        a.create_user("rick", PW, &v(&["ops"]), 0).unwrap();
        a.create_user("sam", PW, &[], 0).unwrap();
        let text = a.acl().unwrap().to_toml().unwrap();
        let file = Acl::from_toml(&text).unwrap();
        assert_eq!(file, a.acl().unwrap());
        assert_eq!(a.import_acl(&file, false).unwrap(), Imported::default());

        let b = AuthStore::in_memory().unwrap();
        b.create_admin("masen", PW, 0).unwrap();
        b.create_user("rick", PW, &v(&["members"]), 0).unwrap();
        b.create_user("zoe", PW, &v(&["members"]), 0).unwrap();
        let plan = b.import_acl(&file, true).unwrap();
        assert_eq!(
            plan,
            Imported {
                changes: v(&[
                    "new group ops: +channels.edit, +node.run.other-site",
                    "user rick: groups +ops, -members",
                ]),
                missing_users: v(&["sam"]),
            }
        );
        assert_eq!(b.groups().unwrap().len(), 4, "a dry run changes nothing");
        assert_eq!(b.import_acl(&file, false).unwrap(), plan);
        assert_eq!(b.user_named("rick").unwrap().groups, ["ops"]);
        assert_eq!(b.user_named("zoe").unwrap().groups, ["members"]);
        assert_eq!(b.groups().unwrap()[4].description, "Net control");
    }

    #[test]
    fn access_file_refuses_what_would_lock_out_or_leak() {
        let (a, _) = store();
        let bad = [
            "version = 2",
            "version = 1\nsecret = 1",
            "version = 1\n[users.masen]\ngroups = []",
            "version = 1\n[users.masen]\ngroups = [\"nope\"]",
            "version = 1\n[groups.admins]\npermissions = []",
            "version = 1\n[groups.ops]\npermissions = [\"*\"]",
            // Sign-ups still start in members, which this leaves out.
            "version = 1",
        ];
        for t in bad {
            let r = Acl::from_toml(t).and_then(|f| a.import_acl(&f, false));
            assert!(r.is_err(), "{t}");
        }
        assert_eq!(a.groups().unwrap().len(), 4);
        assert!(a.has_admins().unwrap());
    }
}
