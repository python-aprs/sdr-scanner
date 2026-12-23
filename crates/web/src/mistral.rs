//! Mistral's API: speech to text, chat and speech. Transcripts, summaries
//! and the voice assistant all go through here.
//!
//! The key is `MISTRAL_API_KEY` from the environment, or from a `.env` file
//! in the recordings folder.

use base64::Engine;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const BASE: &str = "https://api.mistral.ai/v1";

/// Where to call and how to sign in.
#[derive(Clone)]
pub struct Mistral {
    /// `https://api.mistral.ai/v1`, or a stand-in.
    pub base: String,
    pub key: String,
    /// The longest a call takes.
    pub timeout: Duration,
}

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// Rate limited, down, or out of reach: worth another try.
    #[error("{0}")]
    Later(String),
    #[error("{0}")]
    Never(String),
}

impl Mistral {
    /// With the key found in `dir` or the environment, if there is one;
    /// `MISTRAL_API_URL` (its `/v1` base) stands in for the real one: a
    /// proxy, a test.
    pub fn from_env(dir: &Path) -> Option<Mistral> {
        Some(Mistral {
            base: std::env::var("MISTRAL_API_URL").unwrap_or_else(|_| BASE.into()),
            key: crate::var_from_env(dir, "MISTRAL_API_KEY")?,
            timeout: Duration::from_secs(180),
        })
    }

    fn post(&self, path: &str, ctype: &str, body: &[u8]) -> Result<Value, Failure> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .build()
            .into();
        let resp = agent
            .post(&format!("{}{path}", self.base))
            .header("Authorization", &format!("Bearer {}", self.key))
            .header("Content-Type", ctype)
            .send(body)
            .map_err(|e| Failure::Later(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .into_body()
            .into_with_config()
            .limit(64 << 20)
            .read_to_string()
            .map_err(|e| Failure::Later(e.to_string()))?;
        let why = || {
            let start: String = text.chars().take(200).collect();
            format!("HTTP {status}: {start}")
        };
        match status {
            200 => serde_json::from_str(&text)
                .map_err(|e| Failure::Never(format!("unreadable answer: {e}"))),
            429 | 500.. => Err(Failure::Later(why())),
            _ => Err(Failure::Never(why())),
        }
    }

    /// Speech to text: a WAV file, and form fields such as `model`.
    pub fn transcribe(
        &self,
        fields: &[(&str, &str)],
        name: &str,
        wav: &[u8],
    ) -> Result<Value, Failure> {
        let (ctype, body) = multipart(fields, name, wav);
        self.post("/audio/transcriptions", &ctype, &body)
    }

    /// The chat model's message in answer to `body`.
    pub fn chat(&self, body: &Value) -> Result<Value, Failure> {
        let body = body.to_string();
        let mut v = self.post("/chat/completions", "application/json", body.as_bytes())?;
        match v["choices"][0]["message"].take() {
            Value::Null => Err(Failure::Never("no message in the answer".into())),
            m => Ok(m),
        }
    }

    /// `text` spoken, as a WAV file.
    pub fn speech(&self, model: &str, voice: &str, text: &str) -> Result<Vec<u8>, Failure> {
        let body = json!({
            "model": model,
            "input": text,
            "voice_id": voice,
            "response_format": "wav",
        })
        .to_string();
        let v = self.post("/audio/speech", "application/json", body.as_bytes())?;
        v["audio_data"]
            .as_str()
            .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
            .ok_or_else(|| Failure::Never("no audio in the answer".into()))
    }
}

/// What a message says: a string, or chunks from a model that reasons.
pub fn content(message: &Value) -> String {
    match &message["content"] {
        Value::Array(chunks) => chunks
            .iter()
            .filter(|c| c["type"] == "text")
            .filter_map(|c| c["text"].as_str())
            .collect(),
        c => c.as_str().unwrap_or_default().into(),
    }
}

/// A `multipart/form-data` body: text fields, then the file.
fn multipart(fields: &[(&str, &str)], name: &str, file: &[u8]) -> (String, Vec<u8>) {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let boundary = format!(
        "scanner{:016x}{:x}",
        scanner_core::clock::now_ns(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_key_in_a_dot_env() {
        let dir = tempfile::tempdir().unwrap();
        // The environment wins when it has one, so only check the file
        // when it doesn't.
        if std::env::var("MISTRAL_API_KEY").is_err() {
            assert!(Mistral::from_env(dir.path()).is_none());
            std::fs::write(
                dir.path().join(".env"),
                "# keys\nOTHER=1\nexport MISTRAL_API_KEY=\"abc123\"\n",
            )
            .unwrap();
            assert_eq!(Mistral::from_env(dir.path()).unwrap().key, "abc123");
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

    #[test]
    fn content_is_a_string_or_chunks() {
        assert_eq!(content(&json!({ "content": "a" })), "a");
        let chunks =
            json!({ "content": [{ "type": "thinking" }, { "type": "text", "text": "b" }] });
        assert_eq!(content(&chunks), "b");
        assert_eq!(content(&json!({ "content": null })), "");
    }
}
