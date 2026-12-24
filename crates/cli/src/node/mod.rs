//! `scanner node`: the AllStarLink nodes' files (see `tools/allstar`).
//!
//! `request` is the end the nodes' Asterisk talks to: a short-lived process
//! of its own, started by a systemd socket (`scanner-node.socket`) for each
//! question, so that codes work while `scanner serve` is stopped or
//! restarting. A request is one line:
//!
//! | Request | Answer |
//! |---|---|
//! | `code <node> <digits>` | checks a one-time code and the command keyed with it, starts the command, and says how it went in a word (see [`commands::check`]) |
//! | `open <node> <keys>` | starts a command that needs no code, by its DTMF digits |
//! | `stats <node>` | what the scanner heard lately, as JSON (see [`stats`]) |

mod conf;
mod install;

use crate::stats;
use anyhow::{Context, Result, anyhow, bail};
use scanner_web::auth::AuthStore;
use scanner_web::node::commands::{self, Doing};
use scanner_web::node::file::NodeFile;
use scanner_web::node::{local, render};
use scanner_web::otp::Clock;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct NodeArgs {
    #[command(subcommand)]
    cmd: NodeCmd,
}

#[derive(clap::Subcommand)]
enum NodeCmd {
    /// Write the node's part of the Asterisk configuration from its file:
    /// the functions that can be keyed, and the dialplan that has one-time
    /// codes checked.
    Render {
        /// Node files, or folders of them: all of this machine's nodes.
        #[arg(required = true)]
        node: Vec<PathBuf>,
        /// Write under this folder (`/etc/asterisk/custom` on a node)
        /// instead of printing.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Set up this machine for its nodes: their Asterisk settings, scripts
    /// and units, from the repository. Shows what would change until given
    /// `--apply`.
    Install(install::InstallArgs),
    /// Type to a node's voice assistant instead of keying it, to try it off
    /// the air. Asks the running `scanner serve`.
    Ask {
        /// The node's number.
        node: String,
        /// Recordings folder (serve's --out).
        #[arg(long, default_value = "out")]
        out: PathBuf,
        text: String,
    },
    /// Answer one request from a node's Asterisk on stdin: a one-time code
    /// with a command, or what the scanner heard. Run by
    /// scanner-node.socket.
    Request(RequestArgs),
}

#[derive(clap::Args)]
struct RequestArgs {
    /// Node files, or folders of them (those `serve` uses).
    #[arg(long, required = true)]
    node: Vec<PathBuf>,
    /// Recordings folder (serve's --out).
    #[arg(long, default_value = "out")]
    out: PathBuf,
    /// Accounts database (default: auth.sqlite in --out).
    #[arg(long)]
    auth_db: Option<PathBuf>,
    /// Band-profile config file, for the counts.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Hours to count.
    #[arg(long, default_value_t = 3.0)]
    hours: f64,
}

pub fn run(a: NodeArgs) -> Result<()> {
    match a.cmd {
        NodeCmd::Render { node, out } => {
            let nodes = load(&node)?;
            for n in &nodes {
                let files = render::render(n, nodes.len() == 1)
                    .map_err(|e| anyhow!("node {}: {e}", n.number))?;
                for f in files {
                    match &out {
                        Some(dir) => write(&dir.join(&f.path), &f.text)?,
                        None => println!("; ===== {}\n{}", f.path, f.text),
                    }
                }
            }
            Ok(())
        }
        NodeCmd::Install(a) => install::run(&a),
        NodeCmd::Ask { node, out, text } => {
            let said = local::request(&out, &format!("ask {node} {text}"))
                .context("is `scanner serve` running?")?;
            println!("{}", if said.is_empty() { "(silent)" } else { &said });
            Ok(())
        }
        NodeCmd::Request(a) => {
            let mut line = String::new();
            std::io::stdin().lock().take(64).read_line(&mut line)?;
            let words: Vec<&str> = line.split_whitespace().collect();
            if let ["stats", number] = words[..] {
                return counts(a, number);
            }
            let word = match words[..] {
                ["code", number, digits] => code(&a, number, digits),
                ["open", number, keys] => open(&a, number, keys),
                _ => Err(anyhow!("what is {:?}?", line.trim())),
            };
            let word = word.unwrap_or_else(|e| {
                // Said on the air; nothing has run.
                eprintln!("node request: {e:#}");
                "error".into()
            });
            let mut out = std::io::stdout().lock();
            writeln!(out, "{word}")?;
            out.flush()?;
            Ok(())
        }
    }
}

fn load(paths: &[PathBuf]) -> Result<Vec<NodeFile>> {
    NodeFile::load_all(paths).map_err(|e| anyhow!(e))
}

fn write(path: &Path, text: &str) -> Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Asterisk may read it at any moment.
    let new = path.with_extension("conf.new");
    std::fs::write(&new, text)
        .and_then(|()| std::fs::rename(&new, path))
        .with_context(|| format!("writing {}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

fn find(a: &RequestArgs, number: &str) -> Result<NodeFile> {
    load(&a.node)?
        .into_iter()
        .find(|n| n.number == number)
        .with_context(|| format!("no node {number}"))
}

fn code(a: &RequestArgs, number: &str, digits: &str) -> Result<String> {
    let node = find(a, number)?;
    let db = a.auth_db.clone().unwrap_or(a.out.join("auth.sqlite"));
    // Opening would make an empty one, where nobody has codes.
    if !db.exists() {
        bail!("no accounts database {}", db.display());
    }
    let auth = AuthStore::open(&db).with_context(|| format!("opening {}", db.display()))?;
    let (word, doing) = commands::check(&auth, &node, digits, &Clock::read())?;
    if let Some(doing) = doing {
        start(a, number, &doing)?;
    }
    Ok(word)
}

fn open(a: &RequestArgs, number: &str, keys: &str) -> Result<String> {
    let node = find(a, number)?;
    let doing = node
        .commands()
        .find(|c| c.open && c.dtmf.as_deref() == Some(keys))
        .and_then(|c| node.doing(c, ""))
        .with_context(|| format!("no open command {keys}"))?;
    start(a, number, &doing)?;
    Ok("ok".into())
}

fn start(a: &RequestArgs, number: &str, doing: &Doing) -> Result<()> {
    match doing {
        Doing::Program(argv) => commands::start(argv).map_err(|e| anyhow!(e)),
        // Only the running scanner can do that.
        Doing::Assistant(does) => {
            let line = format!("assistant {number} {}", does.word());
            match local::request(&a.out, &line)?.as_str() {
                "ok" => Ok(()),
                e => bail!("{e}"),
            }
        }
    }
}

fn counts(a: RequestArgs, number: &str) -> Result<()> {
    let node = find(&a, number)?;
    stats::run(stats::StatsArgs {
        out: a.out,
        hours: a.hours,
        top: 3,
        // The node's own channel says nothing about the band.
        exclude: node.frequency_mhz.into_iter().collect(),
        config: a.config,
        profile: None,
    })
}
