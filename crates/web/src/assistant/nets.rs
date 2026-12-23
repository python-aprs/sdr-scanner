//! Questions about nets: the scanner's Nets page has the regular ones and
//! when each was heard. [`Lookup::find_nets`] tells whether some other long
//! conversation was one, by listening to where a net would have opened.

use super::lookup::*;
use super::text::{any_case, duration, find_calls};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Conversations listened into a question, of those reported on.
const LOOK: usize = 5;
const LIST: usize = 10;
/// Seconds of each, from where a net would open.
const LISTEN: f64 = 100.0;
/// A conversation this near a net's time is that net.
const NEAR_MS: i64 = 20 * 60_000;

const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// What people say on a net and hardly elsewhere.
static SIGNS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    [
        ("net control", r"\bnet control"),
        ("check-ins", r"\bcheck(?:ed|ing)?[- ]?ins?\b"),
        (
            OPENS,
            r"\b(?:open|clos|secur|start|welcome)\w*(?: up| down| to)? (?:the|this|our|tonight's) (?:[^.?!]{0,60} )?net\b|\bdirected net\b",
        ),
        (
            "running the net",
            r"\b(?:call|run)\w* (?:the|this|our|tonight's) (?:[^.?!]{0,60} )?net\b",
        ),
        (
            "naming the net",
            r"\bthis is the [^.?!]{0,60}\bnet\b|\b(?:tonight's|this evening's|weekly|nightly) net\b",
        ),
        (
            "a schedule",
            r"\b(?:every|each) (?:week|\w+day|day|night|evening|morning)",
        ),
        ("roll call", r"\broll ?call\b"),
        (
            "asking for traffic",
            r"\b(?:any|with|list(?:ed|ing)?|emergency|priority) traffic\b",
        ),
    ]
    .map(|(name, p)| (name, any_case(p)))
    .into()
});
const OPENS: &str = "opening or closing the net";
/// Alone, these may be talk about anything.
const VAGUE: [&str; 2] = ["a schedule", "asking for traffic"];

fn signs(text: &str) -> Vec<&'static str> {
    SIGNS
        .iter()
        .filter(|(_, r)| r.is_match(text))
        .map(|(n, _)| *n)
        .collect()
}

/// Names of nets said in `text`.
fn net_names(text: &str) -> Vec<&str> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b((?:[A-Z0-9][\w'-]* ){1,6}[Nn]et)\b").expect("a pattern in the source")
    });
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("[A-Za-z]{2}.* ").expect("a pattern in the source"));
    NAME.find_iter(text)
        .filter(|m| !text[m.end()..].to_lowercase().starts_with(" control"))
        .map(|m| m.as_str())
        .filter(|n| WORDS.is_match(n) && !n.eq_ignore_ascii_case("the net"))
        .collect()
}

/// A net on the Nets page.
struct Listed<'a> {
    name: &'a str,
    days: u64,
    /// Minutes after midnight.
    at: u64,
    freqs: Vec<f64>,
    place: String,
}

impl Listed<'_> {
    fn on(&self, day: usize) -> bool {
        self.days >> day & 1 == 1
    }
}

/// "8:05 PM" from minutes after midnight.
fn clock(min: u64) -> String {
    let (h, m) = (min / 60 % 24, min % 60);
    let half = if h < 12 { "AM" } else { "PM" };
    format!("{}:{m:02} {half}", (h + 11) % 12 + 1)
}

fn or_none(v: &[String]) -> String {
    if v.is_empty() {
        "none".into()
    } else {
        v.join("; ")
    }
}

/// The nets on the page, without what was looked at and isn't one.
fn listed(nets: &[Value]) -> impl Iterator<Item = &Value> {
    let named = |n: &&Value| n["name"].as_str().is_some_and(|s| !s.is_empty());
    nets.iter().filter(named).filter(|n| n["is_net"] != false)
}

fn known(nets: &[Value]) -> Vec<Listed<'_>> {
    listed(nets)
        .map(|n| {
            let freqs: Vec<f64> = list(&n["freqs"]).iter().filter_map(Value::as_f64).collect();
            let mhz: Vec<String> = freqs.iter().map(|f| mhz(*f).to_string()).collect();
            let mut place = mhz.join(" and ");
            if let Some(tg) = n["talkgroup"].as_i64() {
                let name = n["talkgroup_name"].as_str();
                place += &format!(", DMR {}", name.map_or(tg.to_string(), String::from));
            }
            Listed {
                name: n["name"].as_str().unwrap_or(""),
                days: n["days"].as_u64().unwrap_or(0),
                at: n["start_min"].as_u64().unwrap_or(0) % 1440,
                freqs,
                place,
            }
        })
        .collect()
}

impl Lookup {
    pub(super) fn net_tools() -> Vec<Value> {
        vec![
            tool(
                "find_nets",
                "Look for nets: scheduled gatherings with a net control station and check-ins. \
                 Finds the long conversations in a window on every channel or one, listens to \
                 where a net would open, and checks whether the channel is busy at that time on \
                 other days. Use it for any question about nets, also 'was that a net?'.",
                json!({
                    "frequency_mhz": frequency(),
                    "channel": channel(),
                    "start": string(
                        "Local start, 'YYYY-MM-DD HH:MM'. Default: 24 hours before the end"),
                    "end": string("Local end, 'YYYY-MM-DD HH:MM'. Default: now"),
                }),
                &[],
            ),
            tool(
                "net_history",
                "The past dates of a regular net: when it was heard, for how long, and when it \
                 was missed. For whether or when a net ran; for what was said, call \
                 what_was_said with the frequency and times from here. Without a name, the \
                 dates on which any net was missed.",
                json!({ "name": string(
                    "The net's name, or part of it, or its frequency, such as 146.88") }),
                &[],
            ),
        ]
    }

    /// The Nets page: nothing if it can't be read.
    fn net_list(&mut self) -> &[Value] {
        let fresh = |at: &Instant| at.elapsed() < Duration::from_secs(60);
        if !self.nets.as_ref().is_some_and(|(at, _)| fresh(at)) {
            let nets = match self.api.get("nets", &[]) {
                Ok(v) => list(&v["nets"]).to_vec(),
                Err(e) => {
                    eprintln!("assistant: no list of nets: {e:?}");
                    Vec::new()
                }
            };
            self.nets = Some((Instant::now(), nets));
        }
        self.nets.as_ref().map_or(&[], |(_, n)| n)
    }

    /// The nets day by day, and last night's: the model is poor at working
    /// that out. `None` when there are none.
    pub(super) fn schedule(&mut self) -> Option<String> {
        let tz = self.tz.clone();
        let now = tz.now();
        let today = now.weekday().to_monday_zero_offset() as usize;
        let minute = now.hour() as u64 * 60 + now.minute() as u64;
        let list = self.net_list();
        let nets = known(list);
        if nets.is_empty() {
            return None;
        }
        let mut out = String::new();
        let mut left = Vec::new();
        for (i, day) in DAYS.iter().enumerate() {
            let mut on: Vec<&Listed> = nets.iter().filter(|n| n.on(i)).collect();
            on.sort_by_key(|n| n.at);
            let each: Vec<String> = on
                .iter()
                .map(|n| format!("{} at {} on {}", n.name, clock(n.at), n.place))
                .collect();
            let which = match (i + 7 - today) % 7 {
                0 => " (today)",
                1 => " (tomorrow)",
                6 => " (yesterday)",
                _ => "",
            };
            if i == today {
                left = on
                    .iter()
                    .filter(|n| n.at > minute)
                    .map(|n| format!("{} at {}", n.name, clock(n.at)))
                    .collect();
            }
            out += &format!("{day}{which}, {}: {}\n", on.len(), or_none(&each));
        }
        out += &format!(
            "Still to come today and tonight, {}: {}\n",
            DAYS[today],
            or_none(&left)
        );
        // Which were heard yesterday evening.
        let day = now.date().yesterday().ok()?;
        let from = tz.ms(day, 17, 0)?;
        let mut due: Vec<(i64, &str, &str)> = Vec::new();
        for n in listed(list) {
            for x in super::lookup::list(&n["sessions"]) {
                let ms = x["due_ms"].as_i64().unwrap_or(0);
                if (from..from + 7 * 3_600_000).contains(&ms) {
                    due.push((
                        ms,
                        n["name"].as_str().unwrap_or(""),
                        x["heard"].as_str().unwrap_or(""),
                    ));
                }
            }
        }
        due.sort();
        let groups: Vec<String> = ["yes", "little", "no", "off"]
            .iter()
            .filter_map(|state| {
                let on: Vec<String> = due
                    .iter()
                    .filter(|(_, _, h)| h == state)
                    .map(|(ms, n, _)| format!("{n} at {}", tz.clock(*ms)))
                    .collect();
                (!on.is_empty()).then(|| format!("{}: {}", heard(state), on.join("; ")))
            })
            .collect();
        if !groups.is_empty() {
            out += &format!(
                "Nets on the list last night, {}, {}\n",
                day.strftime("%A"),
                groups.join(". ")
            );
        }
        Some(out)
    }

    /// What was missed in the last two weeks, in a sentence or two: the
    /// model gets dates wrong, and barely heard isn't missed.
    fn missed(&mut self) -> String {
        let tz = self.tz.clone();
        let since = tz.now().timestamp().as_millisecond() - 14 * 86_400_000;
        let (mut no, mut little, mut off) = (Vec::new(), Vec::new(), Vec::new());
        for n in listed(self.net_list()) {
            let name = n["name"].as_str().unwrap_or("");
            for x in list(&n["sessions"]) {
                let ms = x["due_ms"].as_i64().unwrap_or(0);
                match x["heard"].as_str() {
                    _ if ms < since => {}
                    Some("no") => no.push((ms, name)),
                    Some("little") => little.push(name),
                    Some("off") => off.push(name),
                    _ => {}
                }
            }
        }
        let count = |names: &[&str]| {
            let by: Vec<String> = most(names.iter().copied(), names.len())
                .into_iter()
                .map(|(n, k)| format!("{n} {k} time{}", if k == 1 { "" } else { "s" }))
                .collect();
            by.join(", ")
        };
        no.sort_by_key(|(ms, _)| std::cmp::Reverse(*ms));
        let mut days: Vec<String> = no
            .iter()
            .take(4)
            .map(|(ms, n)| format!("{n} on {}", tz.at(*ms).strftime("%A %B %-d")))
            .collect();
        if no.len() > 4 {
            days.push(format!("and {} more", no.len() - 4));
        }
        let mut out = if days.is_empty() {
            "In the last two weeks no net on the list was missed.".into()
        } else {
            format!("Not heard in the last two weeks: {}.", days.join(", "))
        };
        if !little.is_empty() {
            out += &format!(" Barely heard: {}.", count(&little));
        }
        if !off.is_empty() {
            out += &format!(" The scanner was off for {}.", count(&off));
        }
        out
    }

    pub(super) fn net_history(&mut self, a: &Args) -> Found {
        let Some(name) = a.text("name") else {
            return Ok(json!({ "answer_with": self.missed() }));
        };
        let mut want = search_words(&name);
        want.retain(|w| w != "net" && w != "the");
        let tz = self.tz.clone();
        let time = |v: &Value| v.as_i64().map(|ms| tz.time(ms));
        let hits: Vec<Value> = self
            .net_list()
            .iter()
            .filter_map(|n| {
                let mhz: Vec<String> = list(&n["freqs"])
                    .iter()
                    .filter_map(Value::as_f64)
                    .map(|f| format!("{:.3}", f / 1e6))
                    .collect();
                let name = n["name"].as_str().unwrap_or("");
                let all = format!("{} {}", name.to_lowercase(), mhz.join(" "));
                if want.is_empty() || !want.iter().all(|w| all.contains(w)) {
                    return None;
                }
                let sessions: Vec<Value> = list(&n["sessions"])
                    .iter()
                    .take(8)
                    .map(|x| {
                        let state = x["heard"].as_str().unwrap_or("");
                        let some = matches!(state, "yes" | "little");
                        tidy(json!({
                            "due": time(&x["due_ms"]),
                            "result": heard(state),
                            "from": some.then(|| time(&x["start_ms"])),
                            "until": some.then(|| time(&x["end_ms"])),
                            "overs": some.then(|| x["overs"].clone()),
                        }))
                    })
                    .collect();
                Some(json!({
                    "name": name,
                    "mhz": mhz,
                    "on_now": n["on_now"],
                    "next": time(&n["next_ms"]),
                    "sessions": sessions,
                }))
            })
            .take(3)
            .collect();
        if hits.is_empty() {
            return say("no such net is on the scanner's list; try find_nets");
        }
        Ok(json!(hits))
    }

    pub(super) fn find_nets(&mut self, a: &Args) -> Found {
        let hz = self.find(a)?;
        let (since, until) = self.window(a, 24.0, 72.0)?;
        let mut q = vec![
            ("since", secs(since)),
            ("until", secs(until)),
            ("limit", LIST.to_string()),
        ];
        q.extend(hz.map(|f| ("freq", f.to_string())));
        q.extend(
            self.own_hz
                .filter(|_| hz.is_none())
                .map(|f| ("without", f.to_string())),
        );
        let v = self.api.get("nets/conversations", &q)?;
        let long = list(&v["items"]);
        // The likeliest are listened to, all at once so that there is one
        // wait.
        let samples: Vec<Vec<&Value>> = long.iter().map(sample).collect();
        let listen: Vec<&Value> = samples.iter().take(LOOK).flatten().copied().collect();
        let done = if listen.is_empty() {
            Texts::new()
        } else {
            self.transcribe(&listen, LOOK as f64 * LISTEN)?
        };
        let mut found = Vec::new();
        for (q, sample) in long.iter().zip(&samples) {
            if !list(&q["recs"]).is_empty() {
                found.push((
                    q["start_ms"].as_i64().unwrap_or(0),
                    self.judge(q, sample, &done)?,
                ));
            }
        }
        found.sort_by_key(|(ms, _)| *ms);
        let found: Vec<Value> = found.into_iter().map(|(_, x)| x).collect();
        let nets: Vec<String> = found
            .iter()
            .filter_map(|x| {
                let verdict = x["verdict"].as_str()?;
                let at = x["opened_about"].as_str().or(x["talk_from"].as_str())?;
                let name = x["name"].as_str().unwrap_or("a net");
                let sure = match verdict.starts_with("probably") {
                    true => " (probably)",
                    false => "",
                };
                verdict
                    .contains("a net,")
                    .then(|| format!("{name} on {} at {at}{sure}", x["mhz"][0]))
            })
            .collect();
        let more: Vec<Value> = long
            .iter()
            .filter(|q| list(&q["recs"]).is_empty())
            .take(6)
            .map(|q| self.outline(q))
            .collect();
        Ok(json!({
            "window": format!("{} to {}", self.tz.time(since), self.tz.time(until)),
            "nets": nets,
            "long_conversations": if found.is_empty() {
                json!("none long enough to be a net; the scanner hears only what it covers and \
                       receives")
            } else {
                json!(found)
            },
            "more_not_checked": more,
        }))
    }

    fn outline(&self, q: &Value) -> Value {
        let freqs: Vec<f64> = list(&q["freqs"])
            .iter()
            .filter_map(Value::as_f64)
            .take(4)
            .map(mhz)
            .collect();
        let time = |v: &Value| v.as_i64().map(|ms| self.tz.time(ms));
        tidy(json!({
            "mhz": freqs,
            "channel": list(&q["recs"]).iter().map(|r| &r["channel"]).find(|c| !c.is_null()),
            "talkgroup": q["talkgroup_name"],
            "talk_from": time(&q["start_ms"]),
            "talk_until": time(&q["end_ms"]),
            "overs": q["overs"],
            "talk_time": duration(q["talk_secs"].as_f64().unwrap_or(0.0)),
        }))
    }

    /// The net on the page that a conversation on `freqs` (Hz) would be.
    fn scheduled(&mut self, freqs: &[Value], opened: i64) -> Option<String> {
        let t = self.tz.at(opened);
        let day = t.weekday().to_monday_zero_offset() as usize;
        let tz = self.tz.clone();
        known(self.net_list())
            .iter()
            .find(|n| {
                let near = |f: &Value| {
                    let f = f.as_f64().unwrap_or(0.0);
                    n.freqs.iter().any(|m| (f - m).abs() < 2600.0)
                };
                let due = tz.ms(t.date(), (n.at / 60) as i8, (n.at % 60) as i8);
                n.on(day)
                    && freqs.iter().any(near)
                    && due.is_some_and(|due| (opened - due).abs() <= NEAR_MS)
            })
            .map(|n| n.name.to_string())
    }

    fn judge(&mut self, q: &Value, sample: &[&Value], done: &Texts) -> Found {
        let recs: Vec<&Value> = list(&q["recs"]).iter().collect();
        // Whatever else has been transcribed already counts too.
        let mut all = self.transcripts(&recs)?;
        all.extend(done.iter().map(|(k, v)| (*k, v.clone())));
        let heard = texts(&recs, &all);
        let opened = texts(sample, &all);
        let join = |x: &[(&Value, &str)]| x.iter().map(|(_, t)| *t).collect::<Vec<_>>().join(" ");
        let (text, opening) = (join(&heard), join(&opened));
        let signs = signs(&text);
        let is_known = opened.len() * 2 >= sample.len().max(1);
        let radios: BTreeSet<String> = recs
            .iter()
            .filter_map(|r| {
                [&r["src_id"], &r["ysf"]["src"], &r["dstar"]["my"]]
                    .into_iter()
                    .find(|v| !v.is_null())
            })
            .map(Value::to_string)
            .collect();
        let opens = q["opens_ms"].as_i64().unwrap_or(0);
        let on_time = q["on_time"] == true;
        let sure = (signs.len() >= 2 && signs.iter().any(|s| !VAGUE.contains(s)))
            || SIGNS
                .iter()
                .any(|(n, r)| *n == OPENS && r.is_match(&opening));
        let listed = self.scheduled(list(&q["freqs"]), opens);
        let before: Option<Vec<String>> =
            (on_time && signs.is_empty() && listed.is_none()).then(|| {
                list(&q["earlier_ms"])
                    .iter()
                    .filter_map(Value::as_i64)
                    .map(|ms| self.tz.at(ms).strftime("%a %b %-d").to_string())
                    .collect()
            });
        let often = before.as_ref().is_some_and(|b| !b.is_empty());
        let verdict = if listed.is_some() {
            "a net, on the operator's list for this time"
        } else if sure {
            "a net, going by what was said"
        } else if !signs.is_empty() || (on_time && (radios.len() >= 8 || often)) {
            "probably a net, but not certain"
        } else if !is_known {
            "can't tell: too little of it is transcribed"
        } else {
            "no sign of a net in what was transcribed"
        };
        // Its opening names it best, on any of its frequencies; later talk
        // may be about other nets.
        let until = opens + 600_000;
        let mut said: Vec<String> = heard
            .iter()
            .filter(|(r, _)| start_ns(r) / 1_000_000 < until)
            .map(|(_, t)| t.to_string())
            .collect();
        if listed.is_none() {
            let copies: Vec<i64> = list(&q["opening_copies"])
                .iter()
                .filter_map(Value::as_i64)
                .collect();
            let also = self.transcripts_of(&copies)?;
            said.extend(
                copies
                    .iter()
                    .filter_map(|i| Some(also.get(i)?["text"].as_str()?.to_string())),
            );
        }
        let names = most(said.iter().flat_map(|t| net_names(t)), 3);
        let mut names = names.into_iter().map(|(n, _)| n.to_string());
        let name = listed.or_else(|| names.next());
        let others: Vec<String> = names.collect();
        let calls: Vec<String> = find_calls(&text).into_iter().take(12).collect();
        let mut out = self.outline(q);
        let more = tidy(json!({
            "verdict": verdict,
            "name": name,
            "other_names_heard": (!others.is_empty()).then_some(others),
            "net_talk_heard": signs,
            "opened_about": on_time.then(|| self.tz.time(half_hour(opens))),
            "also_busy_at_this_time_on": before,
            "different_radios": (!radios.is_empty()).then_some(radios.len()),
            "call_signs": calls,
            "transcribed": format!("{} of {} overs", heard.len(), q["overs"]),
            "opening_words": opening.chars().take(500).collect::<String>(),
        }));
        if let (Some(o), Value::Object(m)) = (out.as_object_mut(), more) {
            o.extend(m);
        }
        Ok(out)
    }
}

fn heard(state: &str) -> &str {
    match state {
        "yes" => "heard",
        "little" => "barely heard",
        "no" => "not heard",
        "off" => "unknown, the scanner was off",
        s => s,
    }
}

/// The half hour nearest a net's opening.
fn half_hour(ms: i64) -> i64 {
    let half = 30 * 60_000;
    (ms + half / 2).div_euclid(half) * half
}

/// The overs of a conversation to listen to.
fn sample(q: &Value) -> Vec<&Value> {
    let recs: Vec<&Value> = list(&q["recs"]).iter().collect();
    let mut secs = 0.0;
    let opens = q["opens_ms"].as_i64().unwrap_or(0);
    let mut out = Vec::new();
    for r in overs(&recs, opens, i64::MAX) {
        if !out.is_empty() && secs + audio_secs(r) > LISTEN {
            break;
        }
        secs += audio_secs(r);
        out.push(r);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_a_net_opens_and_what_it_is_called() {
        for (text, net) in [
            ("I'm opening the 529 Technical Discussion Net.", true),
            ("Welcome to the Happy Hour Net, every weekday.", true),
            ("I have to run the net later.", false),
        ] {
            assert_eq!(signs(text).contains(&OPENS), net, "{text}");
        }
        assert_eq!(
            net_names("Welcome to the County ACS net. This is W7DG, Net control. The Net."),
            ["County ACS net"]
        );
        assert_eq!(clock(0), "12:00 AM");
        assert_eq!(clock(20 * 60 + 5), "8:05 PM");
    }
}
