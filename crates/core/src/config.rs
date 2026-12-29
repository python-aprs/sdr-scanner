//! Band profiles: the channel plan a scanner instance monitors.
//!
//! Nothing about the band is hard-coded (see PLAN.md 3.7). A TOML file holds
//! one or more `[profiles.<name>]` tables. A profile can `inherit` another and
//! override any field; list entries (`channels`, `repeaters`, `lockouts`,
//! `overload_sources`) are appended to the parent's.
//!
//! [`Profile::channel_plan`] turns a resolved profile into the list of
//! [`Slot`]s the detector watches: explicitly listed channels first, then
//! repeater outputs and inputs, then a fallback grid for anything unlisted.

use crate::channels::Lists;
use crate::tone::Tone;
use crate::units::Hz;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Demodulation mode of a channel slot (PLAN.md 3.8). Only `Nbfm` is
/// implemented today; the others parse so channel lists can be written ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Nbfm,
    Afsk1200,
    Dmr,
    /// Yaesu System Fusion (C4FM)
    Ysf,
    Dstar,
    P25,
    Nxdn,
    Usb,
    Lsb,
    Cw,
    /// FT8 on a USB dial frequency: decoded slot by slot into messages,
    /// with no recordings (see [`crate::ft8`]).
    Ft8,
}

/// Whether two frequencies (Hz) name the same channel. Channels are
/// configured and overridden in whole Hz; within 1 Hz is a match.
pub fn same_freq(a: f64, b: f64) -> bool {
    (a - b).abs() < 1.0
}

impl Mode {
    /// The name used in config files, the index and the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Nbfm => "nbfm",
            Mode::Afsk1200 => "afsk1200",
            Mode::Dmr => "dmr",
            Mode::Ysf => "ysf",
            Mode::Dstar => "dstar",
            Mode::P25 => "p25",
            Mode::Nxdn => "nxdn",
            Mode::Usb => "usb",
            Mode::Lsb => "lsb",
            Mode::Cw => "cw",
            Mode::Ft8 => "ft8",
        }
    }

    /// Time-division modes, where a single radio transmits in bursts.
    pub fn is_tdma(self) -> bool {
        matches!(self, Mode::Dmr)
    }

    /// Single sideband voice: no carrier, power only while someone speaks.
    pub fn is_ssb(self) -> bool {
        matches!(self, Mode::Usb | Mode::Lsb)
    }

    /// The channel bandwidth a slot of this mode gets when its entry (or
    /// segment) does not give one, or `None` to use the profile's.
    pub fn default_bandwidth(self) -> Option<f64> {
        match self {
            Mode::Ft8 => Some(FT8_BANDWIDTH),
            m => m.is_ssb().then_some(SSB_BANDWIDTH),
        }
    }
}

/// Default SSB channel: the audio passband from [`SSB_LOW_HZ`] up, 2.7 kHz
/// wide (200–2900 Hz), as most transceivers' SSB filters.
pub const SSB_BANDWIDTH: f64 = 2700.0;

/// Lowest audio frequency an SSB channel passes. The passband sits this far
/// above the suppressed carrier (USB) or below it (LSB).
pub const SSB_LOW_HZ: f64 = 200.0;

/// FT8 channel: the audio passband WSJT-X searches, 100–3100 Hz above the
/// dial frequency.
pub const FT8_BANDWIDTH: f64 = 3000.0;
/// Lowest audio frequency an FT8 channel passes.
pub const FT8_LOW_HZ: f64 = 100.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub start: Hz,
    pub stop: Hz,
}

impl Span {
    pub fn width(&self) -> f64 {
        self.stop.0 - self.start.0
    }
    pub fn center(&self) -> f64 {
        (self.start.0 + self.stop.0) / 2.0
    }
    pub fn contains(&self, f: f64) -> bool {
        f >= self.start.0 && f <= self.stop.0
    }
}

/// An explicitly listed channel; unset fields fall back to the profile.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelEntry {
    pub freq: Hz,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bandwidth: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deviation: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub priority: bool,
    /// Never opened: not decoded, played or recorded.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked_out: bool,
    /// False only plays it live. Defaults to true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<bool>,
    /// Have every recording on it transcribed (speech to text), which costs
    /// money.
    #[serde(default, skip_serializing_if = "is_false")]
    pub transcribe: bool,
    /// Record FM audio up to about 6.8 kHz instead of 3.4 (see
    /// [`Slot::wide_audio`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wide_audio: Option<bool>,
    /// False keeps the channel's recordings out of the decode queue (see
    /// [`Slot::decode`]). Defaults to true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode: Option<bool>,
    /// CTCSS tone in Hz the channel is known to use, informational for now
    /// (compare with the tone tagged on each recording).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<f64>,
    /// What is known about who or what uses it, shown on the Channels page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// A repeater pair: creates an output slot and, if `monitor_input`, an input
/// slot at `output + offset`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepeaterEntry {
    pub name: String,
    pub output: Hz,
    pub offset: Hz,
    /// CTCSS tone in Hz. A recording with another one is not this
    /// repeater's; see `sites` for outputs shared by several.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<f64>,
    /// DCS code (octal, `"023"`), used like `tone`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dcs: Option<String>,
    /// For an output shared by several repeaters (frequency reuse, or a
    /// linked system whose sites use different tones): each repeater with
    /// its tone. A recording on the slot whose tone matches one site's is
    /// named after that site; the slot itself, and a recording with no tone,
    /// is named after the first. A tone no site lists names nobody.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<RepeaterSite>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub monitor_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bandwidth: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deviation: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub priority: bool,
    /// See [`ChannelEntry::locked_out`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked_out: bool,
    /// See [`ChannelEntry::record`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<bool>,
    /// See [`ChannelEntry::transcribe`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub transcribe: bool,
    /// As for a channel (see [`ChannelEntry::wide_audio`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wide_audio: Option<bool>,
    /// As for a channel (see [`ChannelEntry::decode`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode: Option<bool>,
    /// Informational fields carried through from coordinator lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    /// What else is known about it, shown on the Channels page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl RepeaterEntry {
    /// Why its tones or sites make no sense, if they don't.
    pub fn check(&self) -> Result<(), String> {
        let bad = |msg: String| format!("repeater {:?}: {msg}", self.name);
        if let Some(d) = &self.dcs {
            parse_dcs(d).map_err(bad)?;
        }
        if self.sites.len() == 1 {
            return Err(bad(
                "`sites` lists one site; put its tone on the entry".into()
            ));
        }
        if !self.sites.is_empty() && (self.tone.is_some() || self.dcs.is_some()) {
            return Err(bad("with `sites`, give each site its tone instead".into()));
        }
        for site in &self.sites {
            if site.label().is_none() {
                return Err(bad("a site needs a `name`, `call` or `location`".into()));
            }
            site.tone().map_err(bad)?;
            site.tone_out().map_err(bad)?;
        }
        Ok(())
    }
}

/// One of the repeaters sharing an output (see [`RepeaterEntry::sites`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepeaterSite {
    /// Defaults to `call location`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// CTCSS tone in Hz: the access tone stations send on the input, and
    /// the output's too unless `tone_out`/`dcs_out` says otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<f64>,
    /// DCS code (octal, `"023"`); either polarity matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dcs: Option<String>,
    /// The CTCSS tone the repeater itself transmits on its output, where
    /// it differs from the access tone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone_out: Option<f64>,
    /// The DCS code it transmits, where it differs from the access code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dcs_out: Option<String>,
}

impl RepeaterSite {
    /// The name recordings matched to this site get.
    pub fn label(&self) -> Option<String> {
        if let Some(n) = &self.name {
            return Some(n.clone());
        }
        let parts: Vec<&str> = [&self.call, &self.location]
            .into_iter()
            .flatten()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// The tone stations send to this site (its input), if it lists one.
    fn tone(&self) -> Result<Option<Tone>, String> {
        tone_of(self.tone, &self.dcs)
    }

    /// The tone this site transmits on its output.
    fn tone_out(&self) -> Result<Option<Tone>, String> {
        match (self.tone_out, &self.dcs_out) {
            (None, None) => self.tone(),
            (f, d) => tone_of(f, d).map_err(|e| format!("output {e}")),
        }
    }
}

fn tone_of(tone: Option<f64>, dcs: &Option<String>) -> Result<Option<Tone>, String> {
    match (tone, dcs) {
        (Some(_), Some(_)) => Err("set `tone` or `dcs`, not both".into()),
        (Some(f), None) if (60.0..=260.0).contains(&f) => Ok(Some(Tone::Ctcss(f as f32))),
        (Some(f), None) => Err(format!("tone {f} Hz is outside 60–260 Hz")),
        (None, Some(d)) => parse_dcs(d).map(Some),
        (None, None) => Ok(None),
    }
}

/// A DCS code as config files write it: octal, with an optional leading
/// `D` and trailing `N`/`I` (ignored: either polarity matches).
fn parse_dcs(text: &str) -> Result<Tone, String> {
    let t = text.trim().trim_start_matches(['D', 'd']);
    let t = t.trim_end_matches(['N', 'n', 'I', 'i']);
    match u16::from_str_radix(t, 8) {
        Ok(code) if code < 0o1000 && !t.is_empty() => Ok(Tone::Dcs {
            code,
            inverted: false,
        }),
        _ => Err(format!("DCS code {text:?} is not three octal digits")),
    }
}

/// A frequency or range whose slots stay on the spectrum but are not recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockoutEntry {
    pub start: Hz,
    /// If absent, the lockout covers the single channel at `start`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A transmitter close enough to the antenna to overload the receiver,
/// such as a repeater on the same tower. Its key-up puts phantom copies of
/// its signal across the band (intermod and ADC clipping products); while
/// it is on the air and those appear, only overload sources may start new
/// recordings (see `DetectorParams::overload_sources`). Its own channel is
/// still recorded: a listed channel or repeater output at `freq` is used,
/// otherwise one is added.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverloadSourceEntry {
    pub freq: Hz,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A sub-band with its own mode, such as the SSB and weak-signal part of
/// 2 m. Fallback grid slots inside it use its mode, bandwidth and spacing
/// instead of the profile's, and listed channels inside it default to its
/// mode and bandwidth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentEntry {
    pub start: Hz,
    pub stop: Hz,
    pub mode: Mode,
    /// Grid spacing inside the segment; defaults to the bandwidth, so the
    /// windows tile it edge to edge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spacing: Option<Hz>,
    /// Channel bandwidth; defaults to the mode's (2.7 kHz for SSB), else
    /// the profile's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bandwidth: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl SegmentEntry {
    /// Whether `f` is inside: start inclusive, stop exclusive, so two
    /// segments can share an edge.
    pub fn contains(&self, f: f64) -> bool {
        f >= self.start.0 && f < self.stop.0
    }
}

fn default_true() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

fn is_false(b: &bool) -> bool {
    !b
}

/// A profile exactly as written in the file, before inheritance.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawProfile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inherit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spacing: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bandwidth: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deviation: Option<Hz>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deemphasis: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Add fallback grid slots between listed channels (default true).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<bool>,
    /// Also put grid slots on every multiple of this step (e.g. 10 kHz for
    /// 2 m simplex, which sits on 10 and 20 kHz steps off the 25 kHz grid).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simplex_spacing: Option<Hz>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<ChannelEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeaters: Vec<RepeaterEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lockouts: Vec<LockoutEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<SegmentEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overload_sources: Vec<OverloadSourceEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Other config files merged into this one by [`ConfigFile::load`],
    /// relative to this file. A profile in an included file adds its
    /// channels, repeaters and lockouts to the same-named profile here, and
    /// may set a setting only where this file leaves it out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, RawProfile>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("parsing config: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("no profile named {0:?}")]
    UnknownProfile(String),
    #[error("profile {0:?} inherits from itself (cycle through {1:?})")]
    InheritCycle(String, String),
    #[error("profile {profile:?}: missing required field `{field}`")]
    Missing {
        profile: String,
        field: &'static str,
    },
    #[error("profile {profile:?}: {msg}")]
    Invalid { profile: String, msg: String },
    #[error("{path}: {source}")]
    In {
        path: String,
        source: Box<ConfigError>,
    },
    #[error("{0} includes itself")]
    IncludeCycle(String),
}

impl ConfigFile {
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        Ok(toml::from_str(text)?)
    }

    /// Read `path` and merge in the files it includes. [`ConfigFile::parse`]
    /// leaves `include` unresolved, since text has no directory.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        Self::load_from(path, &mut Vec::new())
    }

    fn load_from(path: &Path, stack: &mut Vec<std::path::PathBuf>) -> Result<Self, ConfigError> {
        let shown = path.display().to_string();
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: shown.clone(),
            source,
        })?;
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if stack.contains(&key) {
            return Err(ConfigError::IncludeCycle(shown));
        }
        let wrap = |e: ConfigError| match e {
            e
            @ (ConfigError::In { .. } | ConfigError::Io { .. } | ConfigError::IncludeCycle(_)) => e,
            e => ConfigError::In {
                path: shown.clone(),
                source: Box::new(e),
            },
        };
        let mut cfg = Self::parse(&text).map_err(wrap)?;
        stack.push(key);
        let dir = path.parent().unwrap_or(Path::new(""));
        for inc in std::mem::take(&mut cfg.include) {
            let other = Self::load_from(&dir.join(&inc), stack)?;
            cfg.merge(other).map_err(wrap)?;
        }
        stack.pop();
        Ok(cfg)
    }

    /// Merge an included file's profiles into this file's.
    fn merge(&mut self, other: ConfigFile) -> Result<(), ConfigError> {
        for (name, add) in other.profiles {
            let Some(base) = self.profiles.get_mut(&name) else {
                self.profiles.insert(name, add);
                continue;
            };
            let clash = |field: &'static str| ConfigError::Invalid {
                profile: name.clone(),
                msg: format!("`{field}` is set both here and in an included file"),
            };
            macro_rules! fill {
                ($($f:ident),*) => {$(
                    if add.$f.is_some() {
                        if base.$f.is_some() {
                            return Err(clash(stringify!($f)));
                        }
                        base.$f = add.$f;
                    }
                )*};
            }
            fill!(
                inherit,
                span,
                spacing,
                offset,
                bandwidth,
                deviation,
                audio_rate,
                deemphasis,
                mode,
                grid,
                simplex_spacing
            );
            base.channels.extend(add.channels);
            base.repeaters.extend(add.repeaters);
            base.lockouts.extend(add.lockouts);
            base.segments.extend(add.segments);
            base.overload_sources.extend(add.overload_sources);
        }
        Ok(())
    }

    /// Resolve `name`, applying its `inherit` chain.
    pub fn profile(&self, name: &str) -> Result<Profile, ConfigError> {
        Profile::from_raw(name, self.merged(name)?)
    }

    /// The profile of this file to load into the list of `name`: the one
    /// called that, else the only one.
    pub fn profile_for(&self, name: &str) -> Result<&str, String> {
        if let Some((own, _)) = self.profiles.get_key_value(name) {
            return Ok(own);
        }
        let names: Vec<&str> = self.profiles.keys().map(|k| k.as_str()).collect();
        match names[..] {
            [one] => Ok(one),
            [] => Err("the file has no [profiles.…] in it".into()),
            _ => Err(format!(
                "the file has no profile {name:?}, but {}",
                names.join(", ")
            )),
        }
    }

    /// The channels, repeaters and lockouts of `name` and what it inherits.
    /// The profile need not be complete: a file may hold only these.
    pub fn lists(&self, name: &str) -> Result<Lists, ConfigError> {
        let r = self.merged(name)?;
        Ok(Lists {
            channels: r.channels,
            repeaters: r.repeaters,
            lockouts: r.lockouts,
        })
    }

    fn merged(&self, name: &str) -> Result<RawProfile, ConfigError> {
        let mut chain = Vec::new();
        let mut cur = name.to_string();
        loop {
            if chain.contains(&cur) {
                return Err(ConfigError::InheritCycle(name.to_string(), cur));
            }
            let raw = self
                .profiles
                .get(&cur)
                .ok_or_else(|| ConfigError::UnknownProfile(cur.clone()))?;
            chain.push(cur.clone());
            match &raw.inherit {
                Some(parent) => cur = parent.clone(),
                None => break,
            }
        }
        // Merge from the root ancestor down to `name`.
        let mut merged = RawProfile::default();
        for n in chain.iter().rev() {
            let r = &self.profiles[n];
            macro_rules! take {
                ($($f:ident),*) => { $( if r.$f.is_some() { merged.$f = r.$f.clone(); } )* };
            }
            take!(
                span,
                spacing,
                offset,
                bandwidth,
                deviation,
                audio_rate,
                deemphasis,
                mode,
                grid,
                simplex_spacing
            );
            merged.channels.extend(r.channels.iter().cloned());
            merged.repeaters.extend(r.repeaters.iter().cloned());
            merged.lockouts.extend(r.lockouts.iter().cloned());
            merged.segments.extend(r.segments.iter().cloned());
            merged
                .overload_sources
                .extend(r.overload_sources.iter().cloned());
        }
        Ok(merged)
    }
}

/// A fully resolved band profile.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub name: String,
    pub span: Span,
    pub spacing: Option<Hz>,
    pub offset: Hz,
    pub bandwidth: Hz,
    pub deviation: Hz,
    pub audio_rate: u32,
    pub deemphasis: bool,
    pub mode: Mode,
    pub grid: bool,
    pub simplex_spacing: Option<Hz>,
    pub channels: Vec<ChannelEntry>,
    pub repeaters: Vec<RepeaterEntry>,
    pub lockouts: Vec<LockoutEntry>,
    pub segments: Vec<SegmentEntry>,
    pub overload_sources: Vec<OverloadSourceEntry>,
}

impl Profile {
    /// Its channels, repeaters and lockouts.
    pub fn lists(&self) -> Lists {
        Lists {
            channels: self.channels.clone(),
            repeaters: self.repeaters.clone(),
            lockouts: self.lockouts.clone(),
        }
    }

    /// This profile with other channels, repeaters and lockouts.
    pub fn with_lists(&self, l: Lists) -> Profile {
        Profile {
            channels: l.channels,
            repeaters: l.repeaters,
            lockouts: l.lockouts,
            ..self.clone()
        }
    }

    /// The profile as a config file that gives it back.
    pub fn to_config(&self) -> ConfigFile {
        let raw = RawProfile {
            inherit: None,
            span: Some(self.span),
            spacing: self.spacing,
            offset: Some(self.offset).filter(|o| o.0 != 0.0),
            bandwidth: Some(self.bandwidth),
            deviation: Some(self.deviation),
            audio_rate: Some(self.audio_rate),
            deemphasis: Some(self.deemphasis),
            mode: Some(self.mode),
            grid: Some(self.grid),
            simplex_spacing: self.simplex_spacing,
            channels: self.channels.clone(),
            repeaters: self.repeaters.clone(),
            lockouts: self.lockouts.clone(),
            segments: self.segments.clone(),
            overload_sources: self.overload_sources.clone(),
        };
        ConfigFile {
            include: Vec::new(),
            profiles: [(self.name.clone(), raw)].into(),
        }
    }

    fn from_raw(name: &str, r: RawProfile) -> Result<Self, ConfigError> {
        let missing = |field| ConfigError::Missing {
            profile: name.to_string(),
            field,
        };
        let invalid = |msg: String| ConfigError::Invalid {
            profile: name.to_string(),
            msg,
        };
        let span = r.span.ok_or_else(|| missing("span"))?;
        let bandwidth = r.bandwidth.ok_or_else(|| missing("bandwidth"))?;
        let deviation = r.deviation.ok_or_else(|| missing("deviation"))?;
        let grid = r.grid.unwrap_or(true);
        if span.stop.0 <= span.start.0 {
            return Err(invalid(format!(
                "span stop {} must be above start {}",
                span.stop, span.start
            )));
        }
        if bandwidth.0 <= 0.0 {
            return Err(invalid("bandwidth must be positive".into()));
        }
        if grid {
            match r.spacing {
                None => return Err(missing("spacing")),
                Some(s) if s.0 <= 0.0 => return Err(invalid("spacing must be positive".into())),
                _ => {}
            }
        }
        if r.simplex_spacing.is_some_and(|s| s.0 <= 0.0) {
            return Err(invalid("simplex_spacing must be positive".into()));
        }
        for (i, seg) in r.segments.iter().enumerate() {
            let at = format!("segment {}–{}", seg.start, seg.stop);
            if seg.stop.0 <= seg.start.0 {
                return Err(invalid(format!("{at}: stop must be above start")));
            }
            if seg.spacing.is_some_and(|s| s.0 <= 0.0) || seg.bandwidth.is_some_and(|b| b.0 <= 0.0)
            {
                return Err(invalid(format!(
                    "{at}: spacing and bandwidth must be positive"
                )));
            }
            if let Some(o) = r.segments[..i]
                .iter()
                .find(|o| o.start.0 < seg.stop.0 && seg.start.0 < o.stop.0)
            {
                return Err(invalid(format!(
                    "{at} overlaps segment {}–{}",
                    o.start, o.stop
                )));
            }
        }
        for rep in &r.repeaters {
            rep.check().map_err(invalid)?;
        }
        Ok(Profile {
            name: name.to_string(),
            span,
            spacing: r.spacing,
            offset: r.offset.unwrap_or_default(),
            bandwidth,
            deviation,
            audio_rate: r.audio_rate.unwrap_or(8000),
            deemphasis: r.deemphasis.unwrap_or(true),
            mode: r.mode.unwrap_or_default(),
            grid,
            simplex_spacing: r.simplex_spacing,
            channels: r.channels,
            repeaters: r.repeaters,
            lockouts: r.lockouts,
            segments: r.segments,
            overload_sources: r.overload_sources,
        })
    }

    /// The segment `freq` falls in, if any.
    pub fn segment_at(&self, freq: f64) -> Option<&SegmentEntry> {
        self.segments.iter().find(|s| s.contains(freq))
    }

    /// Mode and bandwidth for a slot at `freq` whose entry sets neither:
    /// its segment's, else the profile's. A mode with its own default
    /// bandwidth (SSB) gets that rather than the profile's FM channel.
    fn defaults_at(&self, freq: f64, mode: Option<Mode>, bandwidth: Option<Hz>) -> (Mode, f64) {
        let seg = self.segment_at(freq);
        let mode = mode.or(seg.map(|s| s.mode)).unwrap_or(self.mode);
        let bw = bandwidth
            .or(seg.filter(|s| s.mode == mode).and_then(|s| s.bandwidth))
            .map(|b| b.0)
            .or(mode.default_bandwidth())
            .unwrap_or(self.bandwidth.0);
        (mode, bw)
    }

    /// Spacing of a segment's grid.
    fn segment_spacing(&self, seg: &SegmentEntry) -> f64 {
        seg.spacing
            .map(|s| s.0)
            .unwrap_or_else(|| self.defaults_at(seg.start.0, None, None).1)
    }

    fn grid_slot(&self, freq: f64) -> Slot {
        let (mode, bandwidth) = self.defaults_at(freq, None, None);
        Slot {
            freq,
            bandwidth,
            deviation: self.deviation.0,
            mode,
            priority: false,
            locked_out: false,
            record: true,
            transcribe: false,
            wide_audio: false,
            decode: true,
            name: None,
            origin: SlotOrigin::Grid,
            pair: None,
            sites: Vec::new(),
        }
    }

    /// Build the list of slots the detector watches, sorted by frequency.
    pub fn channel_plan(&self) -> ChannelPlan {
        let mut warnings = Vec::new();
        let mut explicit: Vec<Slot> = Vec::new();

        let mut push = |slot: Slot, warnings: &mut Vec<String>| {
            if !self.span.contains(slot.freq) {
                warnings.push(format!(
                    "{} at {} is outside the span {}–{}; skipped",
                    slot.label(),
                    Hz(slot.freq),
                    self.span.start,
                    self.span.stop
                ));
                return;
            }
            if let Some(existing) = explicit.iter().find(|e| same_freq(e.freq, slot.freq)) {
                warnings.push(format!(
                    "{} at {} duplicates {}; keeping the first",
                    slot.label(),
                    Hz(slot.freq),
                    existing.label()
                ));
                return;
            }
            explicit.push(slot);
        };

        for c in &self.channels {
            let (mode, bandwidth) = self.defaults_at(c.freq.0, c.mode, c.bandwidth);
            push(
                Slot {
                    freq: c.freq.0,
                    bandwidth,
                    deviation: c.deviation.unwrap_or(self.deviation).0,
                    mode,
                    priority: c.priority,
                    locked_out: c.locked_out,
                    record: c.record.unwrap_or(true),
                    transcribe: c.transcribe,
                    wide_audio: c.wide_audio.unwrap_or(false),
                    decode: c.decode.unwrap_or(true),
                    name: c.name.clone(),
                    origin: SlotOrigin::Listed,
                    pair: None,
                    sites: Vec::new(),
                },
                &mut warnings,
            );
        }
        for r in &self.repeaters {
            // One with its output to itself is a site too, if its tone is
            // known: another tone there is another repeater's.
            let alone = [RepeaterSite {
                name: Some(r.name.clone()),
                tone: r.tone,
                dcs: r.dcs.clone(),
                ..Default::default()
            }];
            let sharing = match &r.sites[..] {
                [] if r.tone.is_some() || r.dcs.is_some() => &alone[..],
                sites => sites,
            };
            // Repeaters are FM-family: a segment's mode is not theirs.
            let mode = r.mode.unwrap_or(self.mode);
            let bandwidth = r
                .bandwidth
                .map(|b| b.0)
                .or(mode.default_bandwidth())
                .unwrap_or(self.bandwidth.0);
            let base = Slot {
                freq: r.output.0,
                bandwidth,
                deviation: r.deviation.unwrap_or(self.deviation).0,
                mode,
                priority: r.priority,
                locked_out: r.locked_out,
                record: r.record.unwrap_or(true),
                transcribe: r.transcribe,
                name: sharing
                    .first()
                    .and_then(RepeaterSite::label)
                    .or_else(|| Some(r.name.clone())),
                wide_audio: r.wide_audio.unwrap_or(false),
                decode: r.decode.unwrap_or(true),
                origin: SlotOrigin::RepeaterOutput,
                pair: r.monitor_input.then_some(r.output.0 + r.offset.0),
                sites: sharing
                    .iter()
                    .map(|s| SlotSite {
                        name: s.label().unwrap_or_default(),
                        tone: s.tone_out().unwrap_or_default(),
                    })
                    .collect(),
            };
            if r.monitor_input {
                // The input carries what stations send: the access tones.
                let input = Slot {
                    freq: r.output.0 + r.offset.0,
                    origin: SlotOrigin::RepeaterInput,
                    pair: Some(r.output.0),
                    sites: sharing
                        .iter()
                        .map(|s| SlotSite {
                            name: s.label().unwrap_or_default(),
                            tone: s.tone().unwrap_or_default(),
                        })
                        .collect(),
                    ..base.clone()
                };
                push(base, &mut warnings);
                push(input, &mut warnings);
            } else {
                push(base, &mut warnings);
            }
        }

        // An overload source with no channel of its own gets one, so its
        // transmissions are recorded on a slot centred on it.
        for o in &self.overload_sources {
            let f = o.freq.0;
            let listed = self.channels.iter().any(|c| same_freq(c.freq.0, f))
                || self.repeaters.iter().any(|r| {
                    same_freq(r.output.0, f)
                        || (r.monitor_input && same_freq(r.output.0 + r.offset.0, f))
                });
            if listed {
                continue;
            }
            let (mode, bandwidth) = self.defaults_at(o.freq.0, None, None);
            push(
                Slot {
                    freq: o.freq.0,
                    bandwidth,
                    deviation: self.deviation.0,
                    mode,
                    priority: false,
                    locked_out: false,
                    record: true,
                    transcribe: false,
                    wide_audio: false,
                    decode: true,
                    name: o.name.clone(),
                    origin: SlotOrigin::Listed,
                    pair: None,
                    sites: Vec::new(),
                },
                &mut warnings,
            );
        }

        let mut slots = explicit.clone();
        if self.grid {
            // The grid raster, plus the simplex raster if there is one.
            let raster = |step: f64, off: f64| {
                let first = ((self.span.start.0 - off) / step).ceil() as i64;
                let last = ((self.span.stop.0 - off) / step).floor() as i64;
                (first..=last).map(move |k| k as f64 * step + off)
            };
            let mut freqs: Vec<f64> = raster(self.spacing.expect("validated").0, self.offset.0)
                .chain(
                    self.simplex_spacing
                        .into_iter()
                        .flat_map(|s| raster(s.0, 0.0)),
                )
                // A segment replaces the profile's grid with its own.
                .filter(|&f| self.segment_at(f).is_none())
                .collect();
            for seg in &self.segments {
                let step = self.segment_spacing(seg);
                let n = ((seg.stop.0 - seg.start.0) / step).ceil() as i64;
                freqs.extend(
                    (0..n)
                        .map(|k| seg.start.0 + k as f64 * step)
                        .filter(|&f| self.span.contains(f) && seg.contains(f)),
                );
            }
            freqs.sort_by(f64::total_cmp);
            freqs.dedup_by(|a, b| same_freq(*a, *b));
            for f in freqs {
                // Only a grid position inside an explicit slot's channel is
                // left out; one just past its edge (10 kHz from a repeater on
                // 2 m) stays, so an off-raster signal between two explicit
                // slots is still caught.
                let g = self.grid_slot(f);
                // An FT8 channel keeps its whole passband: a grid slot
                // reaching into it would record the FT8 tones as SSB.
                let taken = explicit.iter().any(|e| {
                    let gap = (e.passband_centre() - g.passband_centre()).abs();
                    if e.mode == Mode::Ft8 {
                        gap < (e.bandwidth + g.bandwidth) / 2.0
                    } else {
                        gap < e.bandwidth / 2.0
                    }
                });
                if !taken {
                    slots.push(g);
                }
            }
            // Two explicit slots with no grid slot between them and a gap
            // between their channels (repeaters 20 kHz apart on a 25 kHz
            // grid, the grid positions near them all taken): watch the gap
            // from its middle, or a signal there opens neither.
            slots.sort_by(|a, b| a.freq.total_cmp(&b.freq));
            let mut gaps = Vec::new();
            for w in slots.windows(2) {
                let (a, b) = (&w[0], &w[1]);
                let (edge_a, edge_b) = (
                    a.passband_centre() + a.bandwidth / 2.0,
                    b.passband_centre() - b.bandwidth / 2.0,
                );
                if a.origin != SlotOrigin::Grid && b.origin != SlotOrigin::Grid && edge_b > edge_a {
                    gaps.push((a.freq + b.freq) / 2.0);
                }
            }
            slots.extend(gaps.into_iter().map(|f| self.grid_slot(f)));
        }

        for l in &self.lockouts {
            for s in slots.iter_mut() {
                let hit = match l.stop {
                    Some(stop) => s.freq >= l.start.0 && s.freq <= stop.0,
                    None => (s.freq - l.start.0).abs() <= s.bandwidth / 2.0,
                };
                if hit {
                    s.locked_out = true;
                }
            }
        }

        slots.sort_by(|a, b| a.freq.total_cmp(&b.freq));
        ChannelPlan { slots, warnings }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotOrigin {
    Listed,
    RepeaterOutput,
    RepeaterInput,
    Grid,
}

/// Audio rate of slots with [`Slot::wide_audio`].
pub const WIDE_AUDIO_RATE: u32 = 16_000;

impl SlotOrigin {
    /// The name stored in the recordings index.
    pub fn as_str(self) -> &'static str {
        match self {
            SlotOrigin::Listed => "listed",
            SlotOrigin::RepeaterOutput => "repeateroutput",
            SlotOrigin::RepeaterInput => "repeaterinput",
            SlotOrigin::Grid => "grid",
        }
    }
}

/// One frequency the detector watches.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub freq: f64,
    pub bandwidth: f64,
    pub deviation: f64,
    pub mode: Mode,
    pub priority: bool,
    /// Shown on the spectrum, but never opened.
    pub locked_out: bool,
    /// False only plays it live.
    pub record: bool,
    /// Have its recordings transcribed.
    pub transcribe: bool,
    /// FM audio is recorded at [`WIDE_AUDIO_RATE`], for data modes that use
    /// more than the voice band (VARA FM wide). It takes twice the space.
    pub wide_audio: bool,
    /// Recordings are looked through for data modes afterwards, where `serve`
    /// runs with `--decode`.
    pub decode: bool,
    pub name: Option<String>,
    pub origin: SlotOrigin,
    /// For a repeater with its input monitored too: the other half's
    /// frequency (the input for an output slot, and the reverse).
    pub pair: Option<f64>,
    /// For a repeater output (and its input): each repeater on it with its
    /// tone, to tell recordings apart by the tone heard. Empty for one
    /// repeater alone whose tone isn't known, and for other channels.
    pub sites: Vec<SlotSite>,
}

/// One of the repeaters sharing a slot.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotSite {
    pub name: String,
    pub tone: Option<Tone>,
}

/// Whether a heard tone is the one a site lists: CTCSS within 1 Hz (the
/// closest standard tones are 2.5 Hz apart), DCS by code in either polarity.
/// Recordings from before 2026-12-29 can have 118.8 Hz tagged as D074 or
/// D174 (see [`crate::tone::ToneDetector::detect`]).
fn tone_matches(heard: &Tone, listed: &Tone) -> bool {
    match (heard, listed) {
        (Tone::Ctcss(a), Tone::Ctcss(b)) => (a - b).abs() < 1.0,
        (Tone::Dcs { code: a, .. }, Tone::Dcs { code: b, .. }) => a == b,
        (Tone::Dcs { code, .. }, Tone::Ctcss(b)) => {
            matches!(code, 0o074 | 0o174) && (b - 118.8).abs() < 1.0
        }
        _ => false,
    }
}

impl Slot {
    /// Centre of the RF passband: the slot frequency, except for SSB,
    /// where the frequency is the suppressed carrier (the dial frequency,
    /// as hams give it) and the passband sits above it (USB) or below it
    /// (LSB), from [`SSB_LOW_HZ`] out; and FT8, where the passband is
    /// [`FT8_LOW_HZ`] up from the dial frequency.
    pub fn passband_centre(&self) -> f64 {
        self.freq + self.passband_offset()
    }

    /// [`Slot::passband_centre`] relative to the slot frequency.
    pub fn passband_offset(&self) -> f64 {
        let half = SSB_LOW_HZ + self.bandwidth / 2.0;
        match self.mode {
            Mode::Usb => half,
            Mode::Lsb => -half,
            Mode::Ft8 => FT8_LOW_HZ + self.bandwidth / 2.0,
            _ => 0.0,
        }
    }

    /// Whether a transmission on this slot could go on as one on `other`:
    /// the same frequency, received the same way. Names, flags and the
    /// repeater's other half may differ.
    pub fn same_channel(&self, other: &Slot) -> bool {
        let radio = |s: &Slot| Slot {
            freq: 0.0,
            priority: false,
            locked_out: false,
            record: true,
            transcribe: false,
            decode: true,
            name: None,
            pair: None,
            sites: Vec::new(),
            ..s.clone()
        };
        same_freq(self.freq, other.freq) && radio(self) == radio(other)
    }

    /// The channel name for a transmission on this slot that carried
    /// `tone`: the first repeater whose tone it is, or failing that the
    /// first whose tone isn't known. `None` where every repeater here has
    /// another tone: it is one the list doesn't have. With no tone heard
    /// (a repeater may identify without its tone), the slot's own name,
    /// which is its first repeater's.
    pub fn name_for(&self, tone: Option<&Tone>) -> Option<String> {
        let Some(heard) = tone.filter(|_| !self.sites.is_empty()) else {
            return self.name.clone();
        };
        let matches = |s: &&SlotSite| s.tone.as_ref().is_some_and(|t| tone_matches(heard, t));
        self.sites
            .iter()
            .find(matches)
            .or_else(|| self.sites.iter().find(|s| s.tone.is_none()))
            .map(|s| s.name.clone())
    }

    pub fn label(&self) -> String {
        let kind = match self.origin {
            SlotOrigin::Listed => "channel",
            SlotOrigin::RepeaterOutput => "repeater output",
            SlotOrigin::RepeaterInput => "repeater input",
            SlotOrigin::Grid => "grid slot",
        };
        match &self.name {
            Some(n) => format!("{kind} {n:?}"),
            None => kind.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelPlan {
    pub slots: Vec<Slot>,
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_the_stored_and_parsed_forms() {
        // The index has always stored lowercase Debug names; keep them.
        use SlotOrigin::*;
        for o in [Listed, RepeaterOutput, RepeaterInput, Grid] {
            assert_eq!(o.as_str(), format!("{o:?}").to_lowercase());
        }
        use Mode::*;
        for m in [Nbfm, Afsk1200, Dmr, Ysf, Dstar, P25, Nxdn, Usb, Lsb, Cw] {
            assert_eq!(m.as_str(), format!("{m:?}").to_lowercase());
            #[derive(Deserialize)]
            struct W {
                mode: Mode,
            }
            let w: W = toml::from_str(&format!("mode = \"{}\"", m.as_str())).unwrap();
            assert_eq!(w.mode, m);
        }
    }

    const EXAMPLE: &str = r#"
[profiles.2m-25k]
span       = { start = "144.000 MHz", stop = "148.000 MHz" }
spacing    = "25 kHz"
bandwidth  = "16 kHz"
deviation  = "5 kHz"

[[profiles.2m-25k.channels]]
freq = "146.5200 MHz"
name = "National simplex"
bandwidth = "11 kHz"
deviation = "2.5 kHz"
priority = true

[[profiles.2m-25k.channels]]
freq = "144.3900 MHz"
name = "APRS"
mode = "afsk1200"
record = false

[[profiles.2m-25k.repeaters]]
name = "Example"
output = "146.8400 MHz"
offset = "-600 kHz"
tone = 100.0

[[profiles.2m-25k.lockouts]]
start = "144.000 MHz"
stop  = "144.300 MHz"
reason = "CW/SSB/weak signal"

[profiles.2m-12k5]
inherit   = "2m-25k"
spacing   = "12.5 kHz"
bandwidth = "11 kHz"
deviation = "2.5 kHz"
"#;

    fn plan(name: &str) -> ChannelPlan {
        ConfigFile::parse(EXAMPLE)
            .unwrap()
            .profile(name)
            .unwrap()
            .channel_plan()
    }

    fn slot_at(p: &ChannelPlan, f: f64) -> &Slot {
        p.slots
            .iter()
            .find(|s| same_freq(s.freq, f))
            .unwrap_or_else(|| panic!("no slot at {f}"))
    }

    #[test]
    fn resolves_defaults() {
        let p = ConfigFile::parse(EXAMPLE)
            .unwrap()
            .profile("2m-25k")
            .unwrap();
        assert_eq!(p.audio_rate, 8000);
        assert!(p.deemphasis);
        assert_eq!(p.mode, Mode::Nbfm);
        assert_eq!(p.offset, Hz(0.0));
    }

    #[test]
    fn wide_audio_is_a_channels_own_option() {
        let wide = EXAMPLE.replacen(
            "name = \"National simplex\"",
            "name = \"National simplex\"\nwide_audio = true",
            1,
        );
        let p = ConfigFile::parse(&wide).unwrap().profile("2m-25k").unwrap();
        let slots: Vec<f64> = (p.channel_plan().slots.iter())
            .filter(|s| s.wide_audio)
            .map(|s| s.freq)
            .collect();
        assert_eq!(slots, [146.52e6]);
    }

    #[test]
    fn a_channel_can_opt_out_of_decoding() {
        let off = EXAMPLE.replacen(
            "name = \"National simplex\"",
            "name = \"National simplex\"\ndecode = false",
            1,
        );
        let p = ConfigFile::parse(&off).unwrap().profile("2m-25k").unwrap();
        let slots: Vec<f64> = (p.channel_plan().slots.iter())
            .filter(|s| !s.decode)
            .map(|s| s.freq)
            .collect();
        assert_eq!(slots, [146.52e6]);
    }

    #[test]
    fn listed_channels_override_profile() {
        let p = plan("2m-25k");
        let s = slot_at(&p, 146.52e6);
        assert_eq!(s.bandwidth, 11e3);
        assert!(s.priority);
        assert_eq!(s.origin, SlotOrigin::Listed);
        assert_eq!(slot_at(&p, 144.39e6).mode, Mode::Afsk1200);
        assert!(!slot_at(&p, 144.39e6).record);
    }

    #[test]
    fn repeater_creates_output_and_input() {
        let p = plan("2m-25k");
        assert_eq!(slot_at(&p, 146.84e6).origin, SlotOrigin::RepeaterOutput);
        let input = slot_at(&p, 146.24e6);
        assert_eq!(input.origin, SlotOrigin::RepeaterInput);
        assert_eq!(input.name.as_deref(), Some("Example"));
    }

    #[test]
    fn grid_fills_gaps_without_duplicating_listed() {
        let p = plan("2m-25k");
        // 4 MHz / 25 kHz + 1 = 161 grid positions; 4 are taken by explicit slots
        // that sit on the grid (146.52, 144.39 is off-grid, 146.84, 146.24).
        let grid = p
            .slots
            .iter()
            .filter(|s| s.origin == SlotOrigin::Grid)
            .count();
        let explicit = p.slots.len() - grid;
        assert_eq!(explicit, 4);
        // Only grid positions inside an explicit slot's channel are dropped:
        // 146.525 is 5 kHz from 146.52 (11 kHz wide). 144.400 is 10 kHz from
        // 144.39, past its 8 kHz half-channel, so it stays to catch signals
        // between 144.39's channel and 144.425.
        assert!(p.slots.iter().all(|s| (s.freq - 146.525e6).abs() > 1.0));
        assert!(p.slots.iter().any(|s| (s.freq - 144.375e6).abs() < 1.0));
        assert!(p.slots.iter().any(|s| (s.freq - 144.400e6).abs() < 1.0));
        assert_eq!(grid, 161 - 1);
        // sorted
        assert!(p.slots.windows(2).all(|w| w[0].freq < w[1].freq));
    }

    #[test]
    fn simplex_spacing_adds_the_10_khz_raster() {
        let text = format!(
            "{EXAMPLE}\n[profiles.simplex]\ninherit = \"2m-25k\"\nsimplex_spacing = \"10 kHz\"\n"
        );
        let p = ConfigFile::parse(&text)
            .unwrap()
            .profile("simplex")
            .unwrap()
            .channel_plan();
        let grid: Vec<f64> = p
            .slots
            .iter()
            .filter(|s| s.origin == SlotOrigin::Grid)
            .map(|s| s.freq)
            .collect();
        let has = |f: f64| grid.iter().any(|&g| same_freq(g, f));
        // Common simplex frequencies off the 25 kHz grid, and the grid itself.
        for f in [146.56e6, 146.58e6, 147.58e6, 147.42e6, 147.575e6, 147.6e6] {
            assert!(has(f), "{f}");
        }
        // Not on top of an explicit slot, and no position twice.
        assert!(!has(146.52e6) && !has(146.84e6) && !has(144.39e6));
        assert!(grid.windows(2).all(|w| w[1] - w[0] > 1.0));
        // 25 kHz (161) plus 10 kHz (401) less the 81 shared 50 kHz points,
        // less the explicit slots on the 10 kHz raster (146.52, 146.84,
        // 146.24, 144.39) and 146.525, inside 146.52's channel.
        assert_eq!(grid.len(), 161 + 401 - 81 - 5);
    }

    #[test]
    fn overload_source_gets_a_slot_unless_listed() {
        let toml = format!(
            "{EXAMPLE}\n[profiles.over]\ninherit = \"2m-25k\"\n\
             [[profiles.over.overload_sources]]\nfreq = \"146.9000 MHz\"\nname = \"tower\"\n\
             [[profiles.over.overload_sources]]\nfreq = \"146.5200 MHz\"\n"
        );
        let p = ConfigFile::parse(&toml).unwrap().profile("over").unwrap();
        assert_eq!(p.overload_sources.len(), 2);
        let plan = p.channel_plan();
        // 146.90 is off every list: it gets a listed slot of its own.
        let s = slot_at(&plan, 146.9e6);
        assert_eq!(s.origin, SlotOrigin::Listed);
        assert_eq!(s.name.as_deref(), Some("tower"));
        // 146.52 is a listed channel already: kept as it is, no duplicate.
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
        assert_eq!(
            plan.slots
                .iter()
                .filter(|s| same_freq(s.freq, 146.52e6))
                .count(),
            1
        );
    }

    #[test]
    fn lockout_range_disables_recording() {
        let p = plan("2m-25k");
        assert!(slot_at(&p, 144.1e6).locked_out);
        assert!(slot_at(&p, 144.3e6).locked_out);
        assert!(!slot_at(&p, 144.325e6).locked_out);
    }

    #[test]
    fn inheritance_overrides_and_appends() {
        let p = plan("2m-12k5");
        // Inherited listed channel and repeater are present.
        assert_eq!(slot_at(&p, 146.84e6).origin, SlotOrigin::RepeaterOutput);
        // Grid is now 12.5 kHz.
        assert_eq!(slot_at(&p, 146.5125e6).bandwidth, 11e3);
    }

    #[test]
    fn repeater_info_fields_and_record_flag() {
        let cfg = r#"
[profiles.p]
span = { start = "144 MHz", stop = "148 MHz" }
spacing = "25 kHz"
bandwidth = "16 kHz"
deviation = "5 kHz"
[[profiles.p.repeaters]]
name = "W7XXX Somewhere"
call = "W7XXX"
location = "Somewhere, WA"
source = "WWARA"
modes = ["DMR"]
output = "146.4500 MHz"
offset = "1 MHz"
mode = "dmr"
record = false
"#;
        let p = ConfigFile::parse(cfg)
            .unwrap()
            .profile("p")
            .unwrap()
            .channel_plan();
        let out = slot_at(&p, 146.45e6);
        assert_eq!(out.mode, Mode::Dmr);
        assert!(!out.record);
        assert!(!slot_at(&p, 147.45e6).record);
    }

    #[test]
    fn out_of_span_input_is_warned_and_skipped() {
        let cfg = r#"
[profiles.narrow]
span = { start = "146.000 MHz", stop = "147.300 MHz" }
spacing = "25 kHz"
bandwidth = "16 kHz"
deviation = "5 kHz"
[[profiles.narrow.repeaters]]
name = "High"
output = "147.2000 MHz"
offset = "600 kHz"
"#;
        let p = ConfigFile::parse(cfg)
            .unwrap()
            .profile("narrow")
            .unwrap()
            .channel_plan();
        assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
        assert!(p.warnings[0].contains("outside the span"));
        assert!(
            p.slots
                .iter()
                .all(|s| s.origin != SlotOrigin::RepeaterInput)
        );
    }

    #[test]
    fn shipped_configs_load_without_warnings() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
        for file in ["example-2m.toml", "rainier.toml", "cowlitz.toml"] {
            let cfg = ConfigFile::load(&dir.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
            for name in cfg.profiles.keys() {
                let p = cfg
                    .profile(name)
                    .unwrap_or_else(|e| panic!("{file} {name}: {e}"));
                let plan = p.channel_plan();
                assert!(
                    plan.warnings.is_empty(),
                    "{file} {name}: {:?}",
                    plan.warnings
                );
            }
        }
    }

    #[test]
    fn a_file_is_loaded_from_its_profile_of_that_name_or_its_only_one() {
        let two = ConfigFile::parse("[profiles.a]\n[profiles.b]\n").unwrap();
        assert_eq!(two.profile_for("b"), Ok("b"));
        assert!(two.profile_for("c").is_err());
        let one = ConfigFile::parse("[profiles.a]\n").unwrap();
        assert_eq!(one.profile_for("c"), Ok("a"));
        assert!(ConfigFile::default().profile_for("c").is_err());
    }

    #[test]
    fn includes_add_to_profiles() {
        let dir = std::env::temp_dir().join(format!("scanner-include-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let main = dir.join("main.toml");
        std::fs::write(
            &main,
            r#"include = ["sub/custom.toml"]
[profiles.p]
span = { start = "145.000 MHz", stop = "147.000 MHz" }
spacing = "12.5 kHz"
bandwidth = "16 kHz"
deviation = "5 kHz"
audio_rate = 8000
[[profiles.p.channels]]
freq = "146.520 MHz"
name = "Calling"
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("sub/custom.toml"),
            r#"[[profiles.p.channels]]
freq = "146.415 MHz"
name = "Custom"
[profiles.q]
inherit = "p"
"#,
        )
        .unwrap();
        let cfg = ConfigFile::load(&main).unwrap();
        let names: Vec<_> = cfg.profiles["p"]
            .channels
            .iter()
            .map(|c| c.name.as_deref().unwrap())
            .collect();
        assert_eq!(names, ["Calling", "Custom"]);
        cfg.profile("q").unwrap();

        // A setting may come from one file only.
        std::fs::write(
            dir.join("sub/custom.toml"),
            "[profiles.p]\nspacing = \"25 kHz\"\n",
        )
        .unwrap();
        let err = ConfigFile::load(&main).unwrap_err().to_string();
        assert!(
            err.contains("main.toml") && err.contains("`spacing`"),
            "{err}"
        );

        // A file that includes itself is refused.
        std::fs::write(
            dir.join("sub/custom.toml"),
            "include = [\"../main.toml\"]\n",
        )
        .unwrap();
        let err = ConfigFile::load(&main).unwrap_err().to_string();
        assert!(err.contains("includes itself"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn channel_tone_is_carried() {
        let cfg = ConfigFile::parse(include_str!("../../../config/cowlitz.toml")).unwrap();
        let p = cfg.profile("cowlitz-vhf").unwrap();
        let c = p.channels.iter().find(|c| c.freq.0 == 155.325e6).unwrap();
        assert_eq!(c.tone, Some(107.2));
        // Wider than the RSP1A's usable 0.9 x 8 MS/s would not fit.
        assert!(p.span.width() <= 0.9 * 8e6);
    }

    const SHARED: &str = r#"
[profiles.p]
span = { start = "144 MHz", stop = "148 MHz" }
spacing = "25 kHz"
bandwidth = "16 kHz"
deviation = "5 kHz"
[[profiles.p.repeaters]]
name = "NM7R / W7LT Meglar Mtn, WA / Portland, OR"
output = "147.1800 MHz"
offset = "600 kHz"
sites = [
    { call = "NM7R", location = "Meglar Mtn, WA", tone = 82.5 },
    { call = "W7LT", location = "Portland, OR", tone = 103.5 },
    { name = "Out differs", tone = 88.5, tone_out = 156.7 },
    { name = "Linked A", tone = 100 },
    { name = "Linked B", tone = 100.0 },
    { name = "Digital", dcs = "023" },
    { name = "Unknown" },
]
"#;

    #[test]
    fn shared_output_is_named_by_the_tone_heard() {
        let p = ConfigFile::parse(SHARED)
            .unwrap()
            .profile("p")
            .unwrap()
            .channel_plan();
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        let first = Some("NM7R Meglar Mtn, WA".to_string());
        // The input slot (users keying up with the tone) resolves the same way.
        for f in [147.18e6, 147.78e6] {
            let s = slot_at(&p, f);
            assert_eq!(s.sites.len(), 7);
            let name = |t: Option<Tone>| s.name_for(t.as_ref());
            assert_eq!(
                name(Some(Tone::Ctcss(103.5))).as_deref(),
                Some("W7LT Portland, OR")
            );
            assert_eq!(
                name(Some(Tone::Ctcss(82.5))).as_deref(),
                Some("NM7R Meglar Mtn, WA")
            );
            // Of linked sites sharing a tone, the first.
            assert_eq!(name(Some(Tone::Ctcss(100.0))).as_deref(), Some("Linked A"));
            // Either DCS polarity.
            let d = |inverted| {
                Some(Tone::Dcs {
                    code: 0o023,
                    inverted,
                })
            };
            assert_eq!(name(d(true)).as_deref(), Some("Digital"));
            assert_eq!(name(d(false)).as_deref(), Some("Digital"));
            // No tone: the first.
            assert_eq!(name(None), first);
            // One nobody lists: the one whose tone isn't known, if any,
            // else a repeater the list doesn't have.
            let mut known = s.clone();
            known.sites.retain(|s| s.tone.is_some());
            for t in [
                Tone::Ctcss(123.0),
                Tone::Dcs {
                    code: 0o754,
                    inverted: false,
                },
            ] {
                assert_eq!(s.name_for(Some(&t)).as_deref(), Some("Unknown"));
                assert_eq!(known.name_for(Some(&t)), None);
            }
            assert_eq!(known.name_for(None), first);
        }
        // A site's own output tone is what the output carries; the input
        // carries the access tone.
        let out = slot_at(&p, 147.18e6);
        let inp = slot_at(&p, 147.78e6);
        let named = |s: &Slot, f: f32| s.name_for(Some(&Tone::Ctcss(f)));
        assert_eq!(named(out, 156.7).as_deref(), Some("Out differs"));
        assert_eq!(named(out, 88.5).as_deref(), Some("Unknown"));
        assert_eq!(named(inp, 88.5).as_deref(), Some("Out differs"));
        assert_eq!(named(inp, 156.7).as_deref(), Some("Unknown"));
        // A slot with no sites is just its name.
        let plain = Slot {
            sites: Vec::new(),
            ..slot_at(&p, 147.18e6).clone()
        };
        assert_eq!(plain.name_for(Some(&Tone::Ctcss(103.5))), first);
    }

    #[test]
    fn another_tone_on_a_lone_repeater_is_not_its_own() {
        let one = |tone: &str| {
            let text = format!(
                "{}name = \"W7BU\"\noutput = \"145.45 MHz\"\noffset = \"-600 kHz\"\n{tone}",
                SHARED.split("name = ").next().unwrap()
            );
            let p = ConfigFile::parse(&text).unwrap().profile("p").unwrap();
            slot_at(&p.channel_plan(), 145.45e6).clone()
        };
        let named = |s: &Slot, t: &str| s.name_for(Tone::parse(t).as_ref());
        let w7bu = Some("W7BU".to_string());
        let s = one("tone = 118.8");
        assert_eq!(named(&s, "118.8"), w7bu);
        assert_eq!(named(&s, "110.9"), None);
        assert_eq!(s.name_for(None), w7bu);
        // How 118.8 Hz was sometimes tagged.
        assert_eq!(named(&s, "D174N"), w7bu);
        assert_eq!(named(&s, "D023N"), None);
        // Nobody knows its tone: it may be this one.
        assert_eq!(named(&one(""), "110.9"), w7bu);
    }

    #[test]
    fn bad_sites_are_rejected() {
        let swap = |from: &str, to: &str| {
            let text = SHARED.replace(from, to);
            match ConfigFile::parse(&text).unwrap().profile("p") {
                Err(ConfigError::Invalid { msg, .. }) => msg,
                other => panic!("{to}: {other:?}"),
            }
        };
        let site = r#"{ name = "Unknown" }"#;
        assert!(swap(site, r#"{ tone = 100 }"#).contains("needs a `name`"));
        assert!(swap(site, r#"{ name = "X", dcs = "089" }"#).contains("octal"));
        assert!(swap(site, r#"{ name = "X", tone = 100, dcs = "023" }"#).contains("not both"));
        assert!(swap(site, r#"{ name = "X", tone = 1000 }"#).contains("60–260"));
        assert!(swap(site, r#"{ name = "X", tone_out = 1000 }"#).contains("output tone"));
        assert!(
            swap("offset = \"600 kHz\"", "offset = \"600 kHz\"\ntone = 82.5").contains("each site")
        );
        let one = "sites = [\n    { name = \"Only\", tone = 100 },\n]\n";
        let start = SHARED.find("sites = [").unwrap();
        let text = format!("{}{one}", &SHARED[..start]);
        assert!(matches!(
            ConfigFile::parse(&text).unwrap().profile("p"),
            Err(ConfigError::Invalid { msg, .. }) if msg.contains("one site")
        ));
    }

    #[test]
    fn errors_are_specific() {
        let cfg = ConfigFile::parse(
            r#"
[profiles.a]
inherit = "b"
[profiles.b]
inherit = "a"
[profiles.c]
span = { start = "1 MHz", stop = "2 MHz" }
bandwidth = "10 kHz"
deviation = "5 kHz"
"#,
        )
        .unwrap();
        assert!(matches!(
            cfg.profile("a"),
            Err(ConfigError::InheritCycle(..))
        ));
        assert!(matches!(
            cfg.profile("zzz"),
            Err(ConfigError::UnknownProfile(_))
        ));
        assert!(matches!(
            cfg.profile("c"),
            Err(ConfigError::Missing {
                field: "spacing",
                ..
            })
        ));
        assert!(ConfigFile::parse("[profiles.x]\nbogus = 1\n").is_err());
    }

    #[test]
    fn ft8_channel_keeps_ssb_grid_out_of_its_passband() {
        let text = r#"
[profiles.p]
span = { start = "144.000 MHz", stop = "144.300 MHz" }
spacing = "25 kHz"
bandwidth = "16 kHz"
deviation = "5 kHz"

[[profiles.p.segments]]
start = "144.100 MHz"
stop = "144.275 MHz"
mode = "usb"

[[profiles.p.channels]]
freq = "144.1740 MHz"
name = "FT8"
mode = "ft8"
"#;
        let p = ConfigFile::parse(text).unwrap().profile("p").unwrap();
        let plan = p.channel_plan();
        let ft8: Vec<&Slot> = plan.slots.iter().filter(|s| s.mode == Mode::Ft8).collect();
        assert_eq!(ft8.len(), 1);
        let f = ft8[0];
        assert_eq!(f.bandwidth, FT8_BANDWIDTH);
        // Passband 144.1741–144.1771 MHz.
        assert!((f.passband_centre() - 144_175_600.0).abs() < 1.0);
        let (lo, hi) = (
            f.passband_centre() - f.bandwidth / 2.0,
            f.passband_centre() + f.bandwidth / 2.0,
        );
        for s in plan.slots.iter().filter(|s| s.origin == SlotOrigin::Grid) {
            let (a, b) = (
                s.passband_centre() - s.bandwidth / 2.0,
                s.passband_centre() + s.bandwidth / 2.0,
            );
            assert!(b <= lo || a >= hi, "{} overlaps FT8", s.freq);
        }
        // Its neighbours are still watched.
        assert!(plan.slots.iter().any(|s| s.origin == SlotOrigin::Grid
            && s.mode == Mode::Usb
            && (s.freq - 144_170_200.0).abs() < 1.0));
    }

    #[test]
    fn segments_set_grid_mode_spacing_and_channel_defaults() {
        let text = r#"
[profiles.p]
span = { start = "144.000 MHz", stop = "144.400 MHz" }
spacing = "25 kHz"
bandwidth = "16 kHz"
deviation = "5 kHz"
[[profiles.p.segments]]
start = "144.100 MHz"
stop = "144.200 MHz"
mode = "usb"
spacing = "5 kHz"
[[profiles.p.channels]]
freq = "144.150 MHz"
[[profiles.p.channels]]
freq = "144.300 MHz"
mode = "lsb"
[[profiles.p.channels]]
freq = "144.390 MHz"
"#;
        let p = ConfigFile::parse(text).unwrap().profile("p").unwrap();
        let cp = p.channel_plan();
        let plan = &cp;
        let inside: Vec<&Slot> = cp
            .slots
            .iter()
            .filter(|s| (144.1e6..144.2e6).contains(&s.freq))
            .collect();
        // 20 positions every 5 kHz, the listed 144.150 among them.
        assert_eq!(inside.len(), 20);
        assert!(
            inside
                .iter()
                .all(|s| s.mode == Mode::Usb && s.bandwidth == 2700.0)
        );
        let listed = slot_at(plan, 144.15e6);
        assert_eq!(
            (listed.origin, listed.mode),
            (SlotOrigin::Listed, Mode::Usb)
        );
        // No FM grid slot left inside; the one at the stop edge stays FM.
        assert_eq!(slot_at(plan, 144.2e6).mode, Mode::Nbfm);
        // An SSB channel outside gets the SSB bandwidth; an FM one the profile's.
        let lsb = slot_at(plan, 144.3e6);
        assert_eq!((lsb.mode, lsb.bandwidth), (Mode::Lsb, 2700.0));
        assert_eq!(lsb.passband_centre(), 144.3e6 - 1550.0);
        assert_eq!(slot_at(plan, 144.39e6).bandwidth, 16e3);
        assert_eq!(listed.passband_centre(), 144.15e6 + 1550.0);

        let overlap = text.replace(
            "[[profiles.p.channels]]\nfreq = \"144.150 MHz\"",
            "[[profiles.p.segments]]\nstart = \"144.190 MHz\"\nstop = \"144.250 MHz\"\nmode = \"lsb\"",
        );
        let err = ConfigFile::parse(&overlap)
            .unwrap()
            .profile("p")
            .unwrap_err();
        assert!(err.to_string().contains("overlaps"), "{err}");
    }
}
