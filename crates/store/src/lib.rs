//! Recording output: streaming WAV files and their Ogg Opus web copies, the
//! SQLite transmission index and the recorder thread that ties them to the
//! scanner (PLAN.md 3.5), and retention by disk budget.

pub mod channels;
pub mod data;
pub mod dmr_ids;
pub mod index;
pub mod migrate;
pub mod nets;
pub mod ogg;
pub mod qso;
pub mod recorder;
pub mod retention;
pub mod settings;
pub mod sync;
pub mod tags;
pub mod transcripts;
pub mod wav;

pub use index::{Index, PacketQuery, Query, Row, Span, merge_spans};
pub use recorder::{Recorder, RecorderStats, Stored};
