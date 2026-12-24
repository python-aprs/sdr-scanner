//! What's new, by release. The entries are written by hand in
//! `crates/web/news.toml`; which release each came with is worked out from
//! the git tags the program was built with ([`Build`]), so making a release
//! changes no file.

use crate::AppState;
use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// What git said when the program was built.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Build {
    /// `1.2.0`, or `1.2.0+5.g1a2b3c4` for five commits after it.
    pub version: String,
    /// The releases it contains, oldest first.
    pub tags: Vec<Tag>,
}

/// A release tag.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Tag {
    /// Without the `v`.
    pub version: String,
    /// When it was tagged, Unix seconds.
    pub released_s: i64,
    /// The pull requests merged since the release before it. `None` if the
    /// history wasn't there to look at (a shallow clone).
    pub prs: Option<Vec<u32>>,
}

/// An entry of `news.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// `YYYY-MM-DD`.
    pub date: String,
    pub title: String,
    pub text: String,
    pub prs: Vec<u32>,
    /// A section of the Help page.
    pub help: Option<String>,
    #[serde(default)]
    pub admin: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Release<'a> {
    /// `None` for what is in no release yet.
    pub version: Option<&'a str>,
    pub released_s: Option<i64>,
    pub news: Vec<&'a Entry>,
}

fn parse(text: &str) -> Result<Vec<Entry>, toml::de::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        news: Vec<Entry>,
    }
    toml::from_str::<File>(text).map(|f| f.news)
}

/// All entries, newest first.
pub fn entries() -> &'static [Entry] {
    static E: OnceLock<Vec<Entry>> = OnceLock::new();
    E.get_or_init(|| parse(include_str!("../news.toml")).expect("news.toml is tested"))
}

/// The date of the newest entry.
pub(crate) fn latest() -> &'static str {
    entries().first().map_or("", |e| &e.date)
}

/// The day (UTC) of a time, as entries write it.
fn day(unix_s: i64) -> String {
    jiff::Timestamp::from_second(unix_s)
        .map(|t| t.strftime("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Which of `tags` an entry came with: the first that has all of its pull
/// requests, or `None` if none does. A tag whose pull requests aren't known
/// takes what is no newer than itself.
fn came_with(e: &Entry, tags: &[Tag]) -> Option<usize> {
    let mut left = e.prs.clone();
    tags.iter().position(|t| match &t.prs {
        Some(prs) => {
            left.retain(|p| !prs.contains(p));
            left.is_empty()
        }
        None => e.date <= day(t.released_s),
    })
}

/// `entries` by release, newest first. What is in no release yet comes
/// first, if there is any.
pub fn by_release<'a>(entries: &'a [Entry], tags: &'a [Tag]) -> Vec<Release<'a>> {
    let mut out: Vec<Release> = tags
        .iter()
        .map(|t| Release {
            version: Some(&t.version),
            released_s: Some(t.released_s),
            news: Vec::new(),
        })
        .collect();
    out.push(Release {
        version: None,
        released_s: None,
        news: Vec::new(),
    });
    for e in entries {
        out[came_with(e, tags).unwrap_or(tags.len())].news.push(e);
    }
    if out[tags.len()].news.is_empty() {
        out.pop();
    }
    out.reverse();
    out
}

impl Release<'_> {
    /// As the text of a GitHub release.
    pub fn markdown(&self) -> String {
        if self.news.is_empty() {
            return "Fixes and changes behind the scenes.\n".into();
        }
        self.news
            .iter()
            .map(|e| {
                let prs: Vec<String> = e.prs.iter().map(|p| format!("#{p}")).collect();
                format!("- **{}** ({}): {}\n", e.title, prs.join(", "), e.text)
            })
            .collect()
    }
}

#[derive(Serialize)]
pub(crate) struct News {
    version: String,
    releases: serde_json::Value,
}

/// `GET /api/v1/news`
pub(crate) async fn whats_new(State(s): State<AppState>) -> Json<News> {
    Json(News {
        version: s.build.version.clone(),
        releases: serde_json::json!(by_release(entries(), &s.build.tags)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(date: &str, prs: &[u32]) -> Entry {
        Entry {
            date: date.into(),
            title: format!("T{}", prs[0]),
            text: "Text.".into(),
            prs: prs.into(),
            help: None,
            admin: false,
        }
    }

    fn tag(version: &str, released_s: i64, prs: Option<&[u32]>) -> Tag {
        Tag {
            version: version.into(),
            released_s,
            prs: prs.map(Into::into),
        }
    }

    fn shape<'a>(r: &'a [Release]) -> Vec<(Option<&'a str>, Vec<u32>)> {
        r.iter()
            .map(|r| (r.version, r.news.iter().map(|e| e.prs[0]).collect()))
            .collect()
    }

    #[test]
    fn the_file_is_well_formed() {
        let e = parse(include_str!("../news.toml")).unwrap();
        assert!(e.is_sorted_by(|a, b| a.date >= b.date), "newest first");
        let help = include_str!("../ui/js/12-help.js");
        for e in &e {
            assert!(e.date.parse::<jiff::civil::Date>().is_ok(), "{}", e.title);
            assert!(!e.prs.is_empty(), "{}", e.title);
            if let Some(id) = &e.help {
                assert!(help.contains(&format!("id: '{id}'")), "no section {id}");
            }
        }
    }

    #[test]
    fn entries_go_with_the_first_tag_that_has_their_pull_requests() {
        let e = [
            entry("2026-12-30", &[9]),
            entry("2026-12-29", &[4, 7]),
            entry("2026-12-28", &[3]),
        ];
        let tags = [
            tag("1.0.0", 0, Some(&[1, 3, 4])),
            tag("1.0.1", 1, Some(&[5])),
            tag("1.1.0", 2, Some(&[7])),
        ];
        assert_eq!(
            shape(&by_release(&e, &tags)),
            [
                (None, vec![9]),
                (Some("1.1.0"), vec![4]),
                (Some("1.0.1"), vec![]),
                (Some("1.0.0"), vec![3]),
            ]
        );
        // Everything released: no heading for the rest.
        assert_eq!(by_release(&e[2..], &tags)[0].version, Some("1.1.0"));
        // Before the first release.
        assert_eq!(shape(&by_release(&e, &[])), [(None, vec![9, 4, 3])]);
    }

    #[test]
    fn without_history_the_dates_decide() {
        let e = [entry("2026-12-25", &[2]), entry("2026-12-24", &[1])];
        // 2026-12-24 12:00 UTC.
        let tags = [tag("1.0.0", 1_798_113_600, None)];
        assert_eq!(
            shape(&by_release(&e, &tags)),
            [(None, vec![2]), (Some("1.0.0"), vec![1])]
        );
    }

    #[test]
    fn release_notes_name_the_pull_requests() {
        let e = [entry("2026-12-25", &[2, 3])];
        assert_eq!(
            by_release(&e, &[])[0].markdown(),
            "- **T2** (#2, #3): Text.\n"
        );
    }
}
