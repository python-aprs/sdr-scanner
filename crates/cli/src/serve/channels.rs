//! The channels while running: the channel list from the settings database,
//! which the config file fills the first time, its record and priority
//! flags with the overrides (one-click edits and spurs found) on top, and
//! the watched channels the web UI shows.

use anyhow::{Context, Result};
use scanner_core::config::{Profile, Slot, SlotOrigin, same_freq};
use scanner_core::detector::WatchedSlot;
use scanner_core::scanner::{Output, Scanner};
use scanner_core::units::Hz;
use scanner_store::settings::{Override, Settings};
use scanner_web::live::ChannelSite;
use scanner_web::live::SPUR_DETECTOR;
use scanner_web::{ChannelInfo, ChannelsHandle};
use std::path::Path;
use std::sync::Arc;

/// Half-width of a lockout placed on a frequency that isn't a watched slot
/// (an off-grid signal a grid slot retunes onto, or a birdie).
const LOCKOUT_HALF_HZ: f64 = 5e3;

pub struct Channels {
    /// What the channel list has the scanner watch.
    plan: Vec<Slot>,
    /// The channel list's flags for each watched slot: (freq, record,
    /// priority).
    base: Vec<(f64, bool, bool)>,
    overrides: Vec<Override>,
    pub settings: Arc<Settings>,
    /// The band profile the list is for.
    pub band: Arc<Profile>,
    /// What the web UI's channel list shows.
    pub list: ChannelsHandle,
}

/// The settings database of the recordings folder `out`.
pub fn settings(out: &Path) -> Result<Settings> {
    let path = out.join("settings.sqlite");
    Settings::open(&path).with_context(|| format!("opening {}", path.display()))
}

impl Channels {
    /// Open `out/settings.sqlite`, and load `band`'s channels, repeaters and
    /// lockouts into it if it has no list for that profile yet.
    pub fn open(out: &Path, band: Profile) -> Result<Self> {
        std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
        let settings = Arc::new(settings(out)?);
        let now = scanner_core::clock::now_ns();
        let loaded = settings.load_channels(&band.name, band.lists(), now)?;
        let list = settings.channels(&band.name)?;
        match loaded {
            Some(left_out) => {
                eprintln!(
                    "channel list: {} entries from the config file, edited on the Channels page from now on",
                    list.len()
                );
                for e in left_out {
                    eprintln!("warning: {e} is in the config file twice; kept the first");
                }
            }
            None => eprintln!(
                "channel list: {} entries from the database (`scanner config import` loads a file)",
                list.len()
            ),
        }
        let band = band.with_lists(list.into_iter().map(|l| l.entry).collect());
        Ok(Channels {
            plan: crate::plan_of(&band).slots,
            base: Vec::new(),
            overrides: settings.overrides()?,
            settings,
            band: Arc::new(band),
            list: Default::default(),
        })
    }

    pub fn plan(&self) -> &[Slot] {
        &self.plan
    }

    /// Put the flags on a new scanner's slots.
    pub fn start(&mut self, scanner: &mut Scanner) {
        self.read_base(scanner);
        if !self.overrides.is_empty() {
            self.apply(scanner, &mut Vec::new());
            eprintln!("{} channel overrides", self.overrides.len());
        }
        self.publish(scanner);
    }

    fn read_base(&mut self, scanner: &Scanner) {
        let slots = scanner.detector().slots().iter();
        self.base = slots
            .map(|w| (w.slot.freq, w.slot.locked_out, w.slot.priority))
            .collect();
    }

    /// Watch `plan` from now on: the channel list was edited.
    pub fn replan(&mut self, plan: Vec<Slot>, scanner: &mut Scanner, out: &mut Vec<Output>) {
        scanner.replan(&plan, out);
        self.plan = plan;
        self.read_base(scanner);
        self.apply(scanner, out);
        self.publish(scanner);
    }

    /// Put the channel list's flags back, then the overrides on top. Recordings
    /// that become locked out end now (their outputs go into `out`).
    pub fn apply(&self, scanner: &mut Scanner, out: &mut Vec<Output>) {
        let mut ranges = Vec::new();
        for &(freq, locked_out, priority) in &self.base {
            let o = self
                .overrides
                .iter()
                .find(|o| same_freq(o.freq_hz as f64, freq));
            let locked_out = o.and_then(|o| o.locked_out).unwrap_or(locked_out);
            let priority = o.and_then(|o| o.priority).unwrap_or(priority);
            scanner.set_slot_flags(freq, locked_out, priority, out);
        }
        for o in &self.overrides {
            let freq = o.freq_hz as f64;
            let on_slot = self.base.iter().any(|&(f, _, _)| same_freq(f, freq));
            if !on_slot && o.locked_out == Some(true) {
                ranges.push((freq - LOCKOUT_HALF_HZ, freq + LOCKOUT_HALF_HZ));
            }
        }
        scanner.set_lockouts(ranges, out);
    }

    /// Replace the overrides (the full set, as edited in the web UI).
    pub fn replace(&mut self, list: Vec<Override>, scanner: &mut Scanner, out: &mut Vec<Output>) {
        self.overrides = list;
        self.apply(scanner, out);
        self.publish(scanner);
    }

    /// Lock out steady carriers the scanner found (it already has), save
    /// them, and pick up the saved set.
    pub fn add_spurs(
        &mut self,
        spurs: &[f64],
        steady_secs: f64,
        scanner: &mut Scanner,
        out: &mut Vec<Output>,
    ) {
        for &f in spurs {
            eprintln!(
                "  spur  {} steady for {steady_secs:.0} s: recording dropped, locked out (Channels page to review)",
                Hz(f),
            );
            let now = scanner_core::clock::now_ns();
            if let Err(e) =
                self.settings
                    .set(f.round() as i64, Some(true), None, now, SPUR_DETECTOR)
            {
                eprintln!("saving spur lockout: {e}");
            }
        }
        match self.settings.overrides() {
            Ok(list) => self.replace(list, scanner, out),
            Err(e) => eprintln!("reading overrides: {e}"),
        }
    }

    fn publish(&self, scanner: &Scanner) {
        if let Ok(mut g) = self.list.write() {
            *g = channel_list(scanner.detector().slots(), &self.overrides);
        }
    }
}

/// The watched slots as the web channel list shows them, plus lockouts
/// that are not on a watched slot.
fn channel_list(slots: &[WatchedSlot], overrides: &[Override]) -> Vec<ChannelInfo> {
    // Only link to a half that is actually watched (inside the capture).
    let watched = |f: f64| slots.iter().any(|w| same_freq(w.slot.freq, f));
    let overridden = |f: f64| overrides.iter().find(|o| same_freq(o.freq_hz as f64, f));
    slots
        .iter()
        .map(|w| {
            let s = &w.slot;
            ChannelInfo {
                freq_hz: s.freq,
                name: s.name.clone(),
                kind: match s.origin {
                    SlotOrigin::Listed => "channel",
                    SlotOrigin::RepeaterOutput => "repeater_output",
                    SlotOrigin::RepeaterInput => "repeater_input",
                    SlotOrigin::Grid => "grid",
                },
                mode: s.mode.as_str().into(),
                bandwidth_hz: s.bandwidth,
                priority: s.priority,
                locked_out: s.locked_out,
                record: s.record,
                transcribe: s.transcribe,
                wide_audio: s.wide_audio,
                no_decode: !s.decode,
                pair_hz: s.pair.filter(|&f| watched(f)),
                overridden: overridden(s.freq).is_some(),
                spur: overrides
                    .iter()
                    .any(|o| same_freq(o.freq_hz as f64, s.freq) && o.updated_by == SPUR_DETECTOR),
                // One alone is the name and tone already given.
                sites: s
                    .sites
                    .iter()
                    .filter(|_| s.sites.len() > 1)
                    .map(|site| ChannelSite {
                        name: site.name.clone(),
                        tone: site.tone.map(|t| t.label()),
                    })
                    .collect(),
            }
        })
        .chain(
            overrides
                .iter()
                .filter(|o| o.locked_out == Some(true) && !watched(o.freq_hz as f64))
                .map(|o| ChannelInfo {
                    freq_hz: o.freq_hz as f64,
                    name: None,
                    kind: "lockout",
                    mode: "nbfm".into(),
                    bandwidth_hz: 2.0 * LOCKOUT_HALF_HZ,
                    priority: false,
                    locked_out: true,
                    record: true,
                    transcribe: false,
                    wide_audio: false,
                    no_decode: false,
                    pair_hz: None,
                    overridden: true,
                    spur: o.updated_by == SPUR_DETECTOR,
                    sites: Vec::new(),
                }),
        )
        .collect()
}
