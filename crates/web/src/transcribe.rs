//! Speech to text with Mistral's transcription API, one recording at a time.
//!
//! Transcripts are asked for through the API (one recording, or a QSO's
//! overs) and wait in the index (see [`scanner_store::transcripts`]). A
//! worker thread sends each one's WAV to Mistral and stores the text and its
//! timed segments. A transcript asked for with `follow` carries on along its
//! QSO: when a new over joins that QSO, it is asked for too, so a QSO in
//! progress is transcribed as it goes.
//!
//! The key is `MISTRAL_API_KEY` from the environment, or from a `.env` file
//! in the recordings folder. Without one there is no transcription.

use crate::{ChannelsHandle, StoredFeed};
use scanner_store::transcripts::Segment;
use scanner_store::{Index, Query, Stored, qso};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

/// The model used unless `serve --transcribe-model` says otherwise.
pub const DEFAULT_MODEL: &str = "voxtral-mini-latest";
const URL: &str = "https://api.mistral.ai/v1/audio/transcriptions";

/// How far back the worker looks for the rest of a new over's QSO.
const LOOKBACK_NS: i64 = 2 * 3600 * 1_000_000_000;

/// `MISTRAL_API_KEY` from the environment, else from `<dir>/.env`
/// (`KEY=value` lines, `export` and quotes allowed).
pub fn key_from_env(dir: &Path) -> Option<String> {
    const NAME: &str = "MISTRAL_API_KEY";
    if let Ok(k) = std::env::var(NAME)
        && !k.trim().is_empty()
    {
        return Some(k.trim().to_string());
    }
    let text = std::fs::read_to_string(dir.join(".env")).ok()?;
    text.lines().find_map(|l| {
        let l = l.trim();
        let l = l.strip_prefix("export ").unwrap_or(l);
        let v = l.strip_prefix(NAME)?.trim_start().strip_prefix('=')?.trim();
        let v = v.trim_matches(|c| c == '"' || c == '\'');
        (!v.is_empty()).then(|| v.to_string())
    })
}

enum Job {
    /// Something was asked for: work through what's waiting.
    Wake,
    /// A recording was stored: does it continue a QSO being transcribed?
    Stored(i64),
}

pub struct Transcriber {
    pub model: String,
    tx: Mutex<Sender<Job>>,
}

/// Where the worker sends audio and how it signs in.
pub struct Api {
    pub url: String,
    pub key: String,
    pub model: String,
}

impl Api {
    /// Mistral's API, or `MISTRAL_API_URL` when set (a proxy, a test).
    pub fn mistral(key: String, model: String) -> Self {
        Api {
            url: std::env::var("MISTRAL_API_URL").unwrap_or_else(|_| URL.into()),
            key,
            model,
        }
    }
}

impl Transcriber {
    /// Start the worker on the recordings in `dir`. It hears of new ones
    /// from `stored` (and tells it when a transcript is done, so open pages
    /// refresh); `channels` gives the repeater pairs a QSO spans.
    pub fn start(
        dir: PathBuf,
        api: Api,
        channels: ChannelsHandle,
        stored: &StoredFeed,
    ) -> std::io::Result<std::sync::Arc<Self>> {
        let (tx, rx) = channel();
        let mut events = stored.subscribe();
        let fwd = tx.clone();
        std::thread::Builder::new()
            .name("transcribe-feed".into())
            .spawn(move || {
                use tokio::sync::broadcast::error::RecvError;
                loop {
                    match events.blocking_recv() {
                        Ok(Stored::Recording(id)) => {
                            if fwd.send(Job::Stored(id)).is_err() {
                                return;
                            }
                        }
                        Ok(_) | Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => return,
                    }
                }
            })?;
        let model = api.model.clone();
        let done = stored.clone();
        std::thread::Builder::new()
            .name("transcribe".into())
            .spawn(move || {
                Worker {
                    dir,
                    api,
                    channels,
                    done,
                }
                .run(rx)
            })?;
        tx.send(Job::Wake).ok();
        Ok(std::sync::Arc::new(Transcriber {
            model,
            tx: Mutex::new(tx),
        }))
    }

    /// Transcripts were asked for: get to them.
    pub fn wake(&self) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Job::Wake);
        }
    }
}

struct Worker {
    dir: PathBuf,
    api: Api,
    channels: ChannelsHandle,
    done: StoredFeed,
}

fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

impl Worker {
    fn run(self, rx: Receiver<Job>) {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(180)))
            .http_status_as_error(false)
            .build()
            .into();
        while let Ok(job) = rx.recv() {
            let Ok(ix) = Index::open_reader(&self.dir.join("index.sqlite")) else {
                std::thread::sleep(Duration::from_secs(5));
                continue;
            };
            if let Job::Stored(id) = job
                && let Err(e) = self.follow(&ix, id)
            {
                eprintln!("transcripts: following #{id}'s QSO: {e}");
            }
            // Everything waiting, oldest first.
            while let Ok(Some((id, wav))) = ix.next_transcript() {
                match self.transcribe(&agent, &wav) {
                    Ok((text, segs)) => {
                        let _ =
                            ix.finish_transcript(id, Ok((&self.api.model, &text, &segs)), now_ns());
                    }
                    Err(Retry::Later(e)) => {
                        // Rate limited or the service is down: leave it
                        // waiting and try again in a while.
                        eprintln!("transcripts: #{id}: {e}; trying again in a minute");
                        std::thread::sleep(Duration::from_secs(60));
                        continue;
                    }
                    Err(Retry::Never(e)) => {
                        eprintln!("transcripts: #{id}: {e}");
                        let _ = ix.finish_transcript(id, Err(&e), now_ns());
                    }
                }
                let _ = self.done.send(Stored::Recording(id));
            }
        }
    }

    /// A new recording joins a QSO being transcribed: ask for it too, when
    /// it is the strongest copy of its over and no other copy is asked for.
    fn follow(&self, ix: &Index, id: i64) -> Result<(), scanner_store::index::IndexError> {
        let Some(row) = ix.get(id)? else {
            return Ok(());
        };
        if row.transcript.is_some() {
            return Ok(());
        }
        let calls = ix.qso_calls(&Query {
            since_ns: Some(row.start_ns - LOOKBACK_NS),
            until_ns: Some(row.start_ns + 1),
            ..Query::default()
        })?;
        let params = qso::Params {
            links: self.channels.read().map_or_else(
                |_| Vec::new(),
                |ch| {
                    ch.iter()
                        .filter_map(|c| Some((c.freq_hz, c.pair_hz?)))
                        .collect()
                },
            ),
            ..qso::Params::default()
        };
        let groups = qso::group(&calls, &params);
        let Some(g) = groups
            .iter()
            .find(|g| g.takes.iter().any(|t| t.ids.contains(&id)))
        else {
            return Ok(());
        };
        let take = g.takes.iter().find(|t| t.ids.contains(&id)).unwrap();
        let others: Vec<i64> = take.ids.iter().copied().filter(|&x| x != id).collect();
        if take.ids[0] != id || !ix.transcripts(&others)?.is_empty() {
            return Ok(());
        }
        let earlier: Vec<i64> = g
            .takes
            .iter()
            .filter(|t| !t.ids.contains(&id))
            .flat_map(|t| t.ids.iter().copied())
            .collect();
        if ix.follows(&earlier)? {
            ix.request_transcripts(&[id], true, now_ns())?;
        }
        Ok(())
    }

    fn transcribe(&self, agent: &ureq::Agent, wav: &str) -> Result<(String, Vec<Segment>), Retry> {
        let rel = Path::new(wav);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Retry::Never("bad audio path".into()));
        }
        let audio = std::fs::read(self.dir.join(rel))
            .map_err(|e| Retry::Never(format!("reading the audio: {e}")))?;
        let name = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio.wav");
        let (ctype, body) = multipart(
            &[
                ("model", &self.api.model),
                ("timestamp_granularities", "segment"),
            ],
            name,
            &audio,
        );
        let resp = agent
            .post(&self.api.url)
            .header("Authorization", &format!("Bearer {}", self.api.key))
            .header("Content-Type", &ctype)
            .send(&body[..])
            .map_err(|e| Retry::Later(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .into_body()
            .read_to_string()
            .map_err(|e| Retry::Later(e.to_string()))?;
        match status {
            200 => parse(&text).map_err(Retry::Never),
            429 | 500.. => Err(Retry::Later(format!("HTTP {status}"))),
            _ => Err(Retry::Never(format!(
                "HTTP {status}: {}",
                text.chars().take(200).collect::<String>()
            ))),
        }
    }
}

enum Retry {
    Later(String),
    Never(String),
}

/// A `multipart/form-data` body: text fields, then the file.
fn multipart(fields: &[(&str, &str)], name: &str, file: &[u8]) -> (String, Vec<u8>) {
    let boundary = format!("scanner{:016x}", now_ns());
    let mut b = Vec::with_capacity(file.len() + 512);
    for (k, v) in fields {
        b.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    b.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    b.extend_from_slice(file);
    b.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), b)
}

/// Mistral's answer: `text` and `segments` of `{text, start, end}`.
fn parse(body: &str) -> Result<(String, Vec<Segment>), String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("unreadable answer: {e}"))?;
    let text = v["text"].as_str().unwrap_or_default().trim().to_string();
    let segments = v["segments"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(Segment {
                        start: s["start"].as_f64()?,
                        end: s["end"].as_f64()?,
                        text: s["text"].as_str()?.trim().to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok((text, segments))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mistrals_answer() {
        let body = r#"{"model":"voxtral-mini-latest","text":"N7BLU, KM7DXL. How you doing, Sam?","language":null,
            "segments":[{"type":"transcription_segment","text":"N7BLU, KM7DXL.","start":0.8,"end":3.5,"speaker_id":null},
                        {"type":"transcription_segment","text":" How you doing, Sam?","start":9.9,"end":10.7,"speaker_id":null}],
            "usage":{"prompt_audio_seconds":43}}"#;
        let (text, segs) = parse(body).unwrap();
        assert_eq!(text, "N7BLU, KM7DXL. How you doing, Sam?");
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[1].text, "How you doing, Sam?");
        assert_eq!((segs[1].start, segs[1].end), (9.9, 10.7));
    }

    #[test]
    fn finds_the_key_in_a_dot_env() {
        let dir = tempfile::tempdir().unwrap();
        // The environment wins when it has one, so only check the file
        // when it doesn't.
        if std::env::var("MISTRAL_API_KEY").is_err() {
            assert_eq!(key_from_env(dir.path()), None);
            std::fs::write(
                dir.path().join(".env"),
                "# keys\nOTHER=1\nexport MISTRAL_API_KEY=\"abc123\"\n",
            )
            .unwrap();
            assert_eq!(key_from_env(dir.path()).as_deref(), Some("abc123"));
        }
    }

    #[test]
    fn multipart_has_the_fields_and_the_file() {
        let (ctype, body) = multipart(&[("model", "m")], "a.wav", b"RIFF");
        let boundary = ctype.split("boundary=").nth(1).unwrap();
        let s = String::from_utf8(body).unwrap();
        assert!(s.starts_with(&format!("--{boundary}\r\n")));
        assert!(s.contains("name=\"model\"\r\n\r\nm\r\n"));
        assert!(s.contains("filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF\r\n"));
        assert!(s.ends_with(&format!("--{boundary}--\r\n")));
    }
}
