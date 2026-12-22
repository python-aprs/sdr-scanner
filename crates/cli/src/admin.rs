//! `scanner admin`: accounts, their groups, API tokens and sessions for the
//! web interface.
//!
//! Works on the same `auth.sqlite` that `scanner serve` uses, and is safe to
//! run while the scanner is serving (SQLite handles the locking).

use anyhow::{Context, Result, bail};
use scanner_web::accounts::{ADMINS, Acl, Status, UserEdit};
use scanner_web::auth::{AuthStore, MIN_PASSWORD_LEN, now_ns};
use std::io::BufRead;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct AdminArgs {
    /// Accounts database (serve's default is auth.sqlite in its --out).
    #[arg(long, default_value = "out/auth.sqlite", global = true)]
    db: PathBuf,
    #[command(subcommand)]
    cmd: AdminCmd,
}

#[derive(clap::Subcommand)]
enum AdminCmd {
    /// Create an account (prompts for the password): an admin, unless
    /// --group says otherwise.
    Create {
        username: String,
        /// Put it in this group instead of `admins` (can be repeated).
        #[arg(long = "group", value_name = "GROUP")]
        groups: Vec<String>,
        /// Read the password from the first line of stdin instead of
        /// prompting (for scripts).
        #[arg(long)]
        password_stdin: bool,
    },
    /// Set a new password for someone; ends their browser sessions.
    Passwd {
        username: String,
        #[arg(long)]
        password_stdin: bool,
    },
    /// List accounts and their groups.
    List,
    /// Delete an account with its sessions and tokens.
    Delete { username: String },
    /// Say which groups an account is in, replacing the ones it was in, and
    /// let it log in. `scanner admin groups rick admins` makes rick an admin.
    Groups {
        username: String,
        groups: Vec<String>,
    },
    /// Groups, permissions and who is in what, as a file to keep in version
    /// control or copy to another scanner.
    Acl {
        #[command(subcommand)]
        cmd: AclCmd,
    },
    /// One-time codes for node commands over the air. People set up their
    /// own on their Account page.
    Codes {
        #[command(subcommand)]
        cmd: CodesCmd,
    },
    /// API tokens for scripts (`Authorization: Bearer scn_...`).
    Token {
        #[command(subcommand)]
        cmd: TokenCmd,
    },
    /// End every browser session (everyone has to log in again).
    Logout,
    /// Show recent logins and admin changes.
    Audit {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(clap::Subcommand)]
enum AclCmd {
    /// Print the access file.
    Export,
    /// Load an access file ("-" for stdin) and say what changed. Groups it
    /// leaves out are deleted; users it leaves out keep theirs.
    Import {
        file: PathBuf,
        /// Only say what would change.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(clap::Subcommand)]
enum CodesCmd {
    /// Who has codes, and how many backup codes they have left.
    List,
    /// Someone's codes stop working.
    Remove { username: String },
    /// Take over the codes of accounts of the same name from radio-otp's old
    /// state file, /var/lib/radio-otp/state.json ("-" for stdin).
    Import { file: PathBuf },
}

#[derive(clap::Subcommand)]
enum TokenCmd {
    /// Create a token that may do everything; its secret is shown once.
    /// (Someone's own, limited ones are made on their Account page.)
    Create {
        name: String,
        /// Days until it stops working (default: never).
        #[arg(long)]
        expires_days: Option<f64>,
    },
    List,
    Revoke {
        id: i64,
    },
}

fn read_password(from_stdin: bool) -> Result<String> {
    if from_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_string());
    }
    let pw = rpassword::prompt_password(format!("Password ({MIN_PASSWORD_LEN}+ characters): "))
        .context("reading password (use --password-stdin when there is no terminal)")?;
    let again = rpassword::prompt_password("Again: ")?;
    if pw != again {
        bail!("the passwords don't match");
    }
    Ok(pw)
}

/// `2026-11-22 20:41:02Z`.
fn time(ns: i64) -> String {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns.max(0) as u64);
    let c = scanner_core::clock::compact_utc(t);
    format!(
        "{}-{}-{} {}:{}:{}Z",
        &c[0..4],
        &c[4..6],
        &c[6..8],
        &c[9..11],
        &c[11..13],
        &c[13..15]
    )
}

/// A file's text, or stdin's for "-".
fn read(file: &std::path::Path) -> Result<String> {
    if file.as_os_str() == "-" {
        return Ok(std::io::read_to_string(std::io::stdin())?);
    }
    std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))
}

pub fn run(a: AdminArgs) -> Result<()> {
    let store = AuthStore::open(&a.db).with_context(|| format!("opening {}", a.db.display()))?;
    match a.cmd {
        AdminCmd::Create {
            username,
            mut groups,
            password_stdin,
        } => {
            if groups.is_empty() {
                groups.push(ADMINS.into());
            }
            let pw = read_password(password_stdin)?;
            store.create_user(&username, &pw, &groups, now_ns())?;
            let groups = groups.join(", ");
            let what = format!("{username} in {groups}");
            store.audit(now_ns(), "cli", "user_created", &what, "local");
            println!("created {username:?} ({groups}) in {}", a.db.display());
        }
        AdminCmd::Passwd {
            username,
            password_stdin,
        } => {
            let pw = read_password(password_stdin)?;
            store.set_password(&username, &pw)?;
            store.audit(now_ns(), "cli", "password_set", &username, "local");
            println!("password changed; {username}'s browser sessions have ended");
        }
        AdminCmd::List => {
            let users = store.users()?;
            if users.is_empty() {
                println!("no accounts (create one with `scanner admin create <name>`)");
            }
            for u in users {
                let mut what = u.groups.join(", ");
                if !u.permissions.is_empty() {
                    what += &format!(" + {}", u.permissions.join(", "));
                }
                match u.status {
                    Status::Active => {}
                    Status::Pending => what += "  (waiting for approval)",
                    Status::Disabled => what += "  (disabled)",
                }
                println!("{:<20} created {}  {what}", u.username, time(u.created_ns));
            }
        }
        AdminCmd::Delete { username } => {
            let u = store.user_named(&username)?;
            store.delete_user(u.id)?;
            store.audit(now_ns(), "cli", "user_deleted", &username, "local");
            println!("deleted {username:?}");
        }
        AdminCmd::Groups { username, groups } => {
            let u = store.user_named(&username)?;
            let u = store.edit_user(
                u.id,
                &UserEdit {
                    status: Some(Status::Active),
                    groups: Some(groups),
                    ..Default::default()
                },
            )?;
            let what = format!("{username}; groups: {}", u.groups.join(", "));
            store.audit(now_ns(), "cli", "user_changed", &what, "local");
            println!("{what}");
        }
        AdminCmd::Acl { cmd } => match cmd {
            AclCmd::Export => print!("{}", store.acl()?.to_toml()?),
            AclCmd::Import { file, dry_run } => {
                let text = read(&file)?;
                let done = store.import_acl(&Acl::from_toml(&text)?, dry_run)?;
                for c in &done.changes {
                    println!("{c}");
                }
                if done.changes.is_empty() {
                    println!("nothing to change");
                }
                if !done.missing_users.is_empty() {
                    println!("no account here yet: {}", done.missing_users.join(", "));
                }
                if dry_run {
                    println!("(dry run: nothing was changed)");
                } else {
                    let what = done.changes.join(", ");
                    store.audit(now_ns(), "cli", "access_imported", &what, "local");
                }
            }
        },
        AdminCmd::Codes { cmd } => match cmd {
            CodesCmd::List => {
                let list = store.code_users()?;
                if list.is_empty() {
                    println!("nobody has codes");
                }
                for (name, c) in list {
                    println!(
                        "{name:<20} set up {}  {} backup codes left",
                        time(c.created_ns),
                        c.backup_left
                    );
                }
            }
            CodesCmd::Remove { username } => {
                if !store.remove_codes(store.user_named(&username)?.id)? {
                    bail!("{username} has no codes");
                }
                store.audit(now_ns(), "cli", "codes_removed", &username, "local");
                println!("{username}'s codes no longer work");
            }
            CodesCmd::Import { file } => {
                let (taken, skipped) = store.import_codes(&read(&file)?, now_ns())?;
                for n in &taken {
                    store.audit(now_ns(), "cli", "codes_imported", n, "local");
                    println!("{n}'s codes work here now");
                }
                for n in skipped {
                    println!("skipped {n}: no such account, or it has codes already");
                }
            }
        },
        AdminCmd::Token { cmd } => match cmd {
            TokenCmd::Create { name, expires_days } => {
                let now = now_ns();
                let expires = match expires_days {
                    Some(d) if !(d > 0.0 && d <= 3650.0) => {
                        bail!("--expires-days must be between 0 and 3650")
                    }
                    Some(d) => Some(now + (d * 86400e9) as i64),
                    None => None,
                };
                let (id, secret) = store.create_token(&name, expires, now)?;
                store.audit(
                    now,
                    "cli",
                    "token_created",
                    &format!("{id} {name}"),
                    "local",
                );
                println!("token {id} ({name}); it won't be shown again:\n{secret}");
            }
            TokenCmd::List => {
                let tokens = store.tokens()?;
                if tokens.is_empty() {
                    println!("no API tokens");
                }
                for t in tokens {
                    let state = if t.revoked {
                        "revoked".to_string()
                    } else if t.expires_ns.is_some_and(|e| e <= now_ns()) {
                        "expired".to_string()
                    } else {
                        t.expires_ns
                            .map(|e| format!("expires {}", time(e)))
                            .unwrap_or_else(|| "no expiry".into())
                    };
                    println!(
                        "{:>4}  {:<24} {:<12} created {}  last used {}  {state}",
                        t.id,
                        t.name,
                        t.owner.as_deref().unwrap_or("everything"),
                        time(t.created_ns),
                        t.last_used_ns.map(time).unwrap_or_else(|| "never".into())
                    );
                }
            }
            TokenCmd::Revoke { id } => {
                if !store.revoke_token(id)? {
                    bail!("no token {id}");
                }
                store.audit(now_ns(), "cli", "token_revoked", &id.to_string(), "local");
                println!("revoked token {id}");
            }
        },
        AdminCmd::Logout => {
            let n = store.delete_all_sessions()?;
            store.audit(now_ns(), "cli", "sessions_ended", &n.to_string(), "local");
            println!("ended {n} browser sessions");
        }
        AdminCmd::Audit { limit } => {
            for e in store.recent_audit(limit)?.into_iter().rev() {
                println!(
                    "{}  {:<16} {:<16} {:<15} {}",
                    time(e.ts_ns),
                    e.actor,
                    e.action,
                    e.client,
                    e.detail
                );
            }
        }
    }
    Ok(())
}
