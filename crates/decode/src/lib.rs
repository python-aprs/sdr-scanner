//! Data modes decoded from recordings, away from the scanner itself.
//!
//! The scanner records whatever it doesn't know as FM, and queues each
//! recording (see [`scanner_store::data`]). `scanner decode` works through
//! that queue at the lowest priority, in a process of its own: however slow
//! or broken a decoder is, the scanner never waits for it.
//!
//! A mode is a function from a recording's audio to what it holds (see
//! [`decode`]), or, where stations take turns, from all the recordings of a
//! session (see [`session`]). A weak picture is also read from all of them
//! (see [`lines`]).

pub mod level;
pub mod lines;
pub mod modem;
pub mod ofdm;
pub mod session;
pub mod sstv;
pub mod unknown;
pub mod worker;

/// Goes up when the decoders find more than they used to, so that
/// `scanner decode --backfill` looks through older recordings again.
pub const VERSION: i64 = 4;

/// Something found in a recording. Times are seconds from its start.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// `picture`.
    pub kind: &'static str,
    /// As shown: `SSTV Robot 36`.
    pub mode: String,
    pub start: f64,
    pub end: f64,
    pub text: Option<String>,
    pub detail: serde_json::Value,
    /// A PNG file.
    pub picture: Option<Vec<u8>>,
}

impl Found {
    /// Whether it is a picture of which nothing is missing.
    pub fn is_whole(&self) -> bool {
        self.detail["lines"] == self.detail["height"]
    }
}

/// Everything found in a recording's audio.
pub fn decode(samples: &[f32], rate: u32) -> Result<Vec<Found>, String> {
    let mut found = sstv::decode(samples, rate)?;
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(found)
}

/// Steadier than this, pauses aside, may be a data modem: voice reached
/// 0.85, Modem73 and VARA were at 0.98.
const STEADY: f64 = 0.95;
/// For as long as this at least (s).
const STEADY_SECS: f64 = 0.5;

/// Which session decoder a recording is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sounds {
    /// Part of a picture, or a weak one.
    Picture,
    Vara,
    /// Some modem, perhaps Modem73. `lasting` if there is enough of it to
    /// be listed as unidentified when it isn't.
    Data {
        lasting: bool,
    },
    Other,
}

/// What a recording sounds like, apart from the pictures `found` in it.
pub fn sounds(samples: &[f32], rate: u32, found: &[Found]) -> Sounds {
    let whole = found.iter().filter(|f| f.is_whole());
    let known: Vec<(f64, f64)> = whole.map(|f| (f.start, f.end)).collect();
    if known.len() < found.len() || lines::heard(samples, rate, &known) {
        return Sounds::Picture;
    }
    if !found.is_empty() {
        return Sounds::Other;
    }
    data_sounds(samples, rate)
}

/// The same for one without pictures.
pub(crate) fn data_sounds(samples: &[f32], rate: u32) -> Sounds {
    let (steady, secs) = level::steadiness_between_pauses(samples, rate);
    if ofdm::is_vara(samples, rate) {
        Sounds::Vara
    } else if steady >= STEADY && secs >= STEADY_SECS {
        Sounds::Data {
            lasting: unknown::look(samples, rate).is_some(),
        }
    } else {
        Sounds::Other
    }
}
