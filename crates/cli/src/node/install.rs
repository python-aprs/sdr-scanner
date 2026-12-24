//! `scanner node install`: put a node's configuration and scripts on its
//! machine, from the repository (`tools/allstar/install.toml` says what).
//!
//! It shows what would change, and changes it with `--apply`, keeping a copy
//! of every file it replaces. It restarts and enables nothing: a node may be
//! on the air, so that is left to whoever runs it.

use super::conf::Conf;
use anyhow::{Context, Result, bail};
use scanner_web::node::file::NodeFile;
use scanner_web::node::render;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use toml::Value;

#[derive(clap::Args)]
pub struct InstallArgs {
    /// The files of this machine's nodes, in the repository's
    /// `tools/allstar/nodes`.
    #[arg(required = true)]
    node: Vec<PathBuf>,
    /// Change things. Without it, only show what would change.
    #[arg(long)]
    apply: bool,
    /// Passwords, as NAME=value lines: SCANNER_AMI_SECRET and, to register a
    /// node, NODE_<number>_PASSWORD. Those not in it stay as they are set.
    #[arg(long, default_value = "/etc/scanner/secrets")]
    secrets: PathBuf,
    /// Where the files that are replaced go.
    #[arg(long, default_value = "/var/backups/scanner-node")]
    backups: PathBuf,
    /// Install under this folder instead, to look at the result.
    #[arg(long, default_value = "/")]
    root: PathBuf,
}

/// One part of install.toml, which explains these.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Part {
    packages: Vec<String>,
    units: Vec<String>,
    files: Vec<Item>,
    once: Vec<Item>,
    asterisk: toml::Table,
    replace: Vec<[String; 3]>,
    lines: Vec<[String; 2]>,
    refuse_if: Option<PathBuf>,
}

/// Where from, where to, its mode and, if not root's, `user:group`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Item {
    Root([String; 3]),
    Owned([String; 4]),
}

impl Item {
    fn parts(&self) -> (&str, &str, &str, Option<&str>) {
        match self {
            Item::Root([from, to, mode]) => (from, to, mode, None),
            Item::Owned([from, to, mode, owner]) => (from, to, mode, Some(owner)),
        }
    }
}

/// A file as it should be.
struct Wanted {
    text: String,
    /// As it is, `None` if there is none.
    old: Option<String>,
    /// `None`: as it is.
    mode: Option<u32>,
    owner: Option<String>,
}

struct Plan {
    root: PathBuf,
    files: BTreeMap<PathBuf, Wanted>,
    notes: Vec<String>,
    secrets: BTreeMap<String, String>,
}

/// What a node's file has to fill in.
struct Names(Vec<(&'static str, String)>);

impl Names {
    fn of(n: &NodeFile, all: &[NodeFile]) -> Names {
        let nodes: Vec<&str> = all.iter().map(|n| n.number.as_str()).collect();
        let mut v = vec![("@node@", n.number.clone()), ("@nodes@", nodes.join(" "))];
        if !n.callsign.is_empty() {
            v.push(("@callsign@", n.callsign.clone()));
        }
        v.extend(n.time_zone.clone().map(|z| ("@time_zone@", z)));
        Names(v)
    }

    fn fill(&self, s: &str) -> Result<String> {
        let mut s = s.to_string();
        for (name, value) in &self.0 {
            s = s.replace(name, value);
        }
        for (name, key) in [("@callsign@", "callsign"), ("@time_zone@", "time_zone")] {
            if s.contains(name) {
                bail!("the node's file needs a {key}");
            }
        }
        Ok(s)
    }
}

impl Plan {
    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }

    /// The file as planned so far.
    fn file(&mut self, p: &str) -> Result<Option<&mut Wanted>> {
        let path = self.path(p);
        if !self.files.contains_key(&path) {
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e).with_context(|| path.display().to_string()),
            };
            let w = Wanted {
                old: Some(text.clone()),
                text,
                mode: None,
                owner: None,
            };
            self.files.insert(path.clone(), w);
        }
        Ok(self.files.get_mut(&path))
    }

    fn whole(&mut self, to: &str, text: String, mode: &str, owner: Option<&str>) -> Result<()> {
        let mode = u32::from_str_radix(mode, 8).with_context(|| format!("{to}: mode {mode}"))?;
        let old = self.file(to)?.and_then(|w| w.old.clone());
        let w = Wanted {
            text,
            old,
            mode: Some(mode),
            // Another folder may not know the users.
            owner: owner
                .filter(|_| self.root == Path::new("/"))
                .map(String::from),
        };
        self.files.insert(self.path(to), w);
        Ok(())
    }

    fn item(&mut self, i: &Item, from: &Path, names: &Names, once: bool) -> Result<()> {
        let (name, to, mode, owner) = i.parts();
        let to = match to.ends_with('/') {
            true => format!("{to}{}", name.rsplit('/').next().unwrap_or(name)),
            false => to.into(),
        };
        if once && self.path(&to).exists() {
            return Ok(());
        }
        if once {
            self.notes.push(format!("Fill in {to}."));
        }
        let path = from.join(name);
        let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let text = names.fill(&text).with_context(|| name.to_string())?;
        self.whole(&to, text, mode, owner)
    }

    /// A value with its secrets, or the name of one that isn't known.
    fn secret(&self, s: &str) -> std::result::Result<String, String> {
        let mut out = String::new();
        let mut rest = s;
        while let Some((before, after)) = rest.split_once("@secret:") {
            let (name, after) = after.split_once('@').ok_or("(unfinished)")?;
            out += before;
            out += self.secrets.get(name).ok_or(name)?;
            rest = after;
        }
        Ok(out + rest)
    }

    /// Change settings in Asterisk's files.
    fn asterisk(&mut self, files: &toml::Table, names: &Names) -> Result<()> {
        for (file, sections) in files {
            let path = format!("/etc/asterisk/{file}");
            let sections = sections.as_table().context("sections go under a file")?;
            let Some(w) = self.file(&path)? else {
                self.notes
                    .push(format!("There is no {path}: is AllStarLink installed?"));
                continue;
            };
            let mut conf = Conf::new(&w.text);
            for (section, keys) in sections {
                let section = names.fill(section)?;
                let keys = match keys {
                    Value::Boolean(false) => {
                        conf.remove(&section);
                        continue;
                    }
                    Value::Table(t) => t,
                    _ => bail!("{file}: [{section}] is false or its settings"),
                };
                // Includes come last, to override the rest.
                let (last, first): (Vec<_>, Vec<_>) =
                    keys.iter().partition(|(k, _)| k.starts_with('#'));
                for (key, value) in first.into_iter().chain(last) {
                    let key = names.fill(key)?;
                    let at = || format!("{file}: [{section}] {key}");
                    match value {
                        Value::Boolean(false) => conf.unset(&section, &key),
                        Value::Array(items) => {
                            for i in items {
                                let i = names.fill(&plain(i).with_context(at)?)?;
                                match self.secret(&i) {
                                    Ok(i) => conf.add(&section, &key, &i),
                                    Err(_) if conf.has(&section, &key, Some(&i)) => {}
                                    Err(s) => self.notes.push(unknown(&s, &at())),
                                }
                            }
                        }
                        v => {
                            let v = names.fill(&plain(v).with_context(at)?)?;
                            match self.secret(&v) {
                                // Others may include more there.
                                Ok(v) if key.starts_with('#') => conf.add(&section, &key, &v),
                                Ok(v) => conf.set(&section, &key, &v),
                                Err(_) if conf.has(&section, &key, None) => {}
                                Err(s) => self.notes.push(unknown(&s, &at())),
                            }
                        }
                    }
                }
            }
            let text = conf.text();
            if let Some(w) = self.file(&path)? {
                w.text = text;
            }
        }
        Ok(())
    }

    fn part(&mut self, p: &Part, from: &Path, n: &NodeFile, names: &Names) -> Result<()> {
        if let Some(f) = &p.refuse_if
            && self.path(&f.to_string_lossy()).exists()
        {
            bail!("not now: {} is there (see install.toml)", f.display());
        }
        for i in &p.files {
            self.item(i, from, names, false)?;
        }
        for i in &p.once {
            self.item(i, from, names, true)?;
        }
        for [file, this, that] in &p.replace {
            let that = names.fill(that)?;
            let Some(w) = self.file(file)? else { continue };
            if w.text.contains(this.as_str()) {
                w.text = w.text.replace(this.as_str(), &that);
            } else if !w.text.contains(&that) {
                self.notes
                    .push(format!("{file} has no {this:?} to put {that:?} for."));
            }
        }
        for [file, line] in &p.lines {
            let w = self.file(file)?.with_context(|| format!("no {file}"))?;
            if !w.text.lines().any(|l| l == line) {
                if !w.text.is_empty() && !w.text.ends_with('\n') {
                    w.text.push('\n');
                }
                w.text += &format!("{line}\n");
            }
        }
        self.asterisk(&p.asterisk, names)
            .with_context(|| format!("node {}", n.number))
    }

    /// Those that aren't as they should be.
    fn changes(&self) -> Vec<(&PathBuf, &Wanted)> {
        let differs = |(p, w): &(&PathBuf, &Wanted)| {
            let mode = || std::fs::metadata(p).map_or(0, |m| m.mode() & 0o7777);
            w.old.as_ref() != Some(&w.text) || w.mode.is_some_and(|m| m != mode())
        };
        self.files.iter().filter(differs).collect()
    }
}

fn plain(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        _ => return None,
    };
    (!s.contains(['\n', '\r'])).then_some(s)
}

fn unknown(secret: &str, at: &str) -> String {
    format!("Left out, as {secret} isn't among the secrets: {at}.")
}

/// A line as it may be shown: without the password.
fn masked(line: &str) -> String {
    let lower = line.to_lowercase();
    let from = |sep: char| line.find(sep).map(|i| i + 1);
    let (start, end) = if lower.contains("register") {
        (from(':'), line.rfind('@'))
    } else if lower.contains("secret") || lower.contains("password") {
        (from('='), Some(line.len()))
    } else {
        return line.into();
    };
    match (start, end) {
        (Some(s), Some(e)) if s < e => format!("{}***{}", &line[..s], &line[e..]),
        _ => line.into(),
    }
}

fn show(path: &Path, w: &Wanted) -> Result<()> {
    let mode = w.mode.map_or(String::new(), |m| format!(" (mode {m:o})"));
    if w.old.is_none() {
        println!("new: {}{mode}", path.display());
        return Ok(());
    }
    if w.old.as_ref() == Some(&w.text) {
        println!("mode: {}{mode}", path.display());
        return Ok(());
    }
    println!("change: {}", path.display());
    let mut diff = Command::new("diff")
        .args(["-U", "1", "--"])
        .arg(path)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("diff")?;
    let mut to = diff.stdin.take().context("diff")?;
    let text = w.text.clone();
    let feed = std::thread::spawn(move || to.write_all(text.as_bytes()));
    let out = diff.wait_with_output()?;
    let _ = feed.join();
    for l in String::from_utf8_lossy(&out.stdout).lines().skip(2) {
        println!("    {}", masked(l));
    }
    Ok(())
}

/// Replace a file, or make it, all at once.
fn write(path: &Path, w: &Wanted) -> Result<()> {
    let dir = path.parent().context("a path in a folder")?;
    std::fs::create_dir_all(dir)?;
    let was = std::fs::metadata(path).ok();
    let mut name = path.file_name().context("a file's path")?.to_os_string();
    // Nothing reads *.conf.new.
    name.push(".new");
    let tmp = dir.join(name);
    let mut f = std::fs::OpenOptions::new();
    f.write(true).create(true).truncate(true);
    // Nobody else reads it before it is theirs to read.
    std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
    let mut f = f.open(&tmp)?;
    f.write_all(w.text.as_bytes())?;
    f.sync_all()?;
    if let Some(owner) = &w.owner {
        let ok = Command::new("chown").arg(owner).arg(&tmp).status()?;
        if !ok.success() {
            bail!("no {owner} to give {} to", path.display());
        }
    } else if let Some(m) = &was {
        std::os::unix::fs::chown(&tmp, Some(m.uid()), Some(m.gid()))?;
    }
    let mode = w.mode.or(was.map(|m| m.mode() & 0o7777)).unwrap_or(0o644);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_secrets(path: &Path) -> Result<BTreeMap<String, String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    Ok(text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(_, v)| !v.is_empty())
        .collect())
}

/// What a machine with these nodes should have.
fn plan(nodes: &[PathBuf], secrets: BTreeMap<String, String>, root: &Path) -> Result<Todo> {
    let all = super::load(nodes)?;
    let first = nodes.first().context("no node")?;
    let first = match first.is_dir() {
        true => first.clone(),
        false => first.parent().context("a node's folder")?.to_owned(),
    };
    let from = first.join("..");
    let text = std::fs::read_to_string(from.join("install.toml"))
        .context("give node files in the repository's tools/allstar/nodes")?;
    let parts: BTreeMap<String, Part> = toml::from_str(&text).context("install.toml")?;
    let mut plan = Plan {
        root: root.to_owned(),
        files: BTreeMap::new(),
        notes: Vec::new(),
        secrets,
    };
    let mut packages: Vec<String> = Vec::new();
    let mut units: Vec<String> = Vec::new();
    // The first node last, so that what there is one of on a machine is its.
    for n in all.iter().rev() {
        let names = Names::of(n, &all);
        for name in std::iter::once("base").chain(n.with.iter().map(String::as_str)) {
            let p = parts
                .get(name)
                .with_context(|| format!("node {}: no part is called {name:?}", n.number))?;
            plan.part(p, &from, n, &names)?;
            packages.extend(p.packages.iter().cloned());
            units.extend(p.units.iter().cloned());
        }
        plan.asterisk(&n.asterisk, &names)
            .with_context(|| format!("node {}", n.number))?;
        for f in render::render(n, all.len() == 1).map_err(anyhow::Error::msg)? {
            plan.whole(
                &format!("/etc/asterisk/custom/{}", f.path),
                f.text,
                "644",
                None,
            )?;
        }
        let own = std::fs::read_to_string(first.join(format!("{}.toml", n.number)))
            .with_context(|| format!("a node's file is called {}.toml", n.number))?;
        plan.whole(
            &format!("/etc/scanner/nodes/{}.toml", n.number),
            own,
            "644",
            None,
        )?;
    }
    let shared = std::fs::read_to_string(from.join("commands.toml"))?;
    plan.whole("/etc/scanner/commands.toml", shared, "644", None)?;
    for list in [&mut packages, &mut units, &mut plan.notes] {
        list.sort();
        list.dedup();
    }
    Ok(Todo {
        plan,
        packages,
        units,
    })
}

struct Todo {
    plan: Plan,
    packages: Vec<String>,
    units: Vec<String>,
}

pub fn run(a: &InstallArgs) -> Result<()> {
    let todo = plan(&a.node, read_secrets(&a.secrets)?, &a.root)?;
    let changes = todo.plan.changes();
    for (path, w) in &changes {
        show(path, w)?;
    }
    for n in &todo.plan.notes {
        println!("note: {n}");
    }
    if changes.is_empty() {
        println!("Everything is as it should be.");
        return Ok(());
    }
    if !a.apply {
        println!("\nNothing has been changed. Add --apply to do it.");
        return Ok(());
    }
    for owner in changes.iter().filter_map(|(_, w)| w.owner.as_ref()) {
        let (user, group) = owner.split_once(':').unwrap_or((owner, "root"));
        for (db, name) in [("passwd", user), ("group", group)] {
            let known = Command::new("getent").args([db, name]).output()?;
            if !known.status.success() {
                bail!("nothing changed: there is no {name} in {db}, which {owner} needs");
            }
        }
    }
    let now = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
    let backup = a.backups.join(now);
    for (path, w) in &changes {
        if w.old.is_some() {
            let to = backup.join(path.strip_prefix("/").unwrap_or(path));
            std::fs::create_dir_all(to.parent().context("a folder")?)?;
            // It can hold passwords.
            std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o700))?;
            // With its mode.
            std::fs::copy(path, &to).with_context(|| to.display().to_string())?;
        }
        write(path, w).with_context(|| path.display().to_string())?;
    }
    println!("\n{} files written.", changes.len());
    if backup.exists() {
        println!("What they replaced is in {}.", backup.display());
    }
    println!("\nStill to do:");
    println!(
        "  sudo apt install --no-install-recommends {}",
        todo.packages.join(" ")
    );
    println!("  sudo systemctl daemon-reload");
    println!("  sudo systemctl enable --now {}", todo.units.join(" "));
    println!("  sudo systemctl restart asterisk      # when nobody is using a node");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stock(root: &Path) {
        let etc = root.join("etc/asterisk");
        std::fs::create_dir_all(&etc).unwrap();
        for (f, text) in [
            (
                "modules.conf",
                "[modules]\nautoload = no\nnoload = chan_usrp.so\nload = chan_simpleusb.so\n",
            ),
            (
                "iax.conf",
                "[general]\nbindport = 4569\n\n[radio]\ntype = user\ncontext = radio-secure\n",
            ),
            (
                "manager.conf",
                "[general]\nenabled = yes\n\n[admin]\nsecret = llcgi\n",
            ),
            (
                "logger.conf",
                "[general]\n\n[logfiles]\nmessages.log => notice,warning,error\n",
            ),
            (
                "rpt_http_registrations.conf",
                "[registrations]\nregister => 41759:hush@register.allstarlink.org\n",
            ),
            (
                "rpt.conf",
                "[node-main](!)\nunlinkedct = ct2\n\n[nodes]\n1999 = radio@127.0.0.1/1999,NONE\n\n[1999](node-main)\nduplex = 2\n\n[morse]\nidamplitude = 1024\n",
            ),
            ("usbradio.conf", "[node-main](!)\n"),
            (
                "extensions.conf",
                "exten => TIME,1,ExecIfTime(0:00-11:59,*,*,*?Playback(rpt/goodmorning))\n same => n,ExecIfTime(12:00-17:59,*,*,*?Playback(rpt/goodafternoon))\n same => n,ExecIfTime(18:00-23:59,*,*,*?Playback(rpt/goodevening))\n same => n,SayUnixTime(RPT_TELEM_TIME(),,IMp)\n",
            ),
        ] {
            std::fs::write(etc.join(f), text).unwrap();
        }
        std::fs::write(root.join("etc/hosts"), "127.0.0.1 localhost\n").unwrap();
    }

    fn shipped() -> Vec<PathBuf> {
        vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/allstar/nodes/41759.toml")]
    }

    fn args(root: &Path, apply: bool) -> InstallArgs {
        InstallArgs {
            node: shipped(),
            apply,
            secrets: root.join("secrets"),
            backups: root.join("backups"),
            root: root.to_owned(),
        }
    }

    #[test]
    fn the_shipped_node_installs_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        stock(root);
        let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap();
        run(&args(root, false)).unwrap();
        assert!(!root.join("usr").exists(), "only a look");
        std::fs::write(root.join("secrets"), "# x\nSCANNER_AMI_SECRET=s3cret\n").unwrap();
        run(&args(root, true)).unwrap();

        let rpt = read("etc/asterisk/rpt.conf");
        assert!(
            rpt.contains("\n41759 = radio@127.0.0.1/41759,NONE\n"),
            "{rpt}"
        );
        assert!(rpt.contains("; unlinkedct = ct2") && !rpt.contains("[1999]"));
        let own = rpt.split("[41759](node-main)\n").nth(1).unwrap();
        assert!(own.contains("rxchannel = Radio/41759\n"), "{own}");
        assert!(own.contains("linkunkeyct_1997 =\n"), "{own}");
        let last = own.trim_end().lines().last().unwrap();
        assert_eq!(last, "#tryinclude \"custom/scanner-lock-41759.conf\"");
        let modules = read("etc/asterisk/modules.conf");
        assert!(modules.contains("\nload = chan_usrp.so\n"), "{modules}");
        assert!(modules.contains("\nnoload = chan_simpleusb.so\n"));
        let manager = read("etc/asterisk/manager.conf");
        assert!(manager.contains("secret = s3cret") && !manager.contains("llcgi"));
        // Its password isn't among the secrets, so it stays.
        assert!(read("etc/asterisk/rpt_http_registrations.conf").contains("41759:hush@"));
        let ext = read("etc/asterisk/extensions.conf");
        assert!(ext.contains("*,*,*,America/Los_Angeles?Playback"), "{ext}");
        assert!(ext.contains("Gosub(say24"));
        let mode = |p: &str| std::fs::metadata(root.join(p)).unwrap().mode() & 0o777;
        assert_eq!(mode("usr/local/bin/node-ctl"), 0o755);
        assert_eq!(mode("etc/sudoers.d/scanner-node"), 0o440);
        assert!(read("etc/systemd/system/node-guard.service").contains("node-guard 41759\n"));
        assert!(
            root.join("etc/asterisk/custom/rpt/scanner-41759.conf")
                .exists()
        );
        assert!(root.join("etc/scanner/nodes/41759.toml").exists());
        assert!(!all_text(&root.join("etc")).contains("@node"));

        // Local values stay, and nothing is left to do.
        let patch = root.join("etc/asterisk/custom/extensions/phone-patch.conf");
        std::fs::write(&patch, "mine").unwrap();
        let todo = plan(
            &shipped(),
            read_secrets(&root.join("secrets")).unwrap(),
            root,
        )
        .unwrap();
        let left: Vec<_> = todo
            .plan
            .changes()
            .iter()
            .map(|(p, _)| p.to_owned().clone())
            .collect();
        assert_eq!(left, Vec::<PathBuf>::new());
        assert_eq!(todo.plan.notes, [""; 0]);

        // What was there is kept, readable by nobody else.
        let kept = std::fs::read_dir(root.join("backups"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(kept.metadata().unwrap().mode() & 0o777, 0o700);
        assert!(all_text(&kept.path()).contains("llcgi"));
        // Not while packet mode has the radio's settings.
        std::fs::create_dir_all(root.join("var/lib/packet-mode")).unwrap();
        std::fs::write(root.join("var/lib/packet-mode/usbradio-normal"), "").unwrap();
        assert!(run(&args(root, true)).is_err());
    }

    fn all_text(dir: &Path) -> String {
        let mut out = String::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            out += &match p.is_dir() {
                true => all_text(&p),
                false => std::fs::read_to_string(&p).unwrap(),
            };
        }
        out
    }

    #[test]
    fn passwords_are_not_shown() {
        for (line, shown) in [
            ("+secret = abc", "+secret =***"),
            (
                "-register => 41759:abc@x.org",
                "-register => 41759:***@x.org",
            ),
            (" context = radio", " context = radio"),
        ] {
            assert_eq!(masked(line), shown);
        }
    }
}
