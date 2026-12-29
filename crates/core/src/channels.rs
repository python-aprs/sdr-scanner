//! The channel list as something people edit: one [`Entry`] per channel,
//! repeater or lockout range, the checks an edit must pass, and what loading
//! a file into the list changes.
//!
//! An entry is the config file's own struct, so a list moves between the
//! database (as JSON), config files (as TOML) and the web API without any
//! field being named twice.

use crate::config::{ChannelEntry, LockoutEntry, Mode, Profile, RepeaterEntry, RepeaterSite};
use crate::demod;
use crate::units::Hz;
use serde::{Deserialize, Serialize};

/// Most entries one list may have.
pub const MAX_ENTRIES: usize = 2000;
const NAME_MAX: usize = 80;
const NOTES_MAX: usize = 2000;

/// The channels, repeaters and lockouts of a profile.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lists {
    pub channels: Vec<ChannelEntry>,
    pub repeaters: Vec<RepeaterEntry>,
    pub lockouts: Vec<LockoutEntry>,
}

/// One line of the channel list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Entry {
    Channel(ChannelEntry),
    Repeater(RepeaterEntry),
    Lockout(LockoutEntry),
}

/// One change to a list: an entry added (`before` is `None`), taken out
/// (`after` is `None`) or replaced.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub before: Option<Entry>,
    pub after: Option<Entry>,
}

/// What loading a file does with the entries already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportMode {
    /// Add what is on frequencies the list doesn't have; change nothing.
    Add,
    /// Also replace entries the file has another version of.
    Update,
    /// Make the list the file's: entries it lacks go, but those from
    /// RepeaterBook only if it has any of theirs.
    Replace,
}

impl std::str::FromStr for ImportMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "add" => Ok(ImportMode::Add),
            "update" => Ok(ImportMode::Update),
            "replace" => Ok(ImportMode::Replace),
            _ => Err(format!("{s:?} is not add, update or replace")),
        }
    }
}

impl Lists {
    pub fn into_entries(self) -> impl Iterator<Item = Entry> {
        let channels = self.channels.into_iter().map(Entry::Channel);
        let repeaters = self.repeaters.into_iter().map(Entry::Repeater);
        let lockouts = self.lockouts.into_iter().map(Entry::Lockout);
        channels.chain(repeaters).chain(lockouts)
    }

    /// Changes that load `file` over these entries, and what in the file was
    /// left out, and why.
    pub fn import(current: &[Entry], file: Lists, mode: ImportMode) -> (Vec<Change>, Vec<String>) {
        let mut changes = Vec::new();
        let mut skipped = Vec::new();
        let mut seen: Vec<Entry> = Vec::new();
        for mut new in file.into_entries() {
            new.tidy();
            if let Err(e) = new.check() {
                skipped.push(format!("{}: {e}", new.title()));
                continue;
            }
            if seen.iter().any(|s| s.clashes(&new)) {
                skipped.push(format!("{}: there twice; kept the first", new.title()));
                continue;
            }
            seen.push(new.clone());
            let there: Vec<&Entry> = current.iter().filter(|c| c.clashes(&new)).collect();
            let (first, rest) = match there.split_first() {
                None => (None, &[][..]),
                Some(_) if mode == ImportMode::Add => continue,
                Some((f, rest)) => (Some((*f).clone()), rest),
            };
            if let Some(old) = &first {
                new.keep_additions(old);
            }
            changes.extend(rest.iter().map(|&r| Change {
                before: Some(r.clone()),
                after: None,
            }));
            if first.as_ref() != Some(&new) && !first.as_ref().is_some_and(|f| f.same(&new)) {
                changes.push(Change {
                    before: first,
                    after: Some(new),
                });
            }
        }
        if mode == ImportMode::Replace {
            // A file written here leaves out what is RepeaterBook's (see
            // `without_repeaterbook`), which doesn't mean it should go.
            let has_theirs = seen.iter().any(Entry::from_repeaterbook);
            let gone = current
                .iter()
                .filter(|c| has_theirs || !c.from_repeaterbook())
                .filter(|c| !seen.iter().any(|s| s.clashes(c)));
            changes.extend(gone.map(|c| Change {
                before: Some(c.clone()),
                after: None,
            }));
        }
        (changes, skipped)
    }
}

/// `41-123`: a state or country, and a number.
fn is_listing(id: &str) -> bool {
    id.split_once('-').is_some_and(|(state, n)| {
        let short = |s: &str| (1..=8).contains(&s.len());
        short(state)
            && short(n)
            && state.bytes().all(|b| b.is_ascii_alphanumeric())
            && n.bytes().all(|b| b.is_ascii_digit())
    })
}

impl FromIterator<Entry> for Lists {
    fn from_iter<T: IntoIterator<Item = Entry>>(it: T) -> Self {
        let mut l = Lists::default();
        for e in it {
            match e {
                Entry::Channel(c) => l.channels.push(c),
                Entry::Repeater(r) => l.repeaters.push(r),
                Entry::Lockout(o) => l.lockouts.push(o),
            }
        }
        l
    }
}

impl Lists {
    /// The entries that may be passed on, and how many are left out:
    /// RepeaterBook's data may be shown, not redistributed.
    pub fn without_repeaterbook(mut self) -> (Lists, usize) {
        let all = self.repeaters.len();
        self.repeaters.retain(|r| !r.from_repeaterbook());
        let left_out = all - self.repeaters.len();
        (self, left_out)
    }
}

impl Entry {
    /// See [`RepeaterEntry::from_repeaterbook`].
    pub fn from_repeaterbook(&self) -> bool {
        matches!(self, Entry::Repeater(r) if r.from_repeaterbook())
    }

    /// `channel`, `repeater` or `lockout`.
    pub fn kind(&self) -> &'static str {
        match self {
            Entry::Channel(_) => "channel",
            Entry::Repeater(_) => "repeater",
            Entry::Lockout(_) => "lockout",
        }
    }

    fn main_freq(&self) -> Hz {
        match self {
            Entry::Channel(c) => c.freq,
            Entry::Repeater(r) => r.output,
            Entry::Lockout(l) => l.start,
        }
    }

    /// The frequency it is listed under, in whole Hz: the channel's, the
    /// repeater's output, or the start of the lockout.
    pub fn freq_hz(&self) -> i64 {
        self.main_freq().0.round() as i64
    }

    /// The other half of a repeater whose input is watched.
    pub fn input_hz(&self) -> Option<i64> {
        match self {
            Entry::Repeater(r) if r.monitor_input && r.offset.0 != 0.0 => {
                Some((r.output.0 + r.offset.0).round() as i64)
            }
            _ => None,
        }
    }

    /// For messages and the activity log: `146.5200 MHz National simplex`.
    pub fn title(&self) -> String {
        let freq = self.main_freq().to_config();
        match self {
            Entry::Channel(ChannelEntry { name: Some(n), .. })
            | Entry::Repeater(RepeaterEntry { name: n, .. }) => format!("{freq} {n}"),
            Entry::Channel(_) => freq,
            Entry::Lockout(l) => match l.stop {
                Some(s) => format!("lockout {freq} to {}", s.to_config()),
                None => format!("lockout {freq}"),
            },
        }
    }

    pub fn notes(&self) -> Option<&str> {
        match self {
            Entry::Channel(c) => c.notes.as_deref(),
            Entry::Repeater(r) => r.notes.as_deref(),
            Entry::Lockout(_) => None,
        }
    }

    fn set_notes(&mut self, notes: Option<String>) {
        match self {
            Entry::Channel(c) => c.notes = notes,
            Entry::Repeater(r) => r.notes = notes,
            Entry::Lockout(_) => {}
        }
    }

    /// Take over what was written here about `old`, which this replaces:
    /// lists from elsewhere have no notes, and lack repeaters added here.
    fn keep_additions(&mut self, old: &Entry) {
        if self.notes().is_none() {
            self.set_notes(old.notes().map(String::from));
        }
        let (Entry::Repeater(new), Entry::Repeater(old)) = (self, old) else {
            return;
        };
        if new.repeaterbook.is_none() && new.call == old.call {
            new.repeaterbook = old.repeaterbook.clone();
        }
        for s in &mut new.sites {
            if s.repeaterbook.is_none() {
                let was = old.sites.iter().find(|o| o.call == s.call);
                s.repeaterbook = was.and_then(|o| o.repeaterbook.clone());
            }
        }
        if new.from_repeaterbook() {
            let there: Vec<_> = new.sharing().iter().map(RepeaterSite::label).collect();
            let kept = old.sites.iter().filter(|s| s.local);
            let kept = kept.filter(|s| s.label() != Some(new.name.clone()));
            new.sites
                .extend(kept.filter(|s| !there.contains(&s.label())).cloned());
        }
    }

    /// Whether each recording on it is transcribed, which costs money.
    pub fn transcribes(&self) -> bool {
        match self {
            Entry::Channel(c) => c.transcribe,
            Entry::Repeater(r) => r.transcribe,
            Entry::Lockout(_) => false,
        }
    }

    /// Why `new` can't replace this, if it changes what RepeaterBook says.
    /// Corrections belong there, or the next list from there would undo them.
    pub fn keeps_listing(&self, new: &Entry) -> Result<(), String> {
        fn listed(e: &Entry) -> Option<RepeaterEntry> {
            let Entry::Repeater(r) = e else { return None };
            let own = r.sites.iter().filter(|s| !s.local).cloned();
            let sites = own.map(|s| RepeaterSite {
                repeaterbook: None,
                ..s
            });
            Some(RepeaterEntry {
                name: r.name.clone(),
                output: r.output,
                offset: r.offset,
                tone: r.tone,
                dcs: r.dcs.clone(),
                sites: sites.collect(),
                call: r.call.clone(),
                location: r.location.clone(),
                source: r.source.clone(),
                modes: r.modes.clone(),
                // The rest is the scanner's, or written here.
                monitor_input: true,
                bandwidth: None,
                deviation: None,
                mode: None,
                priority: false,
                locked_out: false,
                record: None,
                transcribe: false,
                wide_audio: None,
                repeaterbook: None,
                notes: None,
            })
        }
        match self {
            Entry::Repeater(r) if r.from_repeaterbook() => match (listed(self), listed(new)) {
                (Some(a), Some(b))
                    if Entry::Repeater(a.clone()).same(&Entry::Repeater(b.clone())) =>
                {
                    Ok(())
                }
                _ => Err(
                    "this repeater comes from RepeaterBook: correct its listing there".to_string(),
                ),
            },
            _ => Ok(()),
        }
    }

    /// Whether both can't be in one list: a channel or repeater output on
    /// the same frequency, or the same start of a lockout.
    pub fn clashes(&self, other: &Entry) -> bool {
        let range = |e: &Entry| matches!(e, Entry::Lockout(_));
        self.freq_hz() == other.freq_hz() && range(self) == range(other)
    }

    /// Whether both are written the same way (frequencies to the Hz).
    pub fn same(&self, other: &Entry) -> bool {
        written(self) == written(other)
    }

    /// Whether the two differ only in what they say about who is there, so
    /// the scanner records exactly the same with either.
    pub fn only_labels_differ(&self, other: &Entry) -> bool {
        let (mut a, mut b) = (self.clone(), other.clone());
        a.clear_labels();
        b.clear_labels();
        a.same(&b)
    }

    /// Whether it does no more than name a frequency: a channel with every
    /// setting left to the profile.
    pub fn only_labels(&self) -> bool {
        match self {
            Entry::Channel(c) => self.only_labels_differ(&Entry::Channel(ChannelEntry {
                freq: c.freq,
                ..Default::default()
            })),
            _ => false,
        }
    }

    fn clear_labels(&mut self) {
        match self {
            Entry::Channel(c) => {
                c.name = None;
                c.tone = None;
                c.notes = None;
            }
            Entry::Repeater(r) => {
                r.name = String::new();
                r.tone = None;
                r.dcs = None;
                r.sites = Vec::new();
                r.call = None;
                r.location = None;
                r.source = None;
                r.modes = Vec::new();
                r.repeaterbook = None;
                r.notes = None;
            }
            Entry::Lockout(l) => l.reason = None,
        }
    }

    /// Trim the texts, and leave out the empty ones.
    pub fn tidy(&mut self) {
        fn t(s: &mut Option<String>) {
            *s = s
                .take()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
        }
        match self {
            Entry::Channel(c) => {
                t(&mut c.name);
                t(&mut c.notes);
            }
            Entry::Repeater(r) => {
                r.name = r.name.trim().to_string();
                for s in [
                    &mut r.dcs,
                    &mut r.call,
                    &mut r.location,
                    &mut r.source,
                    &mut r.repeaterbook,
                    &mut r.notes,
                ] {
                    t(s);
                }
                for s in &mut r.sites {
                    for x in [
                        &mut s.name,
                        &mut s.call,
                        &mut s.location,
                        &mut s.dcs,
                        &mut s.dcs_out,
                        &mut s.repeaterbook,
                    ] {
                        t(x);
                    }
                }
            }
            Entry::Lockout(l) => t(&mut l.reason),
        }
    }

    /// Why this can't be in a list, if it can't. (Where the profile's band
    /// ends is [`Entry::check_in`]'s to say.)
    pub fn check(&self) -> Result<(), String> {
        let freq = |f: Hz| {
            if (100e3..=6e9).contains(&f.0) {
                Ok(())
            } else {
                Err(format!("{} is not a radio frequency", f.to_config()))
            }
        };
        let text = |what: &str, s: Option<&str>, max: usize| match s {
            Some(s) if s.chars().count() > max => {
                Err(format!("the {what} can have {max} characters"))
            }
            Some(s) if s.chars().any(|c| c.is_control() && c != '\n') => {
                Err(format!("the {what} has control characters in it"))
            }
            _ => Ok(()),
        };
        let radio = |bw: Option<Hz>, dev: Option<Hz>, mode: Option<Mode>| {
            if bw.is_some_and(|b| !(100.0..=200e3).contains(&b.0)) {
                Err("the bandwidth is 100 Hz to 200 kHz".to_string())
            } else if dev.is_some_and(|d| !(100.0..=100e3).contains(&d.0)) {
                Err("the deviation is 100 Hz to 100 kHz".into())
            } else {
                match mode {
                    Some(m) if m != Mode::Ft8 && !demod::supports(m) => {
                        Err(format!("the scanner can't decode {} yet", m.as_str()))
                    }
                    _ => Ok(()),
                }
            }
        };
        freq(self.main_freq())?;
        match self {
            Entry::Channel(c) => {
                text("name", c.name.as_deref(), NAME_MAX)?;
                text("notes", c.notes.as_deref(), NOTES_MAX)?;
                if c.tone.is_some_and(|t| !(60.0..=260.0).contains(&t)) {
                    return Err("a CTCSS tone is 60 to 260 Hz".into());
                }
                radio(c.bandwidth, c.deviation, c.mode)
            }
            Entry::Repeater(r) => {
                if r.name.is_empty() {
                    return Err("the repeater needs a name".into());
                }
                text("name", Some(&r.name), NAME_MAX)?;
                text("notes", r.notes.as_deref(), NOTES_MAX)?;
                for (what, s) in [
                    ("callsign", &r.call),
                    ("location", &r.location),
                    ("source", &r.source),
                ] {
                    text(what, s.as_deref(), NAME_MAX)?;
                }
                if r.sites.len() > 12 || r.modes.len() > 12 {
                    return Err("that is too many sites or modes".into());
                }
                for s in &r.sites {
                    for t in [&s.name, &s.call, &s.location] {
                        text("site's name", t.as_deref(), NAME_MAX)?;
                    }
                }
                let ids = r.sites.iter().map(|s| &s.repeaterbook);
                if ids
                    .chain([&r.repeaterbook])
                    .flatten()
                    .any(|id| !is_listing(id))
                {
                    return Err("a RepeaterBook listing is written like 41-123".into());
                }
                for m in &r.modes {
                    text("mode", Some(m), 20)?;
                }
                if r.tone.is_some_and(|t| !(60.0..=260.0).contains(&t)) {
                    return Err("a CTCSS tone is 60 to 260 Hz".into());
                }
                if r.offset.0.abs() > 100e6 {
                    return Err("the offset is at most 100 MHz".into());
                }
                freq(Hz(r.output.0 + r.offset.0))?;
                r.check()?;
                radio(r.bandwidth, r.deviation, r.mode)
            }
            Entry::Lockout(l) => {
                text("reason", l.reason.as_deref(), NAME_MAX * 2)?;
                match l.stop {
                    Some(s) if s.0 <= l.start.0 => Err("the range ends before it starts".into()),
                    Some(s) => freq(s),
                    None => Ok(()),
                }
            }
        }
    }

    /// Whether `band` reaches it at all.
    pub fn check_in(&self, band: &Profile) -> Result<(), String> {
        let f = self.main_freq();
        let out = match self {
            Entry::Lockout(LockoutEntry { stop: Some(s), .. }) => {
                s.0 < band.span.start.0 || f.0 > band.span.stop.0
            }
            _ => !band.span.contains(f.0),
        };
        if out {
            return Err(format!(
                "{} is outside the band this scanner covers, {} to {}",
                f.to_config(),
                band.span.start.to_config(),
                band.span.stop.to_config()
            ));
        }
        Ok(())
    }
}

/// How an entry is written, to compare two by. TOML leaves out nulls and keeps the
/// order of the fields.
fn written(e: &Entry) -> Option<String> {
    toml::to_string(e).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigFile;

    const FILE: &str = r#"
[[profiles.p.channels]]
freq = "146.5200 MHz"
name = "Calling"
priority = true

[[profiles.p.repeaters]]
name = "W7XYZ Hill"
output = "146.8400 MHz"
offset = "-600 kHz"
tone = 100.0

[[profiles.p.lockouts]]
start = "144.000 MHz"
stop = "144.100 MHz"
reason = "CW"
"#;

    fn lists(text: &str) -> Lists {
        ConfigFile::parse(text).unwrap().lists("p").unwrap()
    }

    fn entries(text: &str) -> Vec<Entry> {
        lists(text).into_entries().collect()
    }

    #[test]
    fn a_file_without_a_band_loads_and_writes_back() {
        let l = lists(FILE);
        assert_eq!(l.clone().into_entries().collect::<Lists>(), l);
        let band = ConfigFile::parse(
            "[profiles.p]\nspan = { start = \"144 MHz\", stop = \"148 MHz\" }\n\
             spacing = \"25 kHz\"\nbandwidth = \"16 kHz\"\ndeviation = \"5 kHz\"\n",
        )
        .unwrap()
        .profile("p")
        .unwrap();
        let p = band.with_lists(l);
        let text = toml::to_string_pretty(&p.to_config()).unwrap();
        let back = ConfigFile::parse(&text).unwrap().profile("p").unwrap();
        assert_eq!(back, p, "{text}");
        assert!(text.contains("\"146.5200 MHz\"") && !text.contains("monitor_input"));
    }

    #[test]
    fn what_repeaterbook_says_is_corrected_there() {
        let text = FILE.replace("tone = 100.0", "tone = 100.0\nsource = \"RepeaterBook\"");
        let old = entries(&text)[1].clone();
        let with = |f: &dyn Fn(&mut RepeaterEntry)| {
            let mut e = old.clone();
            let Entry::Repeater(r) = &mut e else { panic!() };
            f(r);
            e
        };
        let refused = [
            with(&|r| r.name = "W7XYZ Peak".into()),
            with(&|r| r.tone = Some(103.5)),
            with(&|r| r.source = None),
        ];
        assert!(refused.iter().all(|e| old.keeps_listing(e).is_err()));
        let shared = with(&|r| {
            r.notes = Some("Net on Mondays".into());
            r.record = Some(false);
            r.repeaterbook = Some("53-12".into());
            r.sites = vec![RepeaterSite {
                name: Some("K7ABC Far".into()),
                tone: Some(82.5),
                local: true,
                ..Default::default()
            }];
        });
        old.keeps_listing(&shared).unwrap();
        shared.check().unwrap();
        // One written by hand is anyone's to change.
        entries(FILE)[1].keeps_listing(&refused[0]).unwrap();

        // The list loaded again corrects the listing and keeps the rest.
        let newer = text.replace("100.0", "123.0");
        let (c, _) = Lists::import(&[shared], lists(&newer), ImportMode::Update);
        let Some(Entry::Repeater(r)) = c
            .iter()
            .find_map(|c| c.after.clone().filter(|e| e.kind() == "repeater"))
        else {
            panic!("{c:?}")
        };
        assert_eq!(
            (r.tone, r.repeaterbook.as_deref()),
            (Some(123.0), Some("53-12"))
        );
        let names: Vec<_> = r.sharing().iter().filter_map(RepeaterSite::label).collect();
        assert_eq!(names, ["W7XYZ Hill", "K7ABC Far"]);
        assert_eq!(r.notes.as_deref(), Some("Net on Mondays"));
        let bad = with(&|r| r.repeaterbook = Some("https://x".into()));
        assert!(bad.check().is_err());
    }

    #[test]
    fn entries_know_what_they_name_and_what_they_change() {
        let e = entries(FILE);
        assert_eq!(e[1].title(), "146.8400 MHz W7XYZ Hill");
        assert_eq!(
            (e[1].freq_hz(), e[1].input_hz()),
            (146_840_000, Some(146_240_000))
        );
        let mut r = e[1].clone();
        let Entry::Repeater(x) = &mut r else { panic!() };
        x.name = "K7ABC".into();
        x.notes = Some("Moved to Rainier".into());
        assert!(e[1].only_labels_differ(&r));
        let Entry::Repeater(x) = &mut r else { panic!() };
        x.monitor_input = false;
        assert!(!e[1].only_labels_differ(&r));
        // Priority is more than a name.
        assert!(!e[0].only_labels());
        let named: Entry =
            toml::from_str("kind = \"channel\"\nfreq = \"147.42 MHz\"\nname = \"Net\"").unwrap();
        assert!(named.only_labels());
    }

    #[test]
    fn nonsense_is_refused() {
        for (text, why) in [
            ("kind = \"channel\"\nfreq = 146", "not a radio frequency"),
            (
                "kind = \"channel\"\nfreq = \"146.52 MHz\"\ntone = 900.0",
                "CTCSS",
            ),
            (
                "kind = \"channel\"\nfreq = \"146.52 MHz\"\nmode = \"p25\"",
                "decode p25",
            ),
            (
                "kind = \"channel\"\nfreq = \"146.52 MHz\"\nbandwidth = 0",
                "bandwidth",
            ),
            (
                "kind = \"repeater\"\noutput = \"146.52 MHz\"\noffset = 0\nname = \"\"",
                "needs a name",
            ),
            (
                "kind = \"lockout\"\nstart = \"146 MHz\"\nstop = \"145 MHz\"",
                "ends before",
            ),
        ] {
            let e: Entry = toml::from_str(text).unwrap();
            let err = e.check().unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        assert!(toml::from_str::<Entry>("kind = \"channel\"\nfreq = 1\nfrob = 2").is_err());
    }

    #[test]
    fn repeaterbooks_data_stays_here() {
        let file = FILE.replacen("offset", "source = \"WWARA+RepeaterBook\"\noffset", 1);
        let have = entries(&file);
        let theirs = have.iter().filter(|e| e.from_repeaterbook()).count();
        assert_eq!(theirs, 1);
        let (ours, left_out) = lists(&file).without_repeaterbook();
        assert_eq!(left_out, 1);
        // Loading back what may be written changes nothing.
        let (none, _) = Lists::import(&have, ours, ImportMode::Replace);
        assert_eq!(none, []);
    }

    #[test]
    fn importing_adds_updates_or_replaces() {
        let mut have = entries(FILE);
        have[0].set_notes(Some("Busy on Mondays".into()));
        let file = r#"
[[profiles.p.channels]]
freq = "146.5200 MHz"
name = "National simplex"
[[profiles.p.channels]]
freq = "146.5200 MHz"
name = "Again"
[[profiles.p.channels]]
freq = "146.5800 MHz"
[[profiles.p.channels]]
freq = "146.8400 MHz"
name = "Now simplex"
"#;
        let (add, skipped) = Lists::import(&have, lists(file), ImportMode::Add);
        assert_eq!(add.len(), 1);
        assert_eq!(add[0].after.as_ref().unwrap().freq_hz(), 146_580_000);
        assert_eq!(skipped.len(), 1, "{skipped:?}");

        let (up, _) = Lists::import(&have, lists(file), ImportMode::Update);
        assert_eq!(up.len(), 3);
        let after = up[0].after.as_ref().unwrap();
        assert_eq!(after.notes(), Some("Busy on Mondays"));
        // A repeater gives way to a channel on its output.
        assert_eq!(up[2].before.as_ref().unwrap().kind(), "repeater");

        let (re, _) = Lists::import(&have, lists(file), ImportMode::Replace);
        assert_eq!(re.len(), 4);
        assert!(re[3].after.is_none() && re[3].before.as_ref().unwrap().kind() == "lockout");
        // The same file again changes nothing.
        let (none, _) = Lists::import(&entries(FILE), lists(FILE), ImportMode::Replace);
        assert_eq!(none, []);
    }
}
