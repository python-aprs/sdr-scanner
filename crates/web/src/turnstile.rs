//! Cloudflare Turnstile: an optional check that whoever signs up is a
//! person. The browser gets a token from Cloudflare, and the scanner asks
//! Cloudflare whether it is good.
//!
//! It is on when `TURNSTILE_SITE_KEY` and `TURNSTILE_SECRET_KEY` are set, in
//! the environment or in a `.env` file in the recordings folder. Then a
//! sign-up without a good token is refused, also while Cloudflare can't be
//! reached.

use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const VERIFY: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";
/// Cloudflare's own limit.
const MAX_TOKEN: usize = 2048;

#[derive(Clone)]
pub struct Turnstile {
    /// Public: the browser shows the widget with it.
    pub site_key: String,
    pub secret: String,
    /// Where tokens are checked: Cloudflare, or a stand-in.
    pub verify_url: String,
}

/// Why a sign-up can't go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// No token, or one that is wrong, used or too old: a new one may do.
    Token,
    /// Nobody could say: Cloudflare is out of reach or doesn't take the
    /// secret key. For the log, not for the visitor.
    Unknown(String),
}

impl Turnstile {
    /// With the keys found in `dir` or the environment, if any. One without
    /// the other is an error, so that a typo doesn't leave sign-ups open.
    pub fn from_env(dir: &Path) -> Result<Option<Turnstile>, String> {
        let var = |name| crate::var_from_env(dir, name);
        match (var("TURNSTILE_SITE_KEY"), var("TURNSTILE_SECRET_KEY")) {
            (None, None) => Ok(None),
            (Some(site_key), Some(secret)) => Ok(Some(Turnstile {
                site_key,
                secret,
                verify_url: VERIFY.into(),
            })),
            _ => Err("Turnstile needs both TURNSTILE_SITE_KEY and TURNSTILE_SECRET_KEY".into()),
        }
    }

    /// Ask Cloudflare about a visitor's token. Blocks for up to 10 s.
    pub fn check(&self, token: &str) -> Result<(), Refused> {
        if token.is_empty() || token.len() > MAX_TOKEN {
            return Err(Refused::Token);
        }
        let v = self.ask(token).map_err(Refused::Unknown)?;
        if v["success"] == true {
            return Ok(());
        }
        let codes: Vec<&str> = v["error-codes"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let theirs = ["invalid-input-response", "timeout-or-duplicate"];
        if !codes.is_empty() && codes.iter().all(|c| theirs.contains(c)) {
            return Err(Refused::Token);
        }
        Err(Refused::Unknown(format!("answered {codes:?}")))
    }

    fn ask(&self, token: &str) -> Result<Value, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            // Refusals can come as a 400, with the reasons in the body.
            .http_status_as_error(false)
            .build()
            .into();
        let body = json!({ "secret": self.secret, "response": token }).to_string();
        let resp = agent
            .post(&self.verify_url)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let text = resp
            .into_body()
            .into_with_config()
            .limit(64 << 10)
            .read_to_string()
            .map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|_| format!("HTTP {status}, not JSON"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_both_keys_or_neither() {
        let dir = tempfile::tempdir().unwrap();
        let with = |text: &str| {
            std::fs::write(dir.path().join(".env"), text).unwrap();
            Turnstile::from_env(dir.path())
        };
        assert!(with("").unwrap().is_none());
        assert!(with("TURNSTILE_SITE_KEY=a\n").is_err());
        assert!(with("TURNSTILE_SECRET_KEY=b\n").is_err());
        let t = with("TURNSTILE_SITE_KEY=a\nTURNSTILE_SECRET_KEY=b\n")
            .unwrap()
            .unwrap();
        assert_eq!((t.site_key.as_str(), t.secret.as_str()), ("a", "b"));
    }
}
