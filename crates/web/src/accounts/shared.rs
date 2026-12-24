//! The hub's accounts, copied to every site, so that logins, permissions and
//! one-time codes are the same everywhere and keep working at a site that
//! can't reach the hub.
//!
//! The hub is the only one to change them. A site sends back one thing:
//! which one-time codes were used there, so they don't work elsewhere.
//! Sessions, API tokens and the activity log stay where they are.

use super::*;
use crate::auth::now_ns;
use sha2::{Digest, Sha256};

/// Where a site notes that its accounts are the hub's.
const FROM_HUB: &str = "accounts_from_hub";

/// Everything a site needs to know about who may do what.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct People {
    pub groups: BTreeMap<String, AclGroup>,
    /// Active accounts, by username.
    pub users: BTreeMap<String, Person>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub password_hash: String,
    pub callsign: String,
    pub created_ns: i64,
    pub groups: Vec<String>,
    pub permissions: Vec<String>,
    pub codes: Option<Codes>,
}

/// A row of `node_codes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Codes {
    pub totp_secret: Vec<u8>,
    pub totp_last: i64,
    pub backup_secret: Vec<u8>,
    pub backup_next: i64,
    pub created_ns: i64,
}

/// How far someone's codes are used up, without their secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsedCodes {
    pub username: String,
    /// Which secrets it is about: they may have been replaced since.
    pub totp: String,
    pub totp_last: i64,
    pub backup: String,
    pub backup_next: i64,
}

fn hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl People {
    /// Changes when anything in it does.
    pub fn version(&self) -> String {
        hex(&serde_json::to_vec(self).expect("plain values"))
    }
}

impl Codes {
    fn used(&self, username: &str) -> UsedCodes {
        UsedCodes {
            username: username.into(),
            totp: hex(&self.totp_secret),
            totp_last: self.totp_last,
            backup: hex(&self.backup_secret),
            backup_next: self.backup_next,
        }
    }
}

fn codes(db: &Connection, user: i64) -> Result<Option<Codes>> {
    Ok(db
        .query_row(
            "SELECT totp_secret, totp_last, backup_secret, backup_next, created_ns
             FROM node_codes WHERE user_id = ?1",
            [user],
            |r| {
                Ok(Codes {
                    totp_secret: r.get(0)?,
                    totp_last: r.get(1)?,
                    backup_secret: r.get(2)?,
                    backup_next: r.get(3)?,
                    created_ns: r.get(4)?,
                })
            },
        )
        .optional()?)
}

/// Take over what `u` says is used up. False if there was nothing new.
fn use_up(db: &Connection, u: &UsedCodes) -> Result<bool> {
    let id: Option<i64> = db
        .query_row(
            "SELECT id FROM users WHERE username = ?1",
            [&u.username],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(false) };
    let Some(have) = codes(db, id)? else {
        return Ok(false);
    };
    let now = have.used(&u.username);
    let mut n = 0;
    if u.totp == now.totp && u.totp_last > now.totp_last {
        n += db.execute(
            "UPDATE node_codes SET totp_last = ?2 WHERE user_id = ?1",
            [id, u.totp_last],
        )?;
    }
    if u.backup == now.backup && u.backup_next > now.backup_next {
        n += db.execute(
            "UPDATE node_codes SET backup_next = ?2 WHERE user_id = ?1",
            [id, u.backup_next],
        )?;
    }
    Ok(n > 0)
}

fn used_codes(db: &Connection) -> Result<Vec<UsedCodes>> {
    let mut out = Vec::new();
    for u in users(db)? {
        out.extend(codes(db, u.id)?.map(|c| c.used(&u.username)));
    }
    Ok(out)
}

fn replace(db: &Connection, p: &People) -> Result<()> {
    let used = used_codes(db)?;
    // Nobody signs up here: a group could then not be deleted.
    set_registration(
        db,
        &Registration {
            mode: SignUps::Closed,
            groups: Vec::new(),
            ..Default::default()
        },
    )?;
    for (name, g) in &p.groups {
        check_group_name(name)?;
        db.execute("INSERT OR IGNORE INTO groups (name) VALUES (?1)", [name])?;
        edit_group(
            db,
            name,
            &GroupEdit {
                description: Some(g.description.clone()),
                permissions: (name != ADMINS).then(|| g.permissions.clone()),
            },
        )?;
    }
    for g in groups(db)? {
        if !p.groups.contains_key(&g.name) && !BUILT_IN.contains(&g.name.as_str()) {
            delete_group(db, &g.name)?;
        }
    }
    for u in users(db)? {
        if !p.users.contains_key(&u.username) {
            db.execute("DELETE FROM users WHERE id = ?1", [u.id])?;
        }
    }
    for (name, u) in &p.users {
        crate::auth::check_username(name)?;
        let old: Option<(i64, String)> = db
            .query_row(
                "SELECT id, password_hash FROM users WHERE username = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let id = match old {
            Some((id, hash)) => {
                if hash != u.password_hash {
                    // As when it is changed here.
                    db.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
                }
                id
            }
            None => insert_user(
                db,
                name,
                &u.password_hash,
                Status::Active,
                false,
                u.created_ns,
            )?,
        };
        db.execute(
            "UPDATE users SET password_hash = ?2, callsign = ?3, status = ?4,
                 created_ns = ?5 WHERE id = ?1",
            params![
                id,
                u.password_hash,
                tidy(&u.callsign, 20),
                Status::Active.as_str(),
                u.created_ns
            ],
        )?;
        set_user_groups(db, id, &u.groups)?;
        set_user_perms(db, id, &u.permissions)?;
        db.execute("DELETE FROM node_codes WHERE user_id = ?1", [id])?;
        if let Some(c) = &u.codes {
            db.execute(
                "INSERT INTO node_codes
                 (user_id, totp_secret, totp_last, backup_secret, backup_next, created_ns)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    c.totp_secret,
                    c.totp_last,
                    c.backup_secret,
                    c.backup_next,
                    c.created_ns
                ],
            )?;
        }
    }
    // Used here, and the hub may not have heard yet.
    for u in &used {
        use_up(db, u)?;
    }
    if active_admins(db)? == 0 {
        return invalid("the hub has no active account in the admins group");
    }
    set_setting(db, "anonymous_seeded", "1")
}

impl AuthStore {
    /// This scanner's accounts, for its sites.
    pub fn people(&self) -> Result<People> {
        let db = self.db();
        let mut out = People {
            groups: acl(&db)?.groups,
            users: BTreeMap::new(),
        };
        for u in users(&db)? {
            if u.status != Status::Active {
                continue;
            }
            let password_hash = db.query_row(
                "SELECT password_hash FROM users WHERE id = ?1",
                [u.id],
                |r| r.get(0),
            )?;
            out.users.insert(
                u.username,
                Person {
                    password_hash,
                    callsign: u.callsign,
                    created_ns: u.created_ns,
                    groups: u.groups,
                    permissions: u.permissions,
                    codes: codes(&db, u.id)?,
                },
            );
        }
        Ok(out)
    }

    /// Which version of the hub's accounts this site has, if any.
    pub fn people_from_hub(&self) -> Result<Option<String>> {
        Ok(self
            .db()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [FROM_HUB],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Make this site's accounts the hub's. Accounts that only existed here
    /// are gone: the first time, a copy of the database from before is kept
    /// beside it (its path is returned).
    pub fn take_people(&self, p: &People) -> Result<Option<String>> {
        let first = self.people_from_hub()?.is_none();
        let backup = first
            .then(|| self.db().path().map(String::from))
            .flatten()
            .filter(|p| !p.is_empty())
            .map(|p| format!("{p}.before-hub-{}.bak", now_ns() / 1_000_000_000));
        if let Some(b) = &backup {
            self.db().execute("VACUUM INTO ?1", [b])?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // It has password hashes and code secrets.
                std::fs::set_permissions(b, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| AuthError::Invalid(format!("{b}: {e}")))?;
            }
        }
        self.change(|db| {
            replace(db, p)?;
            set_setting(db, FROM_HUB, &p.version())
        })?;
        Ok(backup)
    }

    pub fn used_codes(&self) -> Result<Vec<UsedCodes>> {
        used_codes(&self.db())
    }

    /// Codes used at a site don't work here any more either.
    pub fn use_up_codes(&self, used: &[UsedCodes]) -> Result<()> {
        self.change(|db| {
            for u in used {
                use_up(db, u)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::otp::{
        Outcome,
        tests::{clock, totp},
    };

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn a_site_takes_the_hubs_accounts() {
        let hub = AuthStore::in_memory().unwrap();
        let admin = hub
            .create_admin("masen", "correct horse battery", 1)
            .unwrap();
        hub.create_group(
            "net-control",
            &GroupEdit {
                description: Some("Runs nets".into()),
                permissions: Some(vec!["node.codes".into(), "nets.edit".into()]),
            },
        )
        .unwrap();
        let ann = hub
            .create_user("ann", "another long one", &["net-control".into()], 1)
            .unwrap();
        let secret = [7u8; 20];
        let backups = hub
            .set_codes(ann, &secret, &totp(&secret, NOW), NOW * 1_000_000_000)
            .unwrap()
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let site = AuthStore::open(&dir.path().join("auth.sqlite")).unwrap();
        // ids differ from the hub's
        site.create_admin("local", "only at the site", 1).unwrap();
        let masen = site.create_admin("masen", "old password", 1).unwrap();
        site.create_group("old", &GroupEdit::default()).unwrap();
        let session = site.create_session(masen, 5).unwrap();

        let p = hub.people().unwrap();
        let sent: People = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(sent.version(), p.version());
        let backup = site.take_people(&sent).unwrap().expect("kept the old one");
        assert!(std::path::Path::new(&backup).exists());
        assert_eq!(site.people_from_hub().unwrap(), Some(p.version()));
        assert_eq!(site.people().unwrap(), p);
        assert!(
            site.session(&session.secret, 6).unwrap().is_none(),
            "new password"
        );
        assert!(
            site.verify_password("masen", "correct horse battery")
                .unwrap()
                .is_some()
        );
        assert_eq!(
            site.verify_password("local", "only at the site").unwrap(),
            None
        );

        // The same again keeps sessions, and makes no second backup.
        let session = site.create_session(masen, 5).unwrap();
        assert_eq!(site.take_people(&sent).unwrap(), None);
        assert!(site.session(&session.secret, 6).unwrap().is_some());

        // A code used at the site is used up at the hub, once it hears.
        let c = clock(NOW);
        assert!(matches!(
            site.use_code(&backups[0], &c).unwrap(),
            Outcome::Right { .. }
        ));
        site.take_people(&sent).unwrap();
        assert_eq!(
            site.use_code(&backups[0], &c).unwrap(),
            Outcome::Wrong,
            "still used up"
        );
        hub.use_up_codes(&site.used_codes().unwrap()).unwrap();
        assert_eq!(hub.use_code(&backups[0], &c).unwrap(), Outcome::Wrong);
        assert!(matches!(
            hub.use_code(&backups[1], &c).unwrap(),
            Outcome::Right { .. }
        ));
        // A new list is not used up by what is known of the old one.
        let fresh = hub.new_backup_codes(ann).unwrap().unwrap();
        hub.use_up_codes(&site.used_codes().unwrap()).unwrap();
        assert!(matches!(
            hub.use_code(&fresh[0], &c).unwrap(),
            Outcome::Right { .. }
        ));

        // Gone at the hub, gone at the site.
        hub.delete_user(ann).unwrap();
        hub.delete_group("net-control").unwrap();
        site.take_people(&hub.people().unwrap()).unwrap();
        assert_eq!(site.people().unwrap(), hub.people().unwrap());
        assert_ne!(admin, masen);
    }

    #[test]
    fn a_hub_without_admins_is_refused() {
        let hub = AuthStore::in_memory().unwrap();
        let site = AuthStore::in_memory().unwrap();
        site.create_admin("masen", "correct horse battery", 1)
            .unwrap();
        assert!(site.take_people(&hub.people().unwrap()).is_err());
        assert_eq!(site.people().unwrap().users.len(), 1);
    }
}
