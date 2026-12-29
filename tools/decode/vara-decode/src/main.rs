//! Reads mono 16-bit little-endian audio at 48 kHz on standard input and
//! prints one JSON object per line. See `lib.rs` for what they hold.
//!
//! With `--undo-deemphasis`, the audio is taken to come from a receiver that
//! turns high tones down, and they are turned up again first.

use std::io::{BufReader, Read, Write};
use vara_decode::{Decoder, undo_deemphasis};

fn main() -> std::io::Result<()> {
    let undo = match std::env::args().nth(1).as_deref() {
        None => false,
        Some("--undo-deemphasis") => true,
        Some(_) => {
            eprintln!("usage: vara-decode [--undo-deemphasis] < audio");
            std::process::exit(2);
        }
    };
    let mut input = BufReader::with_capacity(1 << 16, std::io::stdin().lock());
    let audio = std::iter::from_fn(|| {
        let mut b = [0; 2];
        input.read_exact(&mut b).ok()?;
        Some(f64::from(i16::from_le_bytes(b)) / 32768.0)
    });
    let lines = if undo {
        Decoder::decode(undo_deemphasis(audio))
    } else {
        Decoder::decode(audio)
    };
    let mut out = std::io::stdout().lock();
    for line in lines {
        writeln!(out, "{}", line.json())?;
    }
    Ok(())
}
