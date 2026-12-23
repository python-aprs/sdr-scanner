//! `scanner stats`: what a recordings folder heard lately, as JSON. The
//! AllStarLink node's spoken report (`tools/allstar`) is made from it. Safe
//! to run while the scanner is serving.

use anyhow::{Context, Result};
use scanner_core::config::ConfigFile;
use scanner_store::qso::{self, Call, Qso};
use scanner_store::{Index, PacketQuery, Query};
use std::collections::HashMap;
use std::path::PathBuf;

/// How far before the window calls are read, so a QSO already going when
/// it starts isn't counted as a new one (as the web UI's list has it).
const MARGIN_NS: i64 = 3 * 3600 * 1_000_000_000;

#[derive(clap::Args)]
pub struct StatsArgs {
    /// Recordings folder (serve's --out).
    #[arg(long, default_value = "out")]
    pub out: PathBuf,
    /// Count the last this many hours.
    #[arg(long, default_value_t = 3.0)]
    pub hours: f64,
    /// List this many of the busiest frequencies.
    #[arg(long, default_value_t = 3)]
    pub top: usize,
    /// Leave out a frequency (MHz), such as a node's own. May be repeated.
    #[arg(long)]
    pub exclude: Vec<f64>,
    /// Band-profile config file, to count a repeater's input and output as
    /// one. Without it only frequencies heard carrying the same audio are.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Profile to use (default: every profile in the file).
    #[arg(long)]
    pub profile: Option<String>,
}

#[derive(Debug, PartialEq)]
struct Busy {
    freq_hz: f64,
    name: Option<String>,
    qsos: usize,
    talk_secs: f64,
}

/// The `top` frequencies with the most talk in `qsos`, each QSO counted on
/// the frequency it was mostly heard on.
fn busiest(qsos: &[Qso], top: usize) -> Vec<Busy> {
    let mut by: HashMap<i64, Busy> = HashMap::new();
    for q in qsos {
        let f = q.freqs[0];
        // Slots sit on a 2.5 kHz raster; an off-raster call is one retuned.
        let b = by.entry((f / 2500.0).round() as i64).or_insert(Busy {
            freq_hz: f,
            name: None,
            qsos: 0,
            talk_secs: 0.0,
        });
        b.qsos += 1;
        b.talk_secs += q.talk_secs;
    }
    let mut v: Vec<Busy> = by.into_values().collect();
    v.sort_by(|a, b| {
        b.talk_secs
            .total_cmp(&a.talk_secs)
            .then(a.freq_hz.total_cmp(&b.freq_hz))
    });
    v.truncate(top);
    v
}

pub fn run(a: StatsArgs) -> Result<()> {
    let mut links = Vec::new();
    if let Some(path) = &a.config {
        let cfg = ConfigFile::load(path)?;
        let names: Vec<String> = match &a.profile {
            Some(n) => vec![n.clone()],
            None => cfg.profiles.keys().cloned().collect(),
        };
        for n in names {
            let plan = cfg.profile(&n)?.channel_plan();
            links.extend(plan.slots.iter().filter_map(|s| Some((s.freq, s.pair?))));
        }
    }
    let path = a.out.join("index.sqlite");
    let ix = Index::open_reader(&path).with_context(|| format!("opening {}", path.display()))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos() as i64;
    let since = now - (a.hours.clamp(0.0, 24.0 * 365.0) * 3600e9) as i64;
    let calls: Vec<Call> = ix
        .qso_calls(&Query {
            since_ns: Some(since - MARGIN_NS),
            ..Default::default()
        })?
        .into_iter()
        .filter(|c| {
            !a.exclude
                .iter()
                .any(|x| (c.freq_hz - x * 1e6).abs() < 2500.0)
        })
        .collect();
    let params = qso::Params {
        links,
        ..Default::default()
    };
    let qsos: Vec<Qso> = qso::group(&calls, &params)
        .into_iter()
        .filter(|q| q.start_ns >= since && !q.is_orphan())
        .collect();
    let mut top = busiest(&qsos, a.top);
    for b in &mut top {
        // The name of its latest call.
        let last = ix.search(&Query {
            freq_min: Some(b.freq_hz - 1250.0),
            freq_max: Some(b.freq_hz + 1250.0),
            limit: 1,
            ..Default::default()
        })?;
        b.name = last.into_iter().next().and_then(|r| r.channel);
    }
    let packets = ix.packet_timeline(&PacketQuery {
        since_ns: Some(since),
        limit: usize::MAX,
        ..Default::default()
    })?;
    println!(
        "{}",
        serde_json::json!({
            "hours": a.hours,
            "top": top.iter().map(|b| serde_json::json!({
                "freq_hz": b.freq_hz,
                "name": b.name,
                "qsos": b.qsos,
                "talk_secs": b.talk_secs,
            })).collect::<Vec<_>>(),
            "qsos": qsos.len(),
            "calls": calls.iter().filter(|c| c.start_ns >= since).count(),
            "packets": packets.len(),
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_frequencies_by_talk_and_counts_their_qsos() {
        let call = |id, freq_hz, start: i64, secs| Call {
            id,
            freq_hz,
            start_ns: start * 1_000_000_000,
            secs,
            snr_db: None,
            id_only: false,
        };
        let calls = [
            // Two short QSOs and one long one; the last over is alone.
            call(1, 146.52e6, 0, 5.0),
            call(2, 146.52e6, 10, 5.0),
            call(3, 146.52e6, 1000, 5.0),
            call(4, 146.52e6, 1010, 5.0),
            call(5, 146.88e6, 0, 60.0),
            call(6, 146.88e6, 70, 60.0),
            call(7, 147.0e6, 0, 500.0),
        ];
        let qsos: Vec<Qso> = qso::group(&calls, &Default::default())
            .into_iter()
            .filter(|q| !q.is_orphan())
            .collect();
        let top = busiest(&qsos, 3);
        let got: Vec<_> = top.iter().map(|b| (b.freq_hz, b.qsos)).collect();
        assert_eq!(got, [(146.88e6, 1), (146.52e6, 2)]);
        assert_eq!(top[1].talk_secs, 20.0);
        assert_eq!(busiest(&qsos, 1).len(), 1);
    }
}
