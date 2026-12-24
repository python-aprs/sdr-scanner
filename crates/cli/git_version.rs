// The program's version and its releases, from the git tags (`v1.2.0`,
// or `v1.2` for short).
// Part of build.rs, and of the crate's tests.

use std::path::Path;
use std::process::Command;

pub struct GitVersion {
    /// `1.2.0` on the tag itself, `1.2.0+5.g1a2b3c4` five commits after it,
    /// with `dirty` added when the source had changes that weren't committed.
    pub version: String,
    /// The releases HEAD contains, oldest first, as JSON for
    /// `scanner_web::news::Tag`.
    pub releases: String,
}

pub fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| text.trim().to_string())
}

/// What a tag's version sorts by: its numbers, then releases after their
/// candidates (`v1.2.0-rc.1`). `None` for a tag that is no version.
type Key = ([u64; 3], bool, String);
fn key(tag: &str) -> Option<Key> {
    let v = tag.strip_prefix('v')?;
    let (numbers, pre) = v.split_once('-').unwrap_or((v, ""));
    let mut n: Vec<u64> = numbers
        .split('.')
        .map(|n| n.parse().ok())
        .collect::<Option<_>>()?;
    if n.len() < 3 {
        n.resize(3, 0);
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-';
    if !pre.chars().all(plain) || v.ends_with('-') {
        return None;
    }
    Some((n.try_into().ok()?, pre.is_empty(), pre.to_string()))
}

/// The version tags among `lines` (a tag, and maybe more after a space),
/// oldest version first.
fn versions(lines: &str) -> Vec<&str> {
    let tag = |l: &&str| l.split(' ').next().and_then(key);
    let mut l: Vec<&str> = lines.lines().filter(|l| tag(l).is_some()).collect();
    l.sort_by_key(tag);
    l
}

/// The pull request a commit on main merged, from GitHub's subject lines.
fn pull_request(subject: &str) -> Option<u32> {
    let n = match subject.strip_prefix("Merge pull request #") {
        Some(rest) => rest.split(' ').next()?,
        None => subject.strip_suffix(')')?.rsplit_once("(#")?.1,
    };
    n.parse().ok()
}

fn version(repo: &Path) -> Option<String> {
    let sha = git(repo, &["rev-parse", "--short=7", "HEAD"])?;
    // Only what goes into the program counts.
    let source = ["crates", "Cargo.toml", "Cargo.lock"];
    let mut status = vec!["status", "--porcelain", "--untracked-files=no", "--"];
    status.extend(source);
    let dirty = git(repo, &status).is_none_or(|s| !s.is_empty());
    let here = git(repo, &["tag", "--points-at", "HEAD"]).unwrap_or_default();
    let (base, mut extra) = if let Some(tag) = versions(&here).last() {
        (tag[1..].to_string(), Vec::new())
    } else {
        let merged = git(repo, &["tag", "--merged", "HEAD"]).unwrap_or_default();
        match versions(&merged).last() {
            Some(tag) => {
                let since = format!("{tag}..HEAD");
                let n = git(repo, &["rev-list", "--count", &since])?;
                (tag[1..].to_string(), vec![n, format!("g{sha}")])
            }
            None => ("0.0.0-dev".to_string(), vec![format!("g{sha}")]),
        }
    };
    if dirty {
        extra.push("dirty".into());
    }
    let plus = if extra.is_empty() { "" } else { "+" };
    Some(format!("{base}{plus}{}", extra.join(".")))
}

fn releases(repo: &Path) -> Option<String> {
    let whole = git(repo, &["rev-parse", "--is-shallow-repository"])? == "false";
    let format = "--format=%(refname:short) %(creatordate:unix)";
    let tags = git(repo, &["tag", "--merged", "HEAD", format])?;
    let mut before = Vec::new();
    let mut out = Vec::new();
    for line in versions(&tags) {
        let (tag, released_s) = line.split_once(' ')?;
        if tag.contains('-') {
            continue;
        }
        let prs = if whole {
            let mut log = vec!["log", "--format=%s", tag, "--not"];
            log.extend(&before);
            let prs: Vec<u32> = git(repo, &log)?.lines().filter_map(pull_request).collect();
            format!("{prs:?}")
        } else {
            "null".into()
        };
        let version = &tag[1..];
        out.push(format!(
            r#"{{"version":"{version}","released_s":{released_s},"prs":{prs}}}"#
        ));
        before.push(tag);
    }
    Some(format!("[{}]", out.join(",")))
}

pub fn read(repo: &Path) -> GitVersion {
    GitVersion {
        version: version(repo).unwrap_or_else(|| "0.0.0-dev".into()),
        releases: releases(repo).unwrap_or_else(|| "[]".into()),
    }
}
