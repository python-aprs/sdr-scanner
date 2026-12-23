//! Speaking: text to the node's audio.

use super::text::{clip, hide_codes, spoken};
use super::usrp::{Link, RATE};
use crate::mistral::Mistral;
use crate::node::file::AssistantFile;
use regex::Regex;
use scanner_core::dsp::Resampler;
use std::process::Command;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// Of a reply, whatever the model wrote: about one transmission of speech.
const MAX_CHARS: usize = 250;

/// What is made here is about trouble or signing off, and shouldn't wait for
/// long.
const HERE: Duration = Duration::from_secs(10);

pub struct Voice {
    pub mistral: Mistral,
    pub models: AssistantFile,
    /// `None` when typed to: nothing is spoken.
    pub link: Option<Arc<Link>>,
}

impl Voice {
    /// Say `text`. False if someone talked over it.
    pub fn speak(&self, text: &str) -> bool {
        self.say(text, false)
    }

    /// The same without Mistral, for when it can't be reached or there is no
    /// time.
    pub fn speak_here(&self, text: &str) -> bool {
        self.say(text, true)
    }

    /// Turned off: nothing more is to be said or looked up.
    pub fn off(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.silenced())
    }

    fn say(&self, text: &str, here: bool) -> bool {
        // The first sentence goes out while the rest is being made.
        static FIRST: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(.{25,}?[.?!])\s+(\S.{24,})$").expect("a pattern in the source")
        });
        let Some(link) = &self.link else {
            return true;
        };
        if link.silenced() {
            return false;
        }
        eprintln!("assistant: say: {}", hide_codes(text));
        let text = spoken(clip(text, MAX_CHARS));
        let parts = match FIRST.captures(&text) {
            Some(c) => vec![c[1].to_string(), c[2].to_string()],
            None => vec![text],
        };
        for (i, part) in parts.iter().enumerate() {
            let pcm = self.make(part, here);
            if link.busy() || !link.say(&pcm, i + 1 < parts.len()) {
                link.hush();
                return false;
            }
        }
        match here {
            true => link.played_within(HERE),
            false => link.played(),
        }
    }

    fn make(&self, text: &str, here: bool) -> Vec<i16> {
        if !here {
            let made = self
                .mistral
                .speech(&self.models.speech_model, &self.models.voice, text)
                .map_err(|e| e.to_string())
                .and_then(|wav| to_node(&wav));
            match made {
                Ok(pcm) => return pcm,
                Err(e) => eprintln!("assistant: speech: {e}"),
            }
        }
        pico(text).unwrap_or_else(|e| {
            eprintln!("assistant: no speech: pico2wave: {e}");
            Vec::new()
        })
    }
}

/// Speech made on this machine.
fn pico(text: &str) -> Result<Vec<i16>, String> {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // A folder of our own: a name in the shared one can be guessed, and a
    // link put there for pico2wave to write through.
    let dir = std::env::temp_dir().join(format!("scanner-say-{}-{n}", std::process::id()));
    let mut private = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
    private.create(&dir).map_err(|e| e.to_string())?;
    let file = dir.join("say.wav");
    let made = Command::new("pico2wave")
        .args(["-l", "en-US", "-w"])
        .arg(&file)
        .arg(text)
        .status()
        .map_err(|e| e.to_string())
        .and_then(|_| std::fs::read(&file).map_err(|e| e.to_string()));
    let _ = std::fs::remove_dir_all(&dir);
    to_node(&made?)
}

/// A WAV file as the node's audio: 8 kHz, levelled.
fn to_node(wav: &[u8]) -> Result<Vec<i16>, String> {
    let (rate, mut samples) = scanner_store::wav::parse(wav).map_err(|e| e.to_string())?;
    let out_rate = RATE as f64;
    if rate as usize != RATE {
        // The filter's tail.
        samples.resize(samples.len() + rate as usize / 50, 0.0);
        let mut out = Vec::new();
        Resampler::new(rate.into(), out_rate, 3400.0, 1000.0).process(&samples, &mut out);
        samples = out;
    }
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    // 4 dB below full scale.
    let gain = if peak > 0.0 { 0.63 / peak } else { 0.0 };
    Ok(samples
        .iter()
        .map(|s| (s * gain * 32767.0).round() as i16)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_becomes_the_nodes_audio() {
        let tone: Vec<i16> = (0..24000)
            .map(|i| ((i as f64 * 0.2).sin() * 3000.0) as i16)
            .collect();
        let pcm = to_node(&scanner_store::wav::bytes(24000, &tone)).unwrap();
        assert!((8000..8400).contains(&pcm.len()), "{}", pcm.len());
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((20000..21500).contains(&peak), "{peak}");
        assert!(to_node(b"nonsense").is_err());
    }
}
