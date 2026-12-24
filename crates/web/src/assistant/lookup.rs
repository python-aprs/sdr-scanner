//! What the chat model can look up: the scanner's own web API, asked in
//! process and with the permissions of the `assistant` group.

use super::speech::Voice;
use super::text::{Local, duration};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use scanner_core::clock::now_ns;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

/// New transcription costs money, and data on the site's uplink: seconds of
/// audio per question, and per session.
const TRANSCRIBE: f64 = 600.0;
const TRANSCRIBE_SESSION: f64 = 1800.0;
/// How long to wait for it.
const TRANSCRIBE_WAIT: Duration = Duration::from_secs(45);
/// Transcripts asked about at once.
const PAGE: usize = 200;

/// Why a lookup has no answer.
#[derive(Debug)]
pub enum Trouble {
    /// Something for the model to act on.
    Say(String),
    /// It didn't work.
    Failed(String),
    Forbidden(String),
}

pub type Found<T = Value> = Result<T, Trouble>;

pub fn say<T>(s: impl Into<String>) -> Found<T> {
    Err(Trouble::Say(s.into()))
}

/// The scanner's API.
#[derive(Clone)]
pub struct Api {
    pub app: Router,
    pub rt: tokio::runtime::Handle,
}

impl Api {
    fn ask(&self, req: Request<Body>) -> Found {
        let app = self.app.clone();
        let path = req.uri().path().to_string();
        let (status, body) = self.rt.block_on(async move {
            let resp = match app.oneshot(req).await {
                Ok(r) => r,
                Err(never) => match never {},
            };
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), 32 << 20).await;
            (status, body.unwrap_or_default())
        });
        let v: Value = serde_json::from_slice(&body).unwrap_or_default();
        if status.is_success() {
            return Ok(v);
        }
        let why = format!("{path}: {status}: {}", v["error"].as_str().unwrap_or(""));
        Err(match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Trouble::Forbidden(why),
            _ => Trouble::Failed(why),
        })
    }

    pub fn get(&self, path: &str, params: &[(&str, String)]) -> Found {
        let q: Vec<String> = params
            .iter()
            .map(|(k, v)| format!("{k}={}", crate::node::control::percent(v)))
            .collect();
        let req = Request::get(format!("/api/v1/{path}?{}", q.join("&"))).body(Body::empty());
        self.ask(req.map_err(|e| Trouble::Failed(e.to_string()))?)
    }

    fn post(&self, path: &str, body: &Value) -> Found {
        let req = Request::post(format!("/api/v1/{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()));
        self.ask(req.map_err(|e| Trouble::Failed(e.to_string()))?)
    }
}

/// A tool's arguments, as the model gave them.
pub struct Args<'a>(pub &'a Map<String, Value>);

impl Args<'_> {
    pub fn num(&self, key: &str) -> Option<f64> {
        let v = self.0.get(key)?;
        v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
    }

    pub fn text(&self, key: &str) -> Option<String> {
        let s = match self.0.get(key)? {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        (!s.is_empty()).then_some(s)
    }
}

/// A tool as the chat model is told of it.
pub fn tool(name: &str, description: &str, params: Value, required: &[&str]) -> Value {
    json!({ "type": "function", "function": {
        "name": name,
        "description": description,
        "parameters": { "type": "object", "properties": params, "required": required },
    }})
}

pub fn number(d: &str) -> Value {
    json!({ "type": "number", "description": d })
}

pub fn string(d: &str) -> Value {
    json!({ "type": "string", "description": d })
}

pub fn frequency() -> Value {
    number("Frequency in MHz, such as 146.52")
}

pub fn channel() -> Value {
    string("Or the channel by name or repeater call sign, such as 'W7DG'")
}

/// Lower-case words and numbers to look a name up by.
pub fn search_words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

pub fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

pub fn mhz(hz: f64) -> f64 {
    (hz / 1e6 * 1e4).round() / 1e4
}

/// `a` where it says something, else what follows.
fn first(options: &[&Value]) -> Value {
    options
        .iter()
        .find(|v| !v.is_null())
        .map_or(Value::Null, |v| (*v).clone())
}

/// Without the keys that say nothing.
pub fn tidy(mut v: Value) -> Value {
    if let Some(m) = v.as_object_mut() {
        m.retain(|_, x| !x.is_null());
    }
    v
}

pub fn start_ns(r: &Value) -> i64 {
    r["start_ns"].as_i64().unwrap_or(0)
}

pub fn audio_secs(r: &Value) -> f64 {
    r["audio_secs"].as_f64().unwrap_or(0.0)
}

pub fn id(r: &Value) -> i64 {
    r["id"].as_i64().unwrap_or(0)
}

/// Transcripts by recording.
pub type Texts = HashMap<i64, Value>;

/// The words of these recordings, of those that have been transcribed.
pub fn texts<'a>(recs: &[&'a Value], done: &'a Texts) -> Vec<(&'a Value, &'a str)> {
    recs.iter()
        .filter_map(|r| {
            let t = done.get(&id(r))?;
            let text = t["text"].as_str().filter(|s| !s.is_empty())?;
            (t["status"] == "done").then_some((*r, text))
        })
        .collect()
}

pub struct Lookup {
    pub api: Api,
    pub tz: Local,
    pub voice: Arc<Voice>,
    /// This node's number, and the ones that aren't worth a mention.
    pub node: String,
    pub private: Vec<String>,
    /// Its channel (Hz), which reports about the band leave out.
    pub own_hz: Option<f64>,
    /// Seconds of audio transcribed this session.
    pub transcribed: f64,
    /// The Nets page, and when it was read.
    pub(super) nets: Option<(Instant, Vec<Value>)>,
}

impl Lookup {
    pub fn tools() -> Vec<Value> {
        let mut t = vec![
            tool(
                "recent_transmissions",
                "The latest transmissions the scanner recorded, newest first, on any frequency \
                 or one. Leaves out this node's own channel unless asked for by frequency.",
                json!({
                    "frequency_mhz": frequency(),
                    "channel": channel(),
                    "callsign": string("Only digital voice calls from this call sign"),
                    "minutes": number("How far back, default 60"),
                }),
                &[],
            ),
            tool(
                "busy_channels",
                "The busiest channels by talk time, with how many conversations each had. It \
                 can't show whether any was a net.",
                json!({ "hours": number("How far back, default 3, at most 48") }),
                &[],
            ),
            tool(
                "recent_packets",
                "APRS and other packets the scanner decoded: how many, the busiest stations, \
                 the latest. For Winlink use winlink_activity.",
                json!({
                    "search": string("Only packets containing this text, such as a call sign"),
                    "minutes": number("How far back, default 60"),
                }),
                &[],
            ),
            tool(
                "scanner_status",
                "Whether the scanner is running, for how long, what it covers and what is on \
                 the air now.",
                json!({}),
                &[],
            ),
            tool(
                "node_status",
                "This AllStarLink node: linked nodes now, recent links, uptime, and how much it \
                 has transmitted and received in the last hour, day and week. Phone apps count \
                 as links.",
                json!({}),
                &[],
            ),
            tool(
                "what_was_said",
                "What was said on a frequency or repeater: transcripts of its overs, made now \
                 if there are none yet (which takes a while). Give the frequency or channel, \
                 and a window that fits the question: for 'around 8' an hour from 7:45. From \
                 `start` on, or the latest without one, as far as the transcribing allowance \
                 goes. To tell whether something was a net, use find_nets.",
                json!({
                    "frequency_mhz": frequency(),
                    "channel": channel(),
                    "start": string(
                        "Local start, 'YYYY-MM-DD HH:MM'. Default: 2 hours before the end"),
                    "end": string("Local end, 'YYYY-MM-DD HH:MM'. Default: now"),
                }),
                &[],
            ),
            tool(
                "winlink_activity",
                "Winlink (radio email) heard: the sessions decoded, by frequency, and other \
                 packet connections that may be Winlink. Use it for any question about Winlink.",
                json!({
                    "station": string("Only with this call sign"),
                    "hours": number("How far back, default 24"),
                }),
                &[],
            ),
        ];
        t.extend(Self::net_tools());
        t
    }

    /// `None` if there is no such tool.
    pub fn call(&mut self, name: &str, a: &Args) -> Option<Found> {
        Some(match name {
            "recent_transmissions" => self.recent_transmissions(a),
            "busy_channels" => self.busy_channels(a),
            "recent_packets" => self.recent_packets(a),
            "scanner_status" => self.scanner_status(),
            "node_status" => self.node_status(),
            "what_was_said" => self.what_was_said(a),
            "winlink_activity" => self.winlink_activity(a),
            "find_nets" => self.find_nets(a),
            "net_history" => self.net_history(a),
            _ => return None,
        })
    }

    /// The frequency (Hz) meant, `None` for any.
    pub(super) fn find(&self, a: &Args) -> Found<Option<f64>> {
        if let Some(f) = a.num("frequency_mhz").filter(|f| *f > 0.0) {
            return Ok(Some(if f < 1e6 { f * 1e6 } else { f }));
        }
        let Some(name) = a.text("channel") else {
            return Ok(None);
        };
        let want = search_words(&name);
        let mut hits: Vec<(f64, String)> = Vec::new();
        for c in list(&self.api.get("channels", &[])?) {
            let hz = c["freq_hz"].as_f64().unwrap_or(0.0);
            let mut names = vec![c["name"].as_str().unwrap_or("")];
            names.extend(list(&c["sites"]).iter().filter_map(|s| s["name"].as_str()));
            let all = format!("{} {:.3}", names.join(" "), hz / 1e6).to_lowercase();
            if !want.is_empty()
                && want.iter().all(|w| all.contains(w))
                && c["kind"] != "repeater_input"
                && !hits.iter().any(|(f, _)| *f == hz)
            {
                let name = names.iter().find(|n| !n.is_empty()).unwrap_or(&"");
                hits.push((hz, name.to_string()));
            }
        }
        match &hits[..] {
            [] => say(format!(
                "no channel is called {name:?}; ask for the frequency"
            )),
            [(hz, _)] => Ok(Some(*hz)),
            _ => {
                let some: Vec<String> = hits
                    .iter()
                    .take(8)
                    .map(|(f, n)| format!("{} {n}", mhz(*f)))
                    .collect();
                say(format!(
                    "several channels match, ask which: {}",
                    some.join(", ")
                ))
            }
        }
    }

    pub(super) fn is_own(&self, hz: f64) -> bool {
        self.own_hz.is_some_and(|own| (hz - own).abs() < 2500.0)
    }

    fn row(&self, r: &Value) -> Value {
        let secs = r["signal_secs"].as_f64().unwrap_or(audio_secs(r));
        tidy(json!({
            "time": self.tz.time(start_ns(r) / 1_000_000),
            "mhz": mhz(r["freq_hz"].as_f64().unwrap_or(0.0)),
            "channel": r["channel"],
            "seconds": secs.round() as i64,
            "mode": r["mode"],
            "from": first(&[&r["src_user"]["callsign"], &r["alias"], &r["ysf"]["src"],
                &r["dstar"]["my"]]),
            "talkgroup": r["talkgroup"]["name"],
            "morse": r["cw"]["text"],
        }))
    }

    /// The last thing heard on a frequency.
    fn last_heard(&self, hz: f64) -> Found {
        let mut q = near(hz);
        q.push(("limit", "1".into()));
        let v = self.api.get("recordings", &q)?;
        Ok(list(&v["items"])
            .first()
            .map_or(json!("never"), |r| self.row(r)))
    }

    fn recent_transmissions(&self, a: &Args) -> Found {
        let hz = self.find(a)?;
        let minutes = a.num("minutes").unwrap_or(60.0);
        let mut q = hz.map(near).unwrap_or_default();
        q.extend([
            ("since", ago(minutes * 60.0).to_string()),
            ("min_secs", "1".into()),
            ("limit", "500".into()),
        ]);
        if let Some(c) = a.text("callsign") {
            q.push(("callsign", c));
        }
        let v = self.api.get("recordings", &q)?;
        let mut rows: Vec<&Value> = list(&v["items"]).iter().collect();
        if hz.is_none() {
            rows.retain(|r| !self.is_own(r["freq_hz"].as_f64().unwrap_or(0.0)));
        }
        let count = match rows.len() {
            n @ 490.. => json!(format!("{n} or more")),
            n => json!(n),
        };
        let mut out = json!({
            "minutes": minutes,
            "count": count,
            "latest": rows.iter().take(12).map(|r| self.row(r)).collect::<Vec<_>>(),
        });
        if let Some(hz) = hz.filter(|_| rows.is_empty()) {
            out["last_heard"] = self.last_heard(hz)?;
        }
        Ok(out)
    }

    fn busy_channels(&self, a: &Args) -> Found {
        let hours = a.num("hours").unwrap_or(3.0).clamp(1.0, 48.0);
        let v = self.api.get("qsos", &[("hours", hours.to_string())])?;
        #[derive(Default)]
        struct Busy {
            hz: f64,
            channel: Value,
            conversations: usize,
            secs: f64,
        }
        let mut by: HashMap<i64, Busy> = HashMap::new();
        for q in list(&v["items"]) {
            let f = q["freqs"][0].as_f64().unwrap_or(0.0);
            if self.is_own(f) {
                continue;
            }
            let b = by.entry((f / 2500.0).round() as i64).or_default();
            b.hz = f;
            b.conversations += 1;
            b.secs += q["talk_secs"].as_f64().unwrap_or(0.0);
            for r in list(&q["takes"]).iter().map(|t| &t["rec"]) {
                if !r["channel"].is_null()
                    && (r["freq_hz"].as_f64().unwrap_or(0.0) - f).abs() < 2500.0
                {
                    b.channel = r["channel"].clone();
                }
            }
        }
        let mut top: Vec<Busy> = by.into_values().collect();
        top.sort_by(|a, b| b.secs.total_cmp(&a.secs));
        let busiest: Vec<Value> = top
            .iter()
            .take(6)
            .map(|b| {
                tidy(json!({
                    "mhz": mhz(b.hz),
                    "channel": b.channel,
                    "conversations": b.conversations,
                    "talk_time": duration(b.secs),
                }))
            })
            .collect();
        Ok(json!({ "hours": hours, "active_channels": top.len(), "busiest": busiest }))
    }

    fn recent_packets(&self, a: &Args) -> Found {
        let minutes = a.num("minutes").unwrap_or(60.0);
        let mut q = vec![
            ("since", ago(minutes * 60.0).to_string()),
            ("limit", "1000".into()),
        ];
        if let Some(s) = a.text("search") {
            q.push(("q", s));
        }
        let v = self.api.get("packets", &q)?;
        let rows = list(&v["items"]);
        let latest: Vec<Value> = rows
            .iter()
            .take(8)
            .map(|r| {
                let text = r["text"].as_str().unwrap_or("");
                json!({
                    "time": self.tz.time(r["time_ns"].as_i64().unwrap_or(0) / 1_000_000),
                    "mhz": mhz(r["freq_hz"].as_f64().unwrap_or(0.0)),
                    "packet": text.chars().take(160).collect::<String>(),
                })
            })
            .collect();
        let sources = rows.iter().filter_map(|r| r["source"].as_str());
        let count = match rows.len() {
            1000 => json!("1000 or more"),
            n => json!(n),
        };
        Ok(json!({
            "minutes": minutes,
            "count": count,
            "busiest_stations": most(sources, 5).into_iter().map(|(s, n)| json!({s: n}))
                .collect::<Vec<_>>(),
            "latest": latest,
        }))
    }

    /// The band heard (MHz), `None` where there is no radio.
    pub(super) fn covers(&self) -> Found<Option<(f64, f64)>> {
        let s = self.api.get("status", &[])?;
        if s["no_radio"] == true {
            return Ok(None);
        }
        let half = s["sample_rate"].as_f64().unwrap_or(0.0) / 2e6;
        let mid = s["center_freq_hz"].as_f64().unwrap_or(0.0) / 1e6;
        let round = |x: f64| (x * 100.0).round() / 100.0;
        Ok(Some((round(mid - half), round(mid + half))))
    }

    fn scanner_status(&self) -> Found {
        let s = self.api.get("status", &[])?;
        let now: Vec<f64> = list(&s["active"])
            .iter()
            .filter_map(|a| a["freq_hz"].as_f64())
            .map(mhz)
            .collect();
        Ok(json!({
            "running_for": duration(s["uptime_s"].as_f64().unwrap_or(0.0)),
            "covers_mhz": self.covers()?,
            "transmissions_recorded_since_start": s["recorded"],
            "on_the_air_now_mhz": now,
            "samples_dropped": s["samples_dropped"],
            "receiver": s["source"],
        }))
    }

    fn is_private(&self, node: &str) -> bool {
        self.private.iter().any(|p| p == node)
    }

    /// The nodes linked now.
    pub fn linked(&self) -> Found<Vec<String>> {
        let q = [("node", self.node.clone()), ("history", "false".into())];
        let d = self.api.get("node", &q)?;
        Ok(list(&d["now"]["links"])
            .iter()
            .filter_map(|k| k["node"].as_str())
            .filter(|n| !self.is_private(n))
            .map(String::from)
            .collect())
    }

    fn node_status(&self) -> Found {
        let q = [("node", self.node.clone()), ("limit", "1".into())];
        let d = self.api.get("node", &q)?;
        let (now, hist, names) = (&d["now"], &d["history"], &d["names"]);
        let name = |n: &str| {
            let v = &names[n];
            [Some(n), v["callsign"].as_str(), v["location"].as_str()]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let time = |v: &Value| v.as_i64().map(|ms| self.tz.time(ms));
        let mut recent: Vec<(String, usize, Value)> = Vec::new();
        for k in list(&hist["link_log"]) {
            // Newest first.
            let node = k["node"].as_str().unwrap_or("");
            if self.is_private(node) {
                continue;
            }
            let who = if node.bytes().all(|b| b.is_ascii_digit()) {
                name(node)
            } else {
                format!("a phone app logged in as {node}")
            };
            match recent.iter_mut().find(|(w, ..)| *w == who) {
                Some((_, times, _)) => *times += 1,
                None => {
                    let until = time(&k["down_ms"]).unwrap_or("still linked".into());
                    let last = json!({ "last_from": time(&k["up_ms"]), "last_until": until });
                    recent.push((who, 1, last));
                }
            }
        }
        let recent: Vec<Value> = recent
            .into_iter()
            .take(8)
            .map(|(who, times, mut v)| {
                v["who"] = json!(who);
                v["times"] = json!(times);
                v
            })
            .collect();
        let airtime: Map<String, Value> = ["hour", "day", "week"]
            .into_iter()
            .filter(|k| !hist[k].is_null())
            .map(|k| {
                let t = &hist[k];
                let secs = |v: &Value| duration(v.as_f64().unwrap_or(0.0));
                let total = json!({
                    "transmissions": t["tx"],
                    "transmit_time": secs(&t["tx_secs"]),
                    "receive_time": secs(&t["rx_secs"]),
                });
                (k.to_string(), total)
            })
            .collect();
        let linked: Vec<Value> = list(&now["links"])
            .iter()
            .filter(|k| !self.is_private(k["node"].as_str().unwrap_or("")))
            .map(|k| {
                json!({
                    "node": name(k["node"].as_str().unwrap_or("")),
                    "since": time(&k["up_ms"]),
                    "talking": k["keyed"],
                })
            })
            .collect();
        // With its mode letter in front.
        let network: HashSet<&str> = list(&now["network"])
            .iter()
            .filter_map(|n| n.as_str())
            .map(|n| n.trim_start_matches(['T', 'R', 'C']))
            .filter(|n| !self.is_private(n))
            .collect();
        Ok(json!({
            "this_node": self.node,
            "asterisk_connected": now["ami"],
            "up_for": now["uptime_s"].as_f64().map(duration),
            "linked_now": linked,
            "nodes_in_network": network.len(),
            "airtime": airtime,
            "stations_that_linked_to_this_node_lately":
                if recent.is_empty() { json!("nobody") } else { json!(recent) },
        }))
    }

    /// Local times from the model as Unix ms.
    pub(super) fn window(&self, a: &Args, hours: f64, most: f64) -> Found<(i64, i64)> {
        let read = |key: &str| -> Found<Option<i64>> {
            let Some(s) = a.text(key) else {
                return Ok(None);
            };
            let t: Result<jiff::civil::DateTime, _> = s.parse();
            let at = t.and_then(|t| t.to_zoned(self.tz.0.clone()));
            match at {
                Ok(z) => Ok(Some(z.timestamp().as_millisecond())),
                Err(_) => say(format!("{key} is 'YYYY-MM-DD HH:MM', not {s:?}")),
            }
        };
        let now = now_ns() / 1_000_000;
        let until = read("end")?.unwrap_or(now).min(now);
        let since = read("start")?.unwrap_or(until - (hours * 3600e3) as i64);
        if since < until && (until - since) as f64 <= most * 3600e3 {
            return Ok((since, until));
        }
        say(format!(
            "nothing looked up. It is {}: start must be before that and before end, at most \
             {most} hours. If they mean a time still to come, tell them it hasn't happened yet, \
             or look at the same time a day earlier and say which day it was",
            self.tz.now().strftime("%A %Y-%m-%d %H:%M")
        ))
    }

    fn what_was_said(&mut self, a: &Args) -> Found {
        let Some(hz) = self.find(a)? else {
            return say("needs a frequency or channel; ask for it");
        };
        let (since, until) = self.window(a, 2.0, 48.0)?;
        // QSOs are listed by when they began, so look back past the window.
        let mut q = near(hz);
        q.extend([
            ("before", secs(until)),
            ("hours", ((until - since) as f64 / 3600e3 + 3.0).to_string()),
            ("orphans", "true".into()),
        ]);
        let v = self.api.get("qsos", &q)?;
        let takes: Vec<&Value> = list(&v["items"])
            .iter()
            .flat_map(|q| list(&q["takes"]))
            .map(|t| &t["rec"])
            .collect();
        let mut recs = overs(&takes, since, until);
        if recs.is_empty() {
            return Ok(json!({ "overs": 0, "last_heard": self.last_heard(hz)? }));
        }
        let from_start = a.text("start").is_some();
        if from_start {
            recs.truncate(PAGE);
        } else {
            recs.drain(..recs.len().saturating_sub(PAGE));
        }
        let mut order = recs.clone();
        if !from_start {
            order.reverse();
        }
        let done = self.transcribe(&order, TRANSCRIBE)?;
        let heard = texts(&recs, &done);
        let pending = done.values().filter(|t| t["status"] == "pending").count();
        let said: Vec<String> = heard
            .iter()
            .map(|(r, t)| format!("{}: {t}", self.tz.time(start_ns(r) / 1_000_000)))
            .collect();
        Ok(json!({
            "mhz": mhz(hz),
            "channel": recs.iter().map(|r| &r["channel"]).find(|c| !c.is_null()),
            "overs": recs.len(),
            "transcribed": heard.len(),
            "still_being_transcribed": pending,
            "not_transcribed": recs.len() - done.len(),
            "said": said,
        }))
    }

    /// The transcripts of `recs`. Has missing ones made, first ones first,
    /// within the allowance (and `most` seconds of audio).
    pub(super) fn transcribe(&mut self, recs: &[&Value], most: f64) -> Found<Texts> {
        let mut done = self.transcripts(recs)?;
        let left = most.min(TRANSCRIBE_SESSION - self.transcribed);
        let (mut new, mut wait, mut spent) = (Vec::new(), Vec::new(), 0.0);
        for r in recs {
            match done.get(&id(r)).map(|t| t["status"].as_str()) {
                Some(Some("done")) => {}
                Some(Some("pending")) => wait.push(id(r)),
                _ if spent + audio_secs(r) <= left => {
                    spent += audio_secs(r);
                    new.push(id(r));
                }
                _ => {}
            }
        }
        if !new.is_empty() {
            match self.api.post("transcripts", &json!({ "ids": new })) {
                Ok(_) => {
                    eprintln!(
                        "assistant: asked for {} transcripts, {spent:.0} s of audio",
                        new.len()
                    );
                    self.transcribed += spent;
                    wait.extend(new);
                }
                // It may only read them.
                Err(Trouble::Forbidden(_)) => {}
                // Or this scanner makes none.
                Err(Trouble::Failed(e)) => eprintln!("assistant: {e}"),
                Err(e) => return Err(e),
            }
        }
        if wait.is_empty() {
            return Ok(done);
        }
        self.voice.speak("Stand by, transcribing.");
        let end = Instant::now() + TRANSCRIBE_WAIT;
        while Instant::now() < end && !self.voice.off() {
            std::thread::sleep(Duration::from_millis(500));
            done = self.transcripts(recs)?;
            let pending = |i: &i64| done.get(i).is_some_and(|t| t["status"] == "pending");
            if !wait.iter().any(pending) {
                break;
            }
        }
        Ok(done)
    }

    pub(super) fn transcripts(&self, recs: &[&Value]) -> Found<Texts> {
        let ids: Vec<i64> = recs.iter().map(|r| id(r)).collect();
        self.transcripts_of(&ids)
    }

    pub(super) fn transcripts_of(&self, ids: &[i64]) -> Found<Texts> {
        let mut out = Texts::new();
        for some in ids.chunks(PAGE) {
            let ids: Vec<String> = some.iter().map(i64::to_string).collect();
            let mut v = self.api.get("transcripts", &[("ids", ids.join(","))])?;
            if let Value::Array(items) = v["items"].take() {
                out.extend(items.into_iter().map(|t| (id(&t), t)));
            }
        }
        Ok(out)
    }

    fn winlink_activity(&self, a: &Args) -> Found {
        let hours = a.num("hours").unwrap_or(24.0);
        let mut q = vec![("since", ago(hours * 3600.0).to_string())];
        if let Some(s) = a.text("station") {
            q.push(("q", s));
        }
        let with = |more: &[(&'static str, &str)]| {
            let mut q = q.clone();
            q.extend(more.iter().map(|(k, v)| (*k, v.to_string())));
            q
        };
        let v = self
            .api
            .get("winlink", &with(&[("empty", "true"), ("limit", "200")]))?;
        let page = list(&v["items"]);
        let pair = |a: &Value, b: &Value| -> BTreeSet<String> {
            [a, b]
                .iter()
                .map(|s| s.as_str().unwrap_or("").to_string())
                .collect()
        };
        let sessions: HashSet<BTreeSet<String>> = page
            .iter()
            .map(|x| pair(&x["caller"], &x["called"]))
            .collect();
        // Connected packets are few, so leave out the busy APRS channel.
        let mut other: BTreeMap<(String, String), usize> = BTreeMap::new();
        for side in [("freq_max", "144385000"), ("freq_min", "144395000")] {
            let v = self.api.get("packets", &with(&[side, ("limit", "1000")]))?;
            for r in list(&v["items"]).iter().filter(|r| !r["frame"].is_null()) {
                let who = pair(&r["source"], &r["dest"]);
                if !sessions.contains(&who) {
                    let who: Vec<String> = who.into_iter().collect();
                    let f = format!("{:.3}", r["freq_hz"].as_f64().unwrap_or(0.0) / 1e6);
                    *other.entry((f, who.join(" and "))).or_default() += 1;
                }
            }
        }
        let mut other: Vec<_> = other.into_iter().collect();
        other.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let three = |x: &Value| format!("{:.3}", x["freq_hz"].as_f64().unwrap_or(0.0) / 1e6);
        let latest: Vec<Value> = page
            .iter()
            .take(8)
            .map(|x| {
                tidy(json!({
                    "time": self.tz.time(start_ns(x) / 1_000_000),
                    "mhz": three(x),
                    "caller": x["caller"],
                    "called": x["called"],
                    "messages": list(&x["transfers"]).len(),
                    "turned_away": (x["refused"] == true).then_some(true),
                }))
            })
            .collect();
        let mut by_mhz: BTreeMap<String, usize> = BTreeMap::new();
        for x in page {
            *by_mhz.entry(three(x)).or_default() += 1;
        }
        Ok(json!({
            "hours": hours,
            "winlink_sessions": page.len(),
            "sessions_by_mhz": by_mhz,
            "latest": latest,
            "other_packet_connections": other.iter().take(6)
                .map(|((f, who), n)| json!({ "mhz": f, "stations": who, "packets": n }))
                .collect::<Vec<_>>(),
        }))
    }
}

/// The recordings with audio that start in a window (Unix ms), oldest first.
pub fn overs<'a>(recs: &[&'a Value], since: i64, until: i64) -> Vec<&'a Value> {
    let mut v: Vec<&Value> = recs
        .iter()
        .copied()
        .filter(|r| {
            let ms = start_ns(r) / 1_000_000;
            since <= ms && ms < until && audio_secs(r) >= 1.0
        })
        .collect();
    v.sort_by_key(|r| start_ns(r));
    v
}

/// How often each comes up, most often first.
pub fn most<'a>(items: impl Iterator<Item = &'a str>, n: usize) -> Vec<(&'a str, usize)> {
    let mut by: Vec<(&str, usize)> = Vec::new();
    for x in items {
        match by.iter_mut().find(|(y, _)| *y == x) {
            Some((_, n)) => *n += 1,
            None => by.push((x, 1)),
        }
    }
    by.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    by.truncate(n);
    by
}

pub fn near(hz: f64) -> Vec<(&'static str, String)> {
    vec![
        ("freq_min", (hz - 1300.0).to_string()),
        ("freq_max", (hz + 1300.0).to_string()),
    ]
}

/// Unix seconds, this long ago.
fn ago(secs: f64) -> f64 {
    now_ns() as f64 / 1e9 - secs
}

/// Unix ms as the API takes times.
pub fn secs(ms: i64) -> String {
    (ms as f64 / 1e3).to_string()
}
