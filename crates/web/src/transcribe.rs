//! Speech to text with Mistral's transcription API, one recording at a time.
//!
//! Transcripts are asked for through the API (one recording, or a QSO's
//! overs) and wait in the index (see [`scanner_store::transcripts`]). A
//! worker thread sends each one's WAV to Mistral and stores the text and its
//! timed segments. A transcript asked for with `follow` carries on along its
//! QSO: when a new over joins that QSO, it is asked for too, so a QSO in
//! progress is transcribed as it goes. So are the nets marked for it (see
//! [`scanner_store::settings::NetInfo::auto_transcribe`]), while they last.
//!
//! A transcribed QSO can also be summarized: [`Transcriber::summarize`] asks
//! Mistral's chat model for a short overview (who, what about).
//!
//! The key is `MISTRAL_API_KEY` from the environment, or from a `.env` file
//! in the recordings folder. Without one there is no transcription.

use crate::{ChannelsHandle, StoredFeed};
use jiff::tz::TimeZone;
use scanner_store::settings::Settings;
use scanner_store::transcripts::Segment;
use scanner_store::{Index, Query, Stored, qso};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The model used unless `serve --transcribe-model` says otherwise.
pub const DEFAULT_MODEL: &str = "voxtral-mini-latest";
/// The chat model for QSO summaries unless `serve --summary-model` says
/// otherwise.
pub const DEFAULT_SUMMARY_MODEL: &str = "mistral-medium-latest";
const BASE: &str = "https://api.mistral.ai/v1";

/// Copies of an over on linked frequencies start within this of each other.
const SAME_NS: i64 = 1_500_000_000;
/// How far back the worker looks for the rest of a new over's QSO.
const LOOKBACK_NS: i64 = 2 * 3600 * 1_000_000_000;

/// `MISTRAL_API_KEY` from the environment, else from `<dir>/.env`
/// (`KEY=value` lines, `export` and quotes allowed).
pub fn key_from_env(dir: &Path) -> Option<String> {
    var_from_env(dir, "MISTRAL_API_KEY")
}

/// `name` from the environment, else from `<dir>/.env` (`KEY=value` lines,
/// `export` and quotes allowed).
pub fn var_from_env(dir: &Path, name: &str) -> Option<String> {
    if let Ok(k) = std::env::var(name)
        && !k.trim().is_empty()
    {
        return Some(k.trim().to_string());
    }
    let text = std::fs::read_to_string(dir.join(".env")).ok()?;
    text.lines().find_map(|l| {
        let l = l.trim();
        let l = l.strip_prefix("export ").unwrap_or(l);
        let v = l.strip_prefix(name)?.trim_start().strip_prefix('=')?.trim();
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
    api: Api,
    tx: Mutex<Sender<Job>>,
}

/// Where the worker sends audio and how it signs in.
#[derive(Clone)]
pub struct Api {
    /// `https://api.mistral.ai/v1`, or a stand-in.
    pub base: String,
    pub key: String,
    /// Speech to text.
    pub model: String,
    /// QSO summaries.
    pub summary_model: String,
}

impl Api {
    /// Mistral's API, or `MISTRAL_API_URL` (its `/v1` base) when set: a
    /// proxy, a test.
    pub fn mistral(key: String, model: String, summary_model: String) -> Self {
        Api {
            base: std::env::var("MISTRAL_API_URL").unwrap_or_else(|_| BASE.into()),
            key,
            model,
            summary_model,
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(180)))
        .http_status_as_error(false)
        .build()
        .into()
}

impl Transcriber {
    /// Start the worker on the recordings in `dir`. It hears of new ones
    /// from `stored` (and tells it when a transcript is done, so open pages
    /// refresh); `channels` gives the repeater pairs a QSO spans, `nets`
    /// the nets to transcribe and the time zone they keep.
    pub fn start(
        dir: PathBuf,
        api: Api,
        channels: ChannelsHandle,
        nets: Option<(Arc<Settings>, TimeZone)>,
        stored: &StoredFeed,
    ) -> std::io::Result<Arc<Self>> {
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
        let done = stored.clone();
        let mine = api.clone();
        std::thread::Builder::new()
            .name("transcribe".into())
            .spawn(move || {
                Worker {
                    dir,
                    api,
                    channels,
                    nets,
                    done,
                }
                .run(rx)
            })?;
        tx.send(Job::Wake).ok();
        Ok(Arc::new(Transcriber {
            api: mine,
            tx: Mutex::new(tx),
        }))
    }

    pub fn model(&self) -> &str {
        &self.api.model
    }

    /// A short overview of a QSO from its transcript (see [`summary_prompt`]):
    /// the model's answer, or why there is none. Blocks for the call.
    pub fn summarize(&self, transcript: &str) -> Result<(String, String), String> {
        let body = serde_json::json!({
            "model": self.api.summary_model,
            "temperature": 0.2,
            "messages": [
                { "role": "system", "content": SUMMARY_SYSTEM },
                { "role": "user", "content": transcript },
            ],
        });
        let resp = agent()
            .post(&format!("{}/chat/completions", self.api.base))
            .header("Authorization", &format!("Bearer {}", self.api.key))
            .header("Content-Type", "application/json")
            .send(body.to_string().as_bytes())
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let text = resp
            .into_body()
            .read_to_string()
            .map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!(
                "HTTP {status}: {}",
                text.chars().take(200).collect::<String>()
            ));
        }
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("unreadable answer: {e}"))?;
        let out = v["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or("no summary in the answer")?;
        Ok((self.api.summary_model.clone(), out))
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
    nets: Option<(Arc<Settings>, TimeZone)>,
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
        let agent = agent();
        while let Ok(job) = rx.recv() {
            let Ok(ix) = Index::open_reader(&self.dir.join("index.sqlite")) else {
                std::thread::sleep(Duration::from_secs(5));
                continue;
            };
            if let Job::Stored(id) = job
                && let Err(e) = self.follow(&ix, id).and_then(|()| self.net(&ix, id))
            {
                eprintln!("transcripts: following #{id}: {e}");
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

    /// A new recording is part of a net marked to be transcribed: ask for
    /// it, unless another frequency's copy is asked for or stronger.
    fn net(&self, ix: &Index, id: i64) -> Result<(), scanner_store::index::IndexError> {
        let (Some((settings, tz)), Some(row)) = (&self.nets, ix.get(id)?) else {
            return Ok(());
        };
        let wanted = |freq, tg, start| crate::nets::wants_transcript(settings, tz, freq, tg, start);
        if row.transcript.is_some() || !wanted(row.freq_hz, row.dst_id, row.start_ns) {
            return Ok(());
        }
        let near = ix.net_overs(row.start_ns - SAME_NS)?;
        let Some(me) = near.iter().find(|o| o.call.id == id) else {
            return Ok(());
        };
        let copies: Vec<_> = near
            .iter()
            .filter(|o| {
                o.call.id != id
                    && o.call.start_ns <= row.start_ns + SAME_NS
                    && wanted(o.call.freq_hz, o.talkgroup, o.call.start_ns)
            })
            .collect();
        let ids: Vec<i64> = copies.iter().map(|o| o.call.id).collect();
        if copies.iter().any(|o| o.call.snr_db > me.call.snr_db)
            || !ix.transcripts(&ids)?.is_empty()
        {
            return Ok(());
        }
        ix.request_transcripts(&[id], false, now_ns())?;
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
            .post(&format!("{}/audio/transcriptions", self.api.base))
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

/// How the chat model is asked to summarize.
const SUMMARY_SYSTEM: &str = "You summarize amateur radio conversations (QSOs and nets) \
heard on a scanner, from a speech-to-text transcript of each transmission. The transcript \
has errors, most of all in callsigns: read them phonetically, merge obvious variants of \
one station, and mark a callsign you are unsure of with '?'. Write plain text, no \
Markdown headings or bold, at most about 150 words, in this shape:\n\
<one or two sentences: what the conversation was>\n\
Participants: <callsign (name, location) for each station heard, as far as known>\n\
Topics:\n- <topic>\n- <topic>\n\
Add a final 'Notable:' line only for something worth flagging (an emergency, a net \
check-in list, a technical problem, a meeting time). Don't invent what isn't in the \
transcript.";

/// The transcript of a QSO as the summary model reads it: a heading, then
/// one line per over, `[HH:MM:SS] text` in UTC.
pub fn summary_prompt(heading: &str, overs: &[(i64, &str)]) -> String {
    let mut s = format!("{heading}\n\n");
    for (start_ns, text) in overs {
        let t = (start_ns / 1_000_000_000).rem_euclid(86_400);
        s += &format!(
            "[{:02}:{:02}:{:02}] {}\n",
            t / 3600,
            t / 60 % 60,
            t % 60,
            text.trim()
        );
    }
    s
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
