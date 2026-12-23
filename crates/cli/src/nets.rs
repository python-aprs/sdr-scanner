//! `scanner nets`: the nets the web UI's Nets page knows, kept in
//! `settings.sqlite` in the recordings folder. Safe to run while the scanner
//! is serving.

use anyhow::{Context, Result};
use jiff::tz::TimeZone;
use scanner_core::clock::now_ns;
use scanner_store::Index;
use scanner_store::nets::{self, Heard, Schedule};
use scanner_store::settings::{NetInfo, Settings};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct NetsArgs {
    /// Recordings folder (serve's --out).
    #[arg(long, default_value = "out", global = true)]
    out: PathBuf,
    #[command(subcommand)]
    cmd: NetsCmd,
}

#[derive(clap::Subcommand)]
enum NetsCmd {
    /// Add the nets in a TOML file (see config/rainier-nets.toml). One with
    /// the name of a net already there is left alone.
    Import { file: PathBuf },
    /// List conversations that repeat at the same time on the same weekday
    /// in the last weeks' recordings. Changes nothing.
    Find {
        #[arg(long, default_value_t = 5)]
        weeks: i64,
        /// Time zone of the site, such as America/Los_Angeles. Default: the
        /// system's.
        #[arg(long, value_parser = time_zone)]
        time_zone: Option<TimeZone>,
    },
}

/// A net as the file has it: times and frequencies as people write them.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileNet {
    name: String,
    days: Vec<String>,
    /// Local time, "20:00".
    start: String,
    minutes: u16,
    mhz: Vec<f64>,
    talkgroup: Option<i64>,
    #[serde(default)]
    auto_transcribe: bool,
    #[serde(default)]
    note: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NetsFile {
    nets: Vec<FileNet>,
}

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

impl FileNet {
    fn info(self) -> Result<NetInfo> {
        let mut days = 0;
        for d in &self.days {
            let i = DAYS
                .iter()
                .position(|x| x.eq_ignore_ascii_case(d))
                .with_context(|| format!("{}: no weekday {d:?} (mon, tue, ...)", self.name))?;
            days |= 1 << i;
        }
        let start_min = self
            .start
            .split_once(':')
            .and_then(|(h, m)| Some(h.parse::<u16>().ok()? * 60 + m.parse::<u16>().ok()?))
            .with_context(|| format!("{}: start {:?} isn't like 20:00", self.name, self.start))?;
        let n = NetInfo {
            is_net: true,
            when: Schedule {
                days,
                start_min,
                minutes: self.minutes,
                freqs: self.mhz.iter().map(|f| (f * 1e6).round() as i64).collect(),
                talkgroup: self.talkgroup,
            },
            auto_transcribe: self.auto_transcribe,
            note: self.note,
            name: self.name,
        };
        n.check().map_err(|e| anyhow::anyhow!("{}: {e}", n.name))?;
        Ok(n)
    }
}

/// A time zone by its IANA name, for clap.
pub fn time_zone(name: &str) -> Result<TimeZone, String> {
    TimeZone::get(name).map_err(|e| e.to_string())
}

pub fn read(file: &Path) -> Result<Vec<NetInfo>> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let f: NetsFile = toml::from_str(&text).with_context(|| format!("in {}", file.display()))?;
    f.nets.into_iter().map(FileNet::info).collect()
}

pub fn run(a: NetsArgs) -> Result<()> {
    match a.cmd {
        NetsCmd::Import { file } => {
            let nets = read(&file)?;
            let st = Settings::open(&a.out.join("settings.sqlite"))?;
            let have = st.nets()?;
            for n in nets {
                if have.iter().any(|h| h.info.name == n.name) {
                    println!("already there: {}", n.name);
                } else {
                    st.save_net(None, &n, now_ns(), "import")?;
                    println!("added: {}", n.name);
                }
            }
        }
        NetsCmd::Find { weeks, time_zone } => {
            let now = now_ns();
            let ix = Index::open_reader(&a.out.join("index.sqlite"))?;
            let overs = ix.net_overs(now - weeks * 7 * 86_400_000_000_000)?;
            let tz = time_zone.unwrap_or_else(TimeZone::system);
            println!(
                "{} recordings, times in {}",
                overs.len(),
                tz.iana_name().unwrap_or("the system's time zone")
            );
            for s in nets::find(&overs, &tz, now) {
                let past = nets::sessions(&overs, &s, &tz, 0, now);
                let heard = past.iter().filter(|x| x.heard == Heard::Yes).count();
                let recorded = past.iter().filter(|x| x.heard != Heard::Off).count();
                let days: Vec<&str> = (0..7)
                    .filter(|d| s.days & (1 << d) != 0)
                    .map(|d| DAYS[d])
                    .collect();
                let mhz: Vec<String> = s
                    .freqs
                    .iter()
                    .map(|&f| format!("{:.4}", f as f64 / 1e6))
                    .collect();
                println!(
                    "{:<27} {:02}:{:02} {:>3} min  heard {heard}/{recorded}  {}{}",
                    days.join(","),
                    s.start_min / 60,
                    s.start_min % 60,
                    s.minutes,
                    mhz.join(" "),
                    s.talkgroup
                        .map(|t| format!(" talkgroup {t}"))
                        .unwrap_or_default()
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_nets_file_reads() {
        let file =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/rainier-nets.toml");
        let nets = super::read(&file).unwrap();
        let acs = &nets[0].when;
        assert_eq!((acs.days, acs.start_min), (1, 20 * 60));
        assert_eq!(acs.freqs, [147_260_000, 147_860_000]);
        assert!(nets.iter().all(|n| !n.auto_transcribe));
    }
}
