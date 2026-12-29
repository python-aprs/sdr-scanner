//! Permissions: what a caller may see and do.
//!
//! A permission is a dotted key such as `recordings.view`. [`CATALOG`] lists
//! the ones this scanner checks, for the web UI and the docs. The accounts
//! database keeps keys it doesn't know (a node command another scanner has,
//! say), so one access file can serve several scanners.
//!
//! Everyone has the `anonymous` group's permissions. An account adds those
//! of its groups and its own (see [`crate::accounts`]). There is no "deny":
//! signing in never takes anything away.

use serde::Serialize;
use std::collections::BTreeSet;

/// Every permission, present and future. Only the `admins` group has it.
pub const ALL: &str = "*";

pub const LIVE_VIEW: &str = "live.view";
pub const LIVE_LISTEN: &str = "live.listen";
pub const RECORDINGS_VIEW: &str = "recordings.view";
pub const RECORDINGS_PLAY: &str = "recordings.play";
pub const RECORDINGS_STAR: &str = "recordings.star";
pub const RECORDINGS_DELETE: &str = "recordings.delete";
pub const NETS_VIEW: &str = "nets.view";
pub const NETS_EDIT: &str = "nets.edit";
pub const TONES_VIEW: &str = "tones.view";
pub const DTMF_VIEW: &str = "dtmf.view";
pub const TRANSCRIPTS_VIEW: &str = "transcripts.view";
pub const TRANSCRIPTS_REQUEST: &str = "transcripts.request";
pub const SUMMARIES_REQUEST: &str = "summaries.request";
pub const DATA_VIEW: &str = "data.view";
pub const PACKETS_VIEW: &str = "packets.view";
pub const WINLINK_VIEW: &str = "winlink.view";
pub const FT8_VIEW: &str = "ft8.view";
pub const CHANNELS_VIEW: &str = "channels.view";
pub const CHANNELS_COMMENT: &str = "channels.comment";
pub const CHANNELS_LABEL: &str = "channels.label";
pub const CHANNELS_EDIT: &str = "channels.edit";
pub const NODE_VIEW: &str = "node.view";
pub const NODE_CODES: &str = "node.codes";
pub const ACCOUNT_TOKENS: &str = "account.tokens";
pub const BUDGET_EXEMPT: &str = "budget.exempt";
pub const ADMIN_STORAGE: &str = "admin.storage";
pub const ADMIN_TRAFFIC: &str = "admin.traffic";
pub const ADMIN_AUDIT: &str = "admin.audit";
pub const ADMIN_TOKENS: &str = "admin.tokens";
pub const ADMIN_USERS: &str = "admin.users";
pub const ADMIN_SITES: &str = "admin.sites";

/// One permission, as the web UI lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Info {
    pub key: String,
    pub section: &'static str,
    pub label: String,
    pub detail: String,
}

/// `(key, section, label, detail)`, in the order the web UI shows them.
pub const CATALOG: &[(&str, &str, &str, &str)] = &[
    (
        LIVE_VIEW,
        "Live",
        "See the Live tab",
        "Spectrum, waterfall and what is on the air now",
    ),
    (LIVE_LISTEN, "Live", "Listen live", "Live audio"),
    (
        RECORDINGS_VIEW,
        "Recordings",
        "See the Recordings tab",
        "The list and timeline, without sound",
    ),
    (
        RECORDINGS_PLAY,
        "Recordings",
        "Play recordings",
        "Play and download their audio",
    ),
    (
        RECORDINGS_STAR,
        "Recordings",
        "Star recordings",
        "Starred ones are never deleted for space",
    ),
    (
        RECORDINGS_DELETE,
        "Recordings",
        "Delete recordings",
        "For everyone, for good",
    ),
    (
        NETS_VIEW,
        "Nets",
        "See the Nets tab",
        "Regular nets and when each was heard. Its calls show only with the Recordings tab",
    ),
    (
        NETS_EDIT,
        "Nets",
        "Change nets",
        "Name, edit and delete them, for everyone. Transcribing one automatically takes asking for transcripts too",
    ),
    (
        TONES_VIEW,
        "Decoded",
        "See CTCSS and DCS tones",
        "On recordings, and the tone filter",
    ),
    (
        DTMF_VIEW,
        "Decoded",
        "See DTMF digits",
        "On recordings and the Node tab, and the DTMF filter",
    ),
    (
        TRANSCRIPTS_VIEW,
        "Decoded",
        "Read transcripts",
        "Speech to text, subtitles and QSO summaries",
    ),
    (
        TRANSCRIPTS_REQUEST,
        "Decoded",
        "Ask for transcripts",
        "Each one costs money and data",
    ),
    (
        SUMMARIES_REQUEST,
        "Decoded",
        "Ask for summaries",
        "Each one costs money",
    ),
    (
        DATA_VIEW,
        "Data",
        "See pictures",
        "Slow-scan TV, and other data that isn't listed here",
    ),
    (
        PACKETS_VIEW,
        "Data",
        "See packets",
        "Decoded AX.25 packets, APRS included",
    ),
    (
        WINLINK_VIEW,
        "Data",
        "Read Winlink mail",
        "Messages put back together from the packets",
    ),
    (FT8_VIEW, "Data", "See FT8", "Decoded FT8 messages"),
    (
        CHANNELS_VIEW,
        "Channels",
        "See the Channels tab",
        "Every watched channel, its notes and comments, lockouts and priorities",
    ),
    (
        CHANNELS_COMMENT,
        "Channels",
        "Comment on channels",
        "And delete their own comments",
    ),
    (
        CHANNELS_LABEL,
        "Channels",
        "Name and describe channels",
        "Names, callsigns, tones and notes, on unlisted frequencies too. Changes nothing about what is recorded, and can be undone",
    ),
    (
        CHANNELS_EDIT,
        "Channels",
        "Change channels",
        "Everything about them: add, remove, lock out and prioritize, load a list from a file, delete anyone's comments",
    ),
    (
        NODE_VIEW,
        "Node",
        "See the Node tab",
        "The AllStar node's links and activity",
    ),
    (
        NODE_CODES,
        "Node",
        "Have one-time codes",
        "To give node commands over the air. Everyone with codes makes a lucky guess likelier, so not for just anyone",
    ),
    (
        ACCOUNT_TOKENS,
        "Account",
        "Make API tokens",
        "For scripts, with no more than their owner's permissions",
    ),
    (
        BUDGET_EXEMPT,
        "Account",
        "No data limit",
        "Not held to the monthly data allowance visitors share",
    ),
    (
        ADMIN_STORAGE,
        "Administration",
        "See storage use",
        "Disk use and what was deleted for space",
    ),
    (
        ADMIN_TRAFFIC,
        "Administration",
        "See data use",
        "Data sent this month and before",
    ),
    (
        ADMIN_AUDIT,
        "Administration",
        "See the activity log",
        "Logins and changes, with addresses",
    ),
    (
        ADMIN_TOKENS,
        "Administration",
        "Manage everyone's API tokens",
        "See and revoke them",
    ),
    (
        ADMIN_USERS,
        "Administration",
        "Manage users and groups",
        "Can only hand out permissions they have themselves",
    ),
    (
        ADMIN_SITES,
        "Administration",
        "Manage sites",
        "The other scanners used through this one. Adding one takes the admins group",
    ),
];

/// The catalog, for the web UI.
pub fn catalog() -> Vec<Info> {
    CATALOG
        .iter()
        .map(|&(key, section, label, detail)| Info {
            key: key.into(),
            section,
            label: label.into(),
            detail: detail.into(),
        })
        .collect()
}

/// Whether `key` could be a permission: lowercase words joined by dots.
/// [`ALL`] is not, so nothing but the `admins` group can be given it.
pub fn valid_key(key: &str) -> bool {
    key.len() <= 64
        && key.split('.').count() >= 2
        && key.split('.').all(|w| {
            !w.is_empty()
                && w.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
        })
}

/// A set of permissions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Perms(BTreeSet<String>);

impl Perms {
    pub fn all() -> Self {
        [ALL.to_string()].into_iter().collect()
    }

    pub fn has(&self, key: &str) -> bool {
        self.is_all() || self.0.contains(key)
    }

    pub fn has_any(&self, keys: &[&str]) -> bool {
        keys.iter().any(|k| self.has(k))
    }

    pub fn is_all(&self) -> bool {
        self.0.contains(ALL)
    }

    /// Whether this holds everything `other` does.
    pub fn covers(&self, other: &Perms) -> bool {
        self.is_all() || other.0.is_subset(&self.0)
    }

    /// What both hold.
    pub fn and(&self, other: &Perms) -> Perms {
        if self.is_all() {
            other.clone()
        } else if other.is_all() {
            self.clone()
        } else {
            Perms(self.0.intersection(&other.0).cloned().collect())
        }
    }

    /// What one holds and the other doesn't.
    pub fn changed(&self, other: &Perms) -> Perms {
        Perms(self.0.symmetric_difference(&other.0).cloned().collect())
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|s| s.as_str())
    }

    /// The keys, with [`ALL`] spelled out as everything in `catalog`.
    pub fn expand(&self, catalog: &[Info]) -> Vec<String> {
        if self.is_all() {
            catalog.iter().map(|i| i.key.clone()).collect()
        } else {
            self.0.iter().cloned().collect()
        }
    }
}

impl FromIterator<String> for Perms {
    fn from_iter<T: IntoIterator<Item = String>>(it: T) -> Self {
        Perms(it.into_iter().collect())
    }
}

impl<'a> FromIterator<&'a str> for Perms {
    fn from_iter<T: IntoIterator<Item = &'a str>>(it: T) -> Self {
        it.into_iter().map(String::from).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_keys_are_valid_and_unique() {
        let keys: BTreeSet<&str> = CATALOG.iter().map(|c| c.0).collect();
        assert_eq!(keys.len(), CATALOG.len());
        for k in keys {
            assert!(valid_key(k), "{k}");
        }
        for bad in ["*", "live", "live.*", "Live.view", "live..view", ""] {
            assert!(!valid_key(bad), "{bad}");
        }
    }

    #[test]
    fn sets_combine() {
        let some: Perms = [LIVE_VIEW, NODE_VIEW].into_iter().collect();
        let live: Perms = [LIVE_VIEW].into_iter().collect();
        assert!(Perms::all().has("node.run.anything"));
        assert!(Perms::all().covers(&some) && some.covers(&live) && !live.covers(&some));
        assert!(!some.covers(&Perms::all()));
        assert_eq!(some.and(&live), live);
        assert_eq!(Perms::all().and(&live), live);
        assert_eq!(live.and(&Perms::all()), live);
        assert_eq!(some.changed(&live), [NODE_VIEW].into_iter().collect());
        assert_eq!(Perms::all().expand(&catalog()).len(), CATALOG.len());
    }
}
