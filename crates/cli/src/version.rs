//! Which version this is, from the git tags at build time (see
//! `git_version.rs`).

use anyhow::{Result, bail};
use scanner_web::news::{self, Build};

pub const VERSION: &str = env!("SCANNER_VERSION");

pub fn build() -> Build {
    Build {
        version: VERSION.into(),
        tags: serde_json::from_str(env!("SCANNER_RELEASES")).expect("written by build.rs"),
    }
}

/// `scanner news`
pub fn news(release: Option<&str>) -> Result<()> {
    let build = build();
    let releases = news::by_release(news::entries(), &build.tags);
    let found = match release {
        Some(v) => releases
            .iter()
            .find(|r| r.version == Some(v.trim_start_matches('v'))),
        None => releases.first(),
    };
    let Some(r) = found else {
        bail!("this build ({VERSION}) knows no such release");
    };
    print!("{}", r.markdown());
    Ok(())
}

#[cfg(test)]
#[path = "../git_version.rs"]
mod git_version;

#[cfg(test)]
mod tests {
    use super::git_version::read;
    use scanner_web::news::Tag;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(ok.status.success(), "{args:?}: {ok:?}");
    }

    fn commit(dir: &Path, message: &str) {
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    }

    #[test]
    fn versions_and_releases_come_from_tags() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = &tmp.path().join("repo");
        std::fs::create_dir_all(dir.join("crates")).unwrap();
        let version = || read(dir).version;
        let tags = || -> Vec<Tag> { serde_json::from_str(&read(dir).releases).unwrap() };
        git(dir, &["init", "-q"]);
        std::fs::write(dir.join("crates/a"), "a").unwrap();
        git(dir, &["add", "."]);
        commit(dir, "Merge pull request #1 from x/y");
        assert!(version().starts_with("0.0.0-dev+g"), "{}", version());

        git(dir, &["tag", "v1.0.0-rc.1"]);
        assert_eq!(version(), "1.0.0-rc.1");
        assert!(tags().is_empty(), "a release candidate is no release");
        git(dir, &["tag", "v1.0.0"]);
        git(dir, &["tag", "vnext"]);
        assert_eq!(version(), "1.0.0");
        std::fs::write(dir.join("crates/a"), "b").unwrap();
        assert_eq!(version(), "1.0.0+dirty");

        git(dir, &["checkout", "-q", "crates/a"]);
        commit(dir, "Fix a thing (#12)");
        commit(dir, "Mention #13 in passing");
        assert!(version().starts_with("1.0.0+2.g"), "{}", version());
        git(dir, &["tag", "-a", "v1.10.0", "-m", "Ten"]);
        commit(dir, "Merge pull request #14 from x/z");
        git(dir, &["tag", "v1.9.0", "HEAD~1"]);
        let t = tags();
        let seen: Vec<_> = t
            .iter()
            .map(|t| (t.version.as_str(), t.prs.clone().unwrap()))
            .collect();
        assert_eq!(
            seen,
            [("1.0.0", vec![1]), ("1.9.0", vec![12]), ("1.10.0", vec![])]
        );
        assert!(t[0].released_s > 1_700_000_000);

        // Without the history, which pull requests a tag has isn't known.
        git(dir, &["tag", "v2.0.0"]);
        let from = format!("file://{}", dir.display());
        let args = ["clone", "-q", "--depth=1", "--branch=v2.0.0", &from, "s"];
        git(tmp.path(), &args);
        let r = read(&tmp.path().join("s"));
        assert_eq!(r.version, "2.0.0");
        let t: Vec<Tag> = serde_json::from_str(&r.releases).unwrap();
        assert_eq!((t.len(), &t[0].prs), (1, &None));
    }

    #[test]
    fn a_tag_may_leave_out_the_last_numbers() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q"]);
        std::fs::create_dir(dir.join("crates")).unwrap();
        commit(dir, "Merge pull request #1 from x/y");
        git(dir, &["tag", "v1.0"]);
        assert_eq!(read(dir).version, "1.0");
        commit(dir, "Merge pull request #2 from x/z");
        assert!(read(dir).version.starts_with("1.0+1.g"));
        git(dir, &["tag", "v1.0.1"]);
        assert_eq!(read(dir).version, "1.0.1");
        let t: Vec<Tag> = serde_json::from_str(&read(dir).releases).unwrap();
        let seen: Vec<_> = t.iter().map(|t| (&*t.version, t.prs.clone())).collect();
        assert_eq!(seen, [("1.0", Some(vec![1])), ("1.0.1", Some(vec![2]))]);
    }

    #[test]
    fn without_git_the_version_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let r = read(dir.path());
        assert_eq!((&*r.version, &*r.releases), ("0.0.0-dev", "[]"));
    }
}
