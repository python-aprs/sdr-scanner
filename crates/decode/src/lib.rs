//! Data modes decoded from recordings, away from the scanner itself.
//!
//! The scanner records whatever it doesn't know as FM, and queues each
//! recording (see [`scanner_store::data`]). `scanner decode` works through
//! that queue at the lowest priority, in a process of its own: however slow
//! or broken a decoder is, the scanner never waits for it.
//!
//! A mode is a function from a recording's audio to what it holds (see
//! [`decode`]).

pub mod level;
pub mod sstv;
pub mod worker;

/// Goes up when the decoders find more than they used to, so that
/// `scanner decode --backfill` looks through older recordings again.
pub const VERSION: i64 = 1;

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

/// Everything found in a recording's audio.
pub fn decode(samples: &[f32], rate: u32) -> Result<Vec<Found>, String> {
    let mut found = sstv::decode(samples, rate)?;
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(found)
}
