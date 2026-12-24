//! Asking a running scanner things from this machine: `scanner node` does,
//! for the node's Asterisk and on the command line. A socket in the
//! recordings folder that only the scanner's user can open; one line in, the
//! answer back.
//!
//! | Request | |
//! |---|---|
//! | `assistant <node> on`, `off` or `echo` | `ok`, or why not |
//! | `ask <node> <text>` | the voice assistant's answer to typed text |

use super::Node;
use super::commands::Does;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const FILE: &str = "control.sock";
/// The assistant may have something transcribed first.
const TIMEOUT: Duration = Duration::from_secs(180);

pub(crate) fn listen(out: &Path, nodes: Vec<Arc<Node>>) -> io::Result<()> {
    let path = out.join(FILE);
    // Made in a folder of our own and then moved, so that nobody else can
    // open it before it is ours alone, whatever the umask.
    let dir = out.join(format!(".{FILE}.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir)?;
    let made = (|| -> io::Result<UnixListener> {
        let listener = UnixListener::bind(dir.join(FILE))?;
        std::fs::set_permissions(dir.join(FILE), std::fs::Permissions::from_mode(0o600))?;
        // Over the one left by the last run.
        std::fs::rename(dir.join(FILE), &path)?;
        Ok(listener)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    let listener = made?;
    std::thread::Builder::new()
        .name("node-local".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let nodes = nodes.clone();
                std::thread::spawn(move || {
                    if let Err(e) = serve(conn, &nodes) {
                        eprintln!("{FILE}: {e}");
                    }
                });
            }
        })?;
    Ok(())
}

fn serve(mut conn: UnixStream, nodes: &[Arc<Node>]) -> io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut line = String::new();
    BufReader::new(conn.try_clone()?)
        .take(4096)
        .read_line(&mut line)?;
    let said = answer(line.trim(), nodes).unwrap_or_else(|e| e);
    writeln!(conn, "{said}")
}

fn answer(line: &str, nodes: &[Arc<Node>]) -> Result<String, String> {
    let mut words = line.splitn(3, ' ');
    let (what, number, rest) = (words.next(), words.next(), words.next().unwrap_or(""));
    let node = nodes
        .iter()
        .find(|n| Some(n.file.number.as_str()) == number)
        .ok_or("no such node")?;
    match (what, Does::from_word(rest)) {
        (Some("assistant"), Some(does)) => node.assistant_does(does).map(|()| "ok".into()),
        (Some("ask"), _) => {
            let a = node.assistant.as_ref().ok_or("it has no voice assistant")?;
            a.ask(rest)
        }
        _ => Err("what is that?".into()),
    }
}

/// Ask the scanner that records to `out`.
pub fn request(out: &Path, line: &str) -> io::Result<String> {
    let mut conn = UnixStream::connect(out.join(FILE))?;
    conn.set_read_timeout(Some(TIMEOUT))?;
    // One line, whatever was typed.
    writeln!(conn, "{}", line.replace(['\n', '\r'], " "))?;
    let mut said = String::new();
    conn.read_to_string(&mut said)?;
    Ok(said.trim_end().into())
}
