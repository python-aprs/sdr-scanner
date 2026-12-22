//! `scanner node-code`: check a one-time code and the command keyed with it,
//! for the AllStarLink node's dialplan (see `tools/allstar/otp`).
//!
//! Its own short-lived process, started by a systemd socket, so that codes
//! work while `scanner serve` is stopped or restarting.

use anyhow::{Context, Result, anyhow};
use scanner_web::auth::AuthStore;
use scanner_web::commands::{self, Commands};
use scanner_web::otp::Clock;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(clap::Args)]
pub struct NodeCodeArgs {
    /// Accounts database (the one `serve` uses).
    #[arg(long)]
    auth_db: PathBuf,
    /// Commands file (the one `serve` uses).
    #[arg(long, value_name = "FILE")]
    node_commands: PathBuf,
}

pub fn run(a: NodeCodeArgs) -> Result<()> {
    let mut line = String::new();
    std::io::stdin().lock().take(64).read_line(&mut line)?;
    let word = match answer(&a, line.trim()) {
        Ok(w) => w,
        // Said on the air; nothing has run.
        Err(e) => {
            eprintln!("node-code: {e:#}");
            "error".into()
        }
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "{word}")?;
    out.flush()?;
    Ok(())
}

fn answer(a: &NodeCodeArgs, digits: &str) -> Result<String> {
    let cmds = Commands::load(&a.node_commands).map_err(|e| anyhow!(e))?;
    // Opening would make an empty one, where nobody has codes.
    if !a.auth_db.exists() {
        return Err(anyhow!("no accounts database {}", a.auth_db.display()));
    }
    let auth =
        AuthStore::open(&a.auth_db).with_context(|| format!("opening {}", a.auth_db.display()))?;
    let (word, argv) = commands::check(&auth, &cmds, digits, &Clock::read())?;
    if let Some(argv) = argv {
        // On its own: the dialplan waits for our output to close.
        Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("starting {}", argv[0]))?;
    }
    Ok(word)
}
