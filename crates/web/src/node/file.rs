//! A node's file, and the list of commands it may share with others:
//!
//! ```toml
//! number = "41759"
//! name = "KF7HVM radio"
//! commands = "../commands.toml"
//! without = ["phone-patch"]
//!
//! [ami]
//! names = "/home/scanner/out/astdb.txt"
//! ```
//!
//! The shipped ones are in `tools/allstar/nodes`.

use super::commands::Command;
use crate::perm::Info;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeFile {
    /// As in rpt.conf.
    pub number: String,
    /// What people know it by; authenticator apps call the codes this.
    #[serde(default = "default_name")]
    pub name: String,
    /// Its radio's frequency, which the scanner leaves out of its counts.
    pub frequency_mhz: Option<f64>,
    /// Run the commands as this user, with `sudo -n`.
    pub run_as: Option<String>,
    /// How to watch it; without this it isn't.
    pub ami: Option<Ami>,
    /// app_rpt functions beside the commands, open to everyone:
    /// `70 = "ilink,5"`.
    #[serde(default)]
    pub functions: BTreeMap<String, String>,
    /// A file with more `[[command]]`s, relative to this one. A command here
    /// replaces the one there with its id.
    #[serde(default, rename = "commands")]
    shared: Option<PathBuf>,
    /// Commands in that file that this node doesn't have.
    #[serde(default)]
    without: Vec<String>,
    #[serde(default, rename = "command")]
    commands: Vec<Command>,
}

fn default_name() -> String {
    "Radio node".into()
}

/// Asterisk's manager interface.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Ami {
    /// `host:port`.
    pub address: String,
    /// It needs `read = call` in manager.conf and nothing else.
    pub user: String,
    /// Which environment variable, or line of `.env` in the recordings
    /// folder, has the user's secret.
    pub secret_var: String,
    /// AllStarLink's node list (`node|callsign|description|location` lines,
    /// such as <https://allmondb.allstarlink.org/>), for names.
    pub names: Option<PathBuf>,
}

impl Default for Ami {
    fn default() -> Self {
        Ami {
            address: "127.0.0.1:5038".into(),
            user: "scanner".into(),
            secret_var: "SCANNER_AMI_SECRET".into(),
            names: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shared {
    #[serde(default, rename = "command")]
    commands: Vec<Command>,
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

impl NodeFile {
    pub fn load(path: &Path) -> Result<NodeFile, String> {
        let dir = path.parent().unwrap_or(Path::new(""));
        Self::parse(&read(path)?, |p| read(&dir.join(p)))
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The nodes in `paths`, each a node's file or a folder of them.
    pub fn load_all(paths: &[PathBuf]) -> Result<Vec<NodeFile>, String> {
        let mut nodes: Vec<NodeFile> = Vec::new();
        for path in paths {
            let mut files = vec![path.clone()];
            if path.is_dir() {
                files = std::fs::read_dir(path)
                    .and_then(|d| d.map(|e| e.map(|e| e.path())).collect())
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                files.retain(|p| p.extension().is_some_and(|x| x == "toml"));
                files.sort();
            }
            for f in files {
                let node = Self::load(&f)?;
                if nodes.iter().any(|n| n.number == node.number) {
                    return Err(format!("{}: node {} again", f.display(), node.number));
                }
                nodes.push(node);
            }
        }
        Ok(nodes)
    }

    fn parse(
        text: &str,
        shared: impl Fn(&Path) -> Result<String, String>,
    ) -> Result<NodeFile, String> {
        let mut f: NodeFile = toml::from_str(text).map_err(|e| e.to_string())?;
        if f.number.is_empty() || !f.number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("{:?} is not a node number", f.number));
        }
        let own = std::mem::take(&mut f.commands);
        if let Some(p) = &f.shared {
            let more: Shared =
                toml::from_str(&shared(p)?).map_err(|e| format!("{}: {e}", p.display()))?;
            f.commands = more.commands;
        }
        for id in &f.without {
            let n = f.commands.len();
            f.commands.retain(|c| c.id != *id);
            if f.commands.len() == n {
                return Err(format!("without: no command is called {id:?}"));
            }
        }
        for (i, c) in own.iter().enumerate() {
            if own[..i].iter().any(|d| d.id == c.id) {
                return Err(format!("two commands are called {:?}", c.id));
            }
        }
        for c in own {
            match f.commands.iter_mut().find(|d| d.id == c.id) {
                Some(d) => *d = c,
                None => f.commands.push(c),
            }
        }
        for (i, c) in f.commands.iter().enumerate() {
            c.check()?;
            let rest = &f.commands[..i];
            if rest.iter().any(|d| d.id == c.id) {
                return Err(format!("two commands are called {:?}", c.id));
            }
            if c.dtmf.is_some() && rest.iter().any(|d| d.dtmf == c.dtmf) {
                return Err(format!("command {:?}: its dtmf is taken", c.id));
            }
        }
        Ok(f)
    }

    /// A node with these commands and nothing else, for tests.
    #[cfg(test)]
    pub fn of(commands: &str) -> Result<NodeFile, String> {
        Self::parse_alone(&format!("number = \"41759\"\n{commands}"))
    }

    #[cfg(test)]
    pub fn parse_alone(text: &str) -> Result<NodeFile, String> {
        Self::parse(text, |_| unreachable!())
    }

    /// The shipped example.
    #[cfg(test)]
    pub fn shipped() -> NodeFile {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/allstar/nodes");
        Self::load(&dir.join("41759.toml")).unwrap()
    }

    pub fn commands(&self) -> impl Iterator<Item = &Command> {
        self.commands.iter()
    }

    pub fn command(&self, id: &str) -> Option<&Command> {
        self.commands().find(|c| c.id == id)
    }

    /// Its commands' permissions, as the web UI lists them.
    pub fn catalog(&self) -> impl Iterator<Item = Info> {
        self.commands().map(|c| Info {
            key: c.permission(),
            section: "Node commands",
            label: c.label.clone(),
            detail: c.detail.clone(),
        })
    }

    /// The program that does `c`, or `None` if `arg` isn't right for it or
    /// it is the dialplan's.
    pub fn argv(&self, c: &Command, arg: &str) -> Option<Vec<String>> {
        let argv = c.argv(&self.number, arg)?;
        let sudo = self.run_as.iter().flat_map(|u| {
            ["/usr/bin/sudo", "-n", "-u", u, "--"]
                .into_iter()
                .map(String::from)
        });
        Some(sudo.chain(argv).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"
        [[command]]
        id = "a"
        label = "A"
        dtmf = "81"
        run = ["/bin/true"]
        [[command]]
        id = "b"
        label = "B"
        run = ["/bin/true"]
    "#;

    fn parse(text: &str) -> Result<NodeFile, String> {
        NodeFile::parse(text, |p| {
            assert_eq!(p, Path::new("../c.toml"));
            Ok(LIST.into())
        })
    }

    #[test]
    fn nodes_share_commands_and_differ() {
        let f = parse(
            r#"
            number = "2000"
            commands = "../c.toml"
            without = ["b"]
            [ami]
            [[command]]
            id = "a"
            label = "Ours"
            run = ["/bin/false"]
            [[command]]
            id = "c"
            label = "C"
            rpt = "status,11"
            "#,
        )
        .unwrap();
        let labels: Vec<&str> = f.commands().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Ours", "C"]);
        assert_eq!(f.ami.unwrap().address, "127.0.0.1:5038");
    }

    #[test]
    fn a_bad_file_is_refused() {
        for bad in [
            "",
            "number = \"20;0\"",
            "number = \"2000\"\ntypo = 1",
            "number = \"2000\"\ncommands = \"../c.toml\"\nwithout = [\"z\"]",
            // Keyed like the list's.
            "number = \"2000\"\ncommands = \"../c.toml\"\n[[command]]\nid = \"z\"\nlabel = \"Z\"\ndtmf = \"81\"\nrun = [\"/bin/true\"]",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_folder_has_one_file_per_node() {
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        put("b.toml", "number = \"2001\"");
        put("a.toml", "number = \"2000\"");
        put("a.toml~", "junk");
        let all = |p: &Path| NodeFile::load_all(&[p.to_owned()]);
        let numbers: Vec<String> = all(dir.path())
            .unwrap()
            .into_iter()
            .map(|n| n.number)
            .collect();
        assert_eq!(numbers, ["2000", "2001"]);
        assert_eq!(all(&dir.path().join("b.toml")).unwrap().len(), 1);
        put("c.toml", "number = \"2000\"");
        assert!(all(dir.path()).unwrap_err().contains("again"));
    }
}
