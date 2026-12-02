//! Tags read from a recording's audio after the fact: DTMF digits and CW
//! text. The recorder thread runs a [`Tagger`] on each recording's audio
//! as it writes it, and [`backfill`] runs the same ones over recordings
//! already in an index. A new kind of audio tag is one [`AudioTag`] variant
//! and one [`Tagger`].

use crate::index::{CwTag, Index, IndexError, Row};
use scanner_core::cw::CwDecoder;
use scanner_core::dtmf::DtmfDecoder;
use std::path::Path;

/// The kinds of tag read from audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioTag {
    Dtmf,
    Cw,
}

impl AudioTag {
    pub const ALL: [AudioTag; 2] = [AudioTag::Dtmf, AudioTag::Cw];

    pub fn name(self) -> &'static str {
        match self {
            AudioTag::Dtmf => "DTMF",
            AudioTag::Cw => "CW",
        }
    }

    /// A tagger for audio at `rate`, or `None` if the rate is too low for
    /// this kind.
    pub fn tagger(self, rate: u32) -> Option<Box<dyn Tagger>> {
        let r = rate as f64;
        match self {
            AudioTag::Dtmf => {
                (rate >= 4000).then(|| Box::new(DtmfDecoder::new(r)) as Box<dyn Tagger>)
            }
            AudioTag::Cw => (r >= 2.0 * CwDecoder::HIGH_HZ)
                .then(|| Box::new(Cw(CwDecoder::new(r), None)) as Box<dyn Tagger>),
        }
    }

    /// Whether `row` already has this tag.
    pub fn tagged(self, row: &Row) -> bool {
        match self {
            AudioTag::Dtmf => row.dtmf.is_some(),
            AudioTag::Cw => row.cw.is_some(),
        }
    }
}

/// Listens to one recording's audio for one kind of tag.
pub trait Tagger: Send {
    fn push(&mut self, samples: &[f32]);

    /// The end of the audio: decode what needs the whole of it.
    fn finish(&mut self) {}

    /// The tag found, as text to show, or `None`.
    fn text(&self) -> Option<String>;

    /// More about what was found, line by line (`-v`).
    fn details(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether `row` holds something other than what was found.
    fn differs(&self, row: &Row) -> bool;

    /// Store what was found on `row` (clearing the tag if nothing was).
    fn store(&self, index: &Index, row: i64) -> Result<(), IndexError>;
}

impl Tagger for DtmfDecoder {
    fn push(&mut self, samples: &[f32]) {
        DtmfDecoder::push(self, samples);
    }

    fn text(&self) -> Option<String> {
        (!self.digits().is_empty()).then(|| DtmfDecoder::text(self))
    }

    fn details(&self) -> Vec<String> {
        self.digits()
            .iter()
            .map(|g| {
                format!(
                    "  {}  {:8.3} s  {:4.0} ms",
                    g.key,
                    g.start as f64 / self.rate(),
                    (g.end - g.start) as f64 / self.rate() * 1e3
                )
            })
            .collect()
    }

    fn differs(&self, row: &Row) -> bool {
        Tagger::text(self) != row.dtmf
    }

    fn store(&self, index: &Index, row: i64) -> Result<(), IndexError> {
        index.set_dtmf(row, Tagger::text(self).as_deref())
    }
}

/// CW decodes the whole recording at its end.
struct Cw(CwDecoder, Option<CwTag>);

impl Tagger for Cw {
    fn push(&mut self, samples: &[f32]) {
        self.0.push(samples);
    }

    fn finish(&mut self) {
        self.1 = self.0.decode().as_ref().map(CwTag::from_cw);
    }

    fn text(&self) -> Option<String> {
        self.1.as_ref().map(|c| {
            let num = |v: Option<f64>| v.map_or(String::new(), |v| format!("{v:.0}"));
            format!("{}\t{} WPM\t{} Hz", c.text, num(c.wpm), num(c.tone_hz))
        })
    }

    fn differs(&self, row: &Row) -> bool {
        self.1 != row.cw
    }

    fn store(&self, index: &Index, row: i64) -> Result<(), IndexError> {
        index.set_cw(row, self.1.as_ref())
    }
}

/// Run `tag`'s tagger over a WAV file.
pub fn read_wav(tag: AudioTag, path: &Path) -> Result<Box<dyn Tagger>, String> {
    let (rate, samples) =
        crate::wav::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let mut t = tag.tagger(rate).ok_or_else(|| {
        format!(
            "{}: {rate} Hz is too low for {}",
            path.display(),
            tag.name()
        )
    })?;
    t.push(&samples);
    t.finish();
    Ok(t)
}

/// What [`backfill`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Backfill {
    pub scanned: u64,
    pub tagged: u64,
}

/// Tag the complete recordings in the folder `dir` (its `index.sqlite`)
/// with `tag`, skipping rows that already have it unless `all`. Calls
/// `found` with each recording's path and the tagger that found something;
/// rows whose audio can't be read are reported on stderr and skipped.
pub fn backfill(
    dir: &Path,
    tag: AudioTag,
    all: bool,
    mut found: impl FnMut(&str, &dyn Tagger),
) -> Result<Backfill, IndexError> {
    let index = Index::open(&dir.join("index.sqlite"))?;
    let mut done = Backfill::default();
    let mut after = 0;
    loop {
        let rows = index.complete_after(after, 500)?;
        let Some(last) = rows.last() else { break };
        after = last.id;
        for r in rows {
            if tag.tagged(&r) && !all {
                continue;
            }
            let t = match read_wav(tag, &dir.join(&r.wav_path)) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("skipping row {}: {e}", r.id);
                    continue;
                }
            };
            done.scanned += 1;
            if t.text().is_some() {
                done.tagged += 1;
                found(&r.wav_path, t.as_ref());
            }
            if t.differs(&r) {
                t.store(&index, r.id)?;
            }
        }
    }
    Ok(done)
}
