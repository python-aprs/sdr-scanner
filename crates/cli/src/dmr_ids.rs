//! `scanner dmr-ids`: the DMR id names the web API shows (radio ids to
//! callsigns, talkgroup numbers to names), kept in `dmr_ids.sqlite` in the
//! recordings folder. `tools/dmr-ids/refresh.sh` downloads the lists and
//! runs `import`; safe to run while the scanner is serving.

use anyhow::{Context, Result, bail};
use scanner_store::dmr_ids::{DmrIds, FILE, Source};
use std::io::BufReader;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct DmrIdsArgs {
    /// Recordings folder (serve's --out).
    #[arg(long, default_value = "out", global = true)]
    out: PathBuf,
    #[command(subcommand)]
    cmd: DmrIdsCmd,
}

#[derive(clap::Subcommand)]
enum DmrIdsCmd {
    /// Replace lists with downloaded files. Each list given replaces that
    /// list only; an empty or unreadable file is refused and the old list
    /// kept.
    Import {
        /// radioid.net's user.csv (https://radioid.net/static/user.csv).
        #[arg(long)]
        radioid: Option<PathBuf>,
        /// PNWDigital's talkgroup CSV (`Name TS,number` lines).
        #[arg(long)]
        pnw: Option<PathBuf>,
        /// BrandMeister's talkgroup JSON
        /// (https://api.brandmeister.network/v2/talkgroup).
        #[arg(long)]
        brandmeister: Option<PathBuf>,
    },
    /// Show when each list was imported, and look up ids: a radio id's
    /// callsign and a talkgroup's name.
    Show { ids: Vec<u32> },
}

pub fn run(a: DmrIdsArgs) -> Result<()> {
    let path = a.out.join(FILE);
    match a.cmd {
        DmrIdsCmd::Import {
            radioid,
            pnw,
            brandmeister,
        } => {
            let lists = [
                (Source::RadioId, radioid),
                (Source::Pnw, pnw),
                (Source::BrandMeister, brandmeister),
            ];
            if lists.iter().all(|(_, f)| f.is_none()) {
                bail!("give at least one of --radioid, --pnw, --brandmeister");
            }
            let mut db =
                DmrIds::open(&path).with_context(|| format!("opening {}", path.display()))?;
            let mut failed = false;
            for (source, file) in lists {
                let Some(file) = file else { continue };
                match import(&mut db, source, &file) {
                    Ok(n) => println!("{}: {n} entries from {}", source.key(), file.display()),
                    Err(e) => {
                        eprintln!("{e:#}; kept the previous {} list", source.key());
                        failed = true;
                    }
                }
            }
            if failed {
                bail!("some lists were not imported");
            }
            Ok(())
        }
        DmrIdsCmd::Show { ids } => {
            let db = DmrIds::open_reader(&path).with_context(|| {
                format!(
                    "opening {} (run `scanner dmr-ids import` first)",
                    path.display()
                )
            })?;
            for s in db.sources()? {
                println!(
                    "{:<13} {:>7} entries, imported {}",
                    s.name,
                    s.rows,
                    unix_time(s.updated_ns)
                );
            }
            for id in ids {
                let user = db.user(id)?;
                let tg = db.talkgroup(id)?;
                if user.is_none() && tg.is_none() {
                    println!("{id}: unknown");
                }
                if let Some(u) = user {
                    let place = [u.city, u.state, u.country]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>();
                    println!(
                        "{id}: radio {} {} {}",
                        u.callsign,
                        u.name.unwrap_or_default(),
                        place.join(", ")
                    );
                }
                if let Some(t) = tg {
                    println!("{id}: talkgroup {} ({})", t.name, t.source);
                }
            }
            Ok(())
        }
    }
}

fn import(db: &mut DmrIds, source: Source, file: &Path) -> Result<usize> {
    let f = std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
    Ok(db.import(source, BufReader::new(f), scanner_core::clock::now_ns())?)
}

/// Unix nanoseconds as a compact UTC time (`20261202T100000.000Z`).
fn unix_time(ns: i64) -> String {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns.max(0) as u64);
    scanner_core::clock::compact_utc(t)
}
