//! The sites a hub knows, in its accounts database.

use crate::auth::{AuthError, AuthStore, Result, random_secret, sha256_hex};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

/// The accounts database's seventh migration.
pub(crate) const V7: &str = "
CREATE TABLE sites (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL,
    key_hash TEXT NOT NULL UNIQUE,
    created_ns INTEGER NOT NULL,
    last_seen_ns INTEGER
);
";

/// Marks a site's key, as `scn_` does an API token.
const KEY_PREFIX: &str = "scnsite_";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SiteRow {
    /// In addresses: lowercase letters, digits and dashes.
    pub name: String,
    /// What people see.
    pub label: String,
    pub last_seen_ns: Option<i64>,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<SiteRow> {
    Ok(SiteRow {
        name: r.get(0)?,
        label: r.get(1)?,
        last_seen_ns: r.get(2)?,
    })
}

const SITES: &str = "SELECT name, label, last_seen_ns FROM sites";

fn check_name(name: &str) -> Result<()> {
    let ok = (1..=32).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(AuthError::Invalid(
            "a site's name is 1-32 lowercase letters, digits or dashes".into(),
        ))
    }
}

impl AuthStore {
    /// Add a site, or give one that exists a new key (the old one stops
    /// working). The key is not kept: it goes to the site.
    pub fn add_site(&self, name: &str, label: &str, now: i64) -> Result<String> {
        check_name(name)?;
        let label: String = label.split_whitespace().collect::<Vec<_>>().join(" ");
        let label = if label.is_empty() { name } else { &label };
        if label.chars().count() > 60 || label.chars().any(char::is_control) {
            return Err(AuthError::Invalid("that label is too long".into()));
        }
        let key = format!("{KEY_PREFIX}{}", random_secret());
        self.db().execute(
            "INSERT INTO sites (name, label, key_hash, created_ns) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (name) DO UPDATE SET label = ?2, key_hash = ?3",
            params![name, label, sha256_hex(&key), now],
        )?;
        Ok(key)
    }

    pub fn sites(&self) -> Result<Vec<SiteRow>> {
        let db = self.db();
        let mut st = db.prepare_cached(&format!("{SITES} ORDER BY label COLLATE NOCASE"))?;
        let rows = st.query_map([], row)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// The site with this key.
    pub fn site_by_key(&self, key: &str) -> Result<Option<SiteRow>> {
        Ok(self
            .db()
            .query_row(
                &format!("{SITES} WHERE key_hash = ?1"),
                [sha256_hex(key)],
                row,
            )
            .optional()?)
    }

    pub fn site_seen(&self, name: &str, now: i64) -> Result<()> {
        self.db().execute(
            "UPDATE sites SET last_seen_ns = ?2 WHERE name = ?1",
            params![name, now],
        )?;
        Ok(())
    }

    /// Forget a site. False if there was none.
    pub fn delete_site(&self, name: &str) -> Result<bool> {
        let n = self
            .db()
            .execute("DELETE FROM sites WHERE name = ?1", [name])?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_known_by_its_newest_key() {
        let a = AuthStore::in_memory().unwrap();
        let old = a.add_site("hill", "The  hill", 1).unwrap();
        let new = a.add_site("hill", "The hill", 2).unwrap();
        assert_eq!(a.site_by_key(&old).unwrap(), None);
        assert_eq!(a.site_by_key(&new).unwrap().unwrap().label, "The hill");
        assert_eq!(a.sites().unwrap().len(), 1);
        for bad in ["", "../x", "A", "a b", "-a", "a/b"] {
            assert!(a.add_site(bad, "x", 1).is_err(), "{bad}");
        }
        assert!(a.delete_site("hill").unwrap());
        assert_eq!(a.site_by_key(&new).unwrap(), None);
    }
}
