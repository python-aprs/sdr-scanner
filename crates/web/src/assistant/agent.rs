//! The conversation. The chat model decides what to look up and what to
//! say, but isn't trusted with the node: it can only propose a command. The
//! program words the question, takes the one-time code from the next over
//! itself, and decides as for a code that was keyed
//! ([`commands::authorize`]).

use super::lookup::{Args, Found, Lookup, Trouble, number, say, string, tool};
use super::memory::{Conversation, Memory, Said};
use super::speech::Voice;
use super::text::{
    Local, any_case, digit_runs, duration, find_calls, hide_codes, is_call, only_a_code, oversteps,
};
use crate::auth::AuthStore;
use crate::mistral::{self, Failure};
use crate::node::commands::{self, Command, Does, Doing};
use crate::node::file::NodeFile;
use crate::otp::Clock;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

const SILENT: &str = "SILENT";
const PROMPT: &str = include_str!("prompt.txt");
/// How long a command waits for its code.
const PENDING: Duration = Duration::from_secs(120);
/// Times the chat model may look something up before it answers.
const ROUNDS: usize = 5;
/// Turns the chat model sees again, and those of them with what was looked
/// up.
const TURNS: usize = 12;
const WHOLE_TURNS: usize = 3;

const NOT_YOURS: &str = "
You just tried to ask for a one-time code, or to say what came of one. Only the program does that. \
If they want something done on the node, call do_action now. If they want you off, call sign_off. \
Otherwise answer without mentioning codes.
";

/// What the assistant works with, the same for every session.
#[derive(Clone)]
pub struct Setup {
    pub node: NodeFile,
    pub auth: Option<Arc<AuthStore>>,
    pub memory: Arc<Memory>,
    pub notes: Option<PathBuf>,
}

/// A command waiting for its code.
struct Pending {
    command: Command,
    arg: String,
    until: Instant,
}

/// What to say to an over, and do after that.
#[derive(Debug, Default, PartialEq)]
pub struct Reply {
    /// Empty for nothing.
    pub text: String,
    /// The session ends once it is said.
    pub leaving: bool,
    /// Repeat the overs that follow.
    pub echo: bool,
}

pub struct Agent {
    setup: Setup,
    pub lookup: Lookup,
    voice: Arc<Voice>,
    tz: Local,
    /// Each a list of chat messages; the last may lack an answer.
    turns: Vec<Vec<Value>>,
    /// Call signs, and when each was last heard.
    calls: Vec<(String, Instant)>,
    said: Vec<Said>,
    conversation: Option<i64>,
    pending: Option<Pending>,
    /// What `do_action` or `sign_off` has to say this turn.
    proposed: Option<String>,
    leaving: bool,
}

fn answered(turn: &[Value]) -> bool {
    turn.last().is_some_and(|m| m["role"] == "assistant")
}

fn spoken(who: &str, content: &str) -> Value {
    json!({ "role": who, "content": content })
}

/// The minimum an answer takes.
fn alnum(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).collect()
}

/// Whether a command's number is another node's.
fn is_link(c: &Command) -> bool {
    c.takes_arg() && c.rpt.as_ref().is_some_and(|r| r.starts_with("ilink,"))
}

impl Agent {
    pub fn new(setup: Setup, lookup: Lookup) -> Agent {
        let mut a = Agent {
            voice: lookup.voice.clone(),
            tz: lookup.tz.clone(),
            setup,
            lookup,
            turns: Vec::new(),
            calls: Vec::new(),
            said: Vec::new(),
            conversation: None,
            pending: None,
            proposed: None,
            leaving: false,
        };
        match a.setup.memory.last(&a.setup.node.number) {
            Ok(Some(c)) => a.resume(c),
            Ok(None) => {}
            Err(e) => eprintln!("assistant: memory: {e}"),
        }
        let (memory, voice, tz) = (a.setup.memory.clone(), a.voice.clone(), a.tz.clone());
        let (but, station) = (a.conversation, a.setup.node.callsign.clone());
        std::thread::spawn(move || {
            memory.sum_up(but, &voice.mistral, &voice.models.chat_model, &station, &tz);
        });
        a
    }

    /// Carry on a conversation from a short while ago.
    fn resume(&mut self, c: Conversation) {
        let ago = (self.tz.now().timestamp().as_millisecond() - c.end_ms).max(0) as u64;
        let then = Instant::now()
            .checked_sub(Duration::from_millis(ago))
            .unwrap_or_else(Instant::now);
        self.calls = c.calls.into_iter().map(|c| (c, then)).collect();
        for (ms, who, text) in &c.said {
            let open = self.turns.last_mut().filter(|t| !answered(t));
            let line = format!("[{}] {text}", self.tz.time(*ms));
            match (open, who.as_str()) {
                (Some(t), "you") => t.push(spoken("assistant", text)),
                (None, "you") => {}
                (Some(t), _) => {
                    let so_far = t[0]["content"].as_str().unwrap_or("");
                    t[0]["content"] = format!("{so_far}\n{line}").into();
                }
                (None, _) => self.turns.push(vec![spoken("user", &line)]),
            }
        }
        if let Some(t) = self.turns.last_mut().filter(|t| !answered(t)) {
            t.push(spoken("assistant", SILENT));
        }
        self.conversation = Some(c.id);
        self.said = c.said;
    }

    pub fn remember(&mut self, who: &str, text: &str) {
        let now = self.tz.now().timestamp().as_millisecond();
        self.said.push((now, who.into(), hide_codes(text)));
        let calls: Vec<&str> = self.calls.iter().map(|(c, _)| c.as_str()).collect();
        let node = &self.setup.node.number;
        let saved = self
            .setup
            .memory
            .save(self.conversation, node, &self.said, &calls);
        match saved {
            Ok(id) => self.conversation = Some(id),
            Err(e) => eprintln!("assistant: not remembered: {e}"),
        }
    }

    fn heard(&mut self, call: String) {
        self.calls.retain(|(c, _)| *c != call);
        self.calls.push((call, Instant::now()));
    }

    // ---- turns ----

    /// What to say to an over.
    pub fn answer(&mut self, text: &str) -> Result<Reply, Failure> {
        self.leaving = false;
        let mut echo = false;
        let done = match self.authorize(text) {
            Some((said, e)) => {
                echo = e;
                Some(said)
            }
            None if only_a_code(text) => {
                Some("Nothing is waiting for a code. Tell me what to do first.".into())
            }
            None => None,
        };
        let text = match done {
            Some(said) => {
                // Handled without the model, so that it knows about it.
                self.hear("(a one-time code, or a cancellation)");
                let note = if said.is_empty() { "Done." } else { &said };
                self.reply_with(spoken("assistant", note));
                said
            }
            None => {
                self.hear(text);
                self.think()?
            }
        };
        Ok(Reply {
            text,
            leaving: self.leaving,
            echo,
        })
    }

    /// The answer to an over that was cut off, if there is one.
    pub fn again(&mut self) -> Result<Option<Reply>, Failure> {
        if self.turns.last().is_none_or(|t| answered(t)) {
            return Ok(None);
        }
        self.leaving = false;
        Ok(Some(Reply {
            text: self.think()?,
            leaving: self.leaving,
            echo: false,
        }))
    }

    /// The answer wasn't said, as they went on talking: answer both overs
    /// together. A command already asked about stays pending.
    pub fn unsaid(&mut self) {
        if self.pending.is_none()
            && let Some(t) = self.turns.last_mut()
        {
            t.truncate(1);
        }
    }

    fn reply_with(&mut self, message: Value) {
        if let Some(t) = self.turns.last_mut() {
            t.push(message);
        }
    }

    /// Add an over to the conversation; one that wasn't answered yet and
    /// this one make a single turn.
    fn hear(&mut self, text: &str) {
        let calls = find_calls(text);
        let who = if calls.is_empty() {
            "none".into()
        } else {
            calls.join(", ")
        };
        for c in calls {
            self.heard(c);
        }
        let mut said = String::new();
        if self.turns.last().is_some_and(|t| !answered(t))
            && let Some(t) = self.turns.pop()
        {
            said = format!("{}\n", t[0]["content"].as_str().unwrap_or(""));
        }
        let now = self.tz.now().strftime("%H:%M").to_string();
        said += &format!("[{now}, call signs heard: {who}] {}", hide_codes(text));
        self.turns.push(vec![spoken("user", &said)]);
        self.remember("them", text);
    }

    /// Older turns without what was looked up.
    fn history(&self) -> impl Iterator<Item = &Value> {
        let turns = &self.turns[self.turns.len().saturating_sub(TURNS)..];
        let whole = turns.len().saturating_sub(WHOLE_TURNS);
        turns.iter().enumerate().flat_map(move |(i, t)| {
            t.iter()
                .filter(move |m| i >= whole || (m["role"] != "tool" && m["tool_calls"].is_null()))
        })
    }

    /// The answer to the last turn, "" for none.
    fn think(&mut self) -> Result<String, Failure> {
        self.proposed = None;
        let mut tools = Lookup::tools();
        tools.extend(self.tools());
        let mut reminder = "";
        let mut content = String::new();
        for left in (0..ROUNDS).rev() {
            if self.voice.off() {
                return Ok(String::new());
            }
            let system = self.system(reminder);
            let mut messages = vec![spoken("system", &system)];
            messages.extend(self.history().cloned());
            let m = self.voice.mistral.chat(&json!({
                "model": self.voice.models.chat_model,
                "messages": messages,
                "temperature": 0.2,
                "max_tokens": 400,
                "tools": tools,
                "tool_choice": if left > 0 { "auto" } else { "none" },
            }))?;
            content = mistral::content(&m);
            let calls = super::lookup::list(&m["tool_calls"]);
            if calls.is_empty() || left == 0 {
                if oversteps(&content, self.pending.is_some()) {
                    eprintln!("assistant: not said: {}", hide_codes(&content));
                    content =
                        "Tell me again what to do on the node, then I'll ask for a code.".into();
                    if left > 0 && reminder.is_empty() {
                        reminder = NOT_YOURS;
                        continue;
                    }
                }
                break;
            }
            self.reply_with(
                json!({ "role": "assistant", "content": content, "tool_calls": calls }),
            );
            for c in calls {
                let name = c["function"]["name"].as_str().unwrap_or("");
                let result = self.call(name, &c["function"]["arguments"]);
                self.reply_with(json!({
                    "role": "tool",
                    "name": name,
                    "tool_call_id": c["id"],
                    "content": result.to_string(),
                }));
            }
            // Said in our words, not the model's.
            if let Some(p) = self.proposed.take() {
                content = p;
                break;
            }
        }
        let content = match content.trim() {
            "" => SILENT,
            c => c,
        }
        .to_string();
        self.reply_with(spoken("assistant", &content));
        Ok(if alnum(&content) == SILENT {
            String::new()
        } else {
            content
        })
    }

    // ---- tools ----

    fn tools(&self) -> Vec<Value> {
        let ids: Vec<&str> = self.offered().map(|c| c.id.as_str()).collect();
        let what: Vec<String> = self
            .offered()
            .map(|c| format!("{}: {}", c.id, c.label))
            .collect();
        let mut t = vec![
            tool(
                "recall_conversation",
                "Your own earlier conversations, word for word: the latest one that matches, \
                 and summaries of others. Without arguments, the latest.",
                json!({
                    "callsign": string("Only with this call sign"),
                    "about": string("Only ones with this word or phrase in them"),
                    "conversation": number("A conversation by its number"),
                }),
                &[],
            ),
            tool(
                "caller_is",
                "Note who you are talking to, when their call sign isn't among those heard. \
                 Returns what you remember of them.",
                json!({ "callsign": string("Their call sign, such as W7ABC") }),
                &["callsign"],
            ),
            tool(
                "sign_off",
                &format!(
                    "Turn yourself off and end this session, when they tell you to turn off, \
                     sign off, disconnect or unlink yourself (you are node {}). Needs no code. \
                     Not for a mere goodbye.",
                    self.voice.models.node
                ),
                json!({}),
                &[],
            ),
        ];
        if !ids.is_empty() {
            t.push(tool(
                "do_action",
                &format!(
                    "Propose an action on the node. The user is then asked for a one-time code, \
                     which authorizes it. {}.",
                    what.join("; ")
                ),
                json!({
                    "action": { "type": "string", "enum": ids },
                    "number": string("The number it takes, such as a node number"),
                }),
                &["action"],
            ));
        }
        t
    }

    /// The node's commands that can be asked for here. Not the dialplan's,
    /// which need a call to hand over to.
    fn offered(&self) -> impl Iterator<Item = &Command> {
        self.setup
            .node
            .commands()
            .filter(|c| c.runs() && !matches!(c.assistant, Some(Does::On | Does::Off)))
    }

    pub(super) fn call(&mut self, name: &str, arguments: &Value) -> Value {
        let args = match arguments {
            Value::String(s) if s.trim().is_empty() => Some(Map::new()),
            Value::String(s) => serde_json::from_str(s).ok(),
            Value::Object(m) => Some(m.clone()),
            _ => Some(Map::new()),
        };
        let shown = Value::Object(args.clone().unwrap_or_default());
        eprintln!("assistant: {name} {}", hide_codes(&shown.to_string()));
        let found = match args {
            None => say("the arguments aren't a JSON object"),
            Some(m) => {
                let a = Args(&m);
                match name {
                    "recall_conversation" => self.recall_conversation(&a),
                    "caller_is" => self.caller_is(&a),
                    "sign_off" => Ok(self.sign_off()),
                    "do_action" => self.do_action(&a),
                    _ => self
                        .lookup
                        .call(name, &a)
                        .unwrap_or_else(|| say("no such tool")),
                }
            }
        };
        let why = match found {
            Ok(v) => return v,
            Err(Trouble::Say(e)) => e,
            Err(Trouble::Failed(e)) => {
                eprintln!("assistant: {e}");
                "The lookup failed. You know nothing about this; say so.".into()
            }
            Err(Trouble::Forbidden(e)) => {
                eprintln!("assistant: {e}");
                "The operator hasn't let the assistant see that. You know nothing about this; \
                 say so."
                    .into()
            }
        };
        json!({ "error": why })
    }

    fn remembers<T>(r: rusqlite::Result<T>) -> Found<T> {
        r.map_err(|e| Trouble::Failed(format!("memory: {e}")))
    }

    fn recall_conversation(&self, a: &Args) -> Found {
        let memory = &self.setup.memory;
        let rows = if let Some(id) = a.num("conversation") {
            Vec::from_iter(Self::remembers(memory.get(id as i64))?)
        } else {
            let call = a.text("callsign").map(|c| alnum(&c).to_uppercase());
            let about = a.text("about");
            let find = |but| memory.find(call.as_deref(), about.as_deref(), but, 5);
            let others = Self::remembers(find(self.conversation))?;
            if others.is_empty() {
                Self::remembers(find(None))?
            } else {
                others
            }
        };
        let Some((first, others)) = rows.split_first() else {
            return Ok(json!({ "found": 0 }));
        };
        let others: Vec<Value> = others
            .iter()
            .map(|c| {
                json!({
                    "conversation": c.id,
                    "when": self.tz.time(c.end_ms),
                    "with": c.calls,
                    "summary": c.summary.as_deref().unwrap_or("not summed up yet"),
                })
            })
            .collect();
        Ok(json!({
            "conversation": first.id,
            "words": first.words(&self.tz),
            "others": others,
        }))
    }

    fn caller_is(&mut self, a: &Args) -> Found {
        let call = alnum(&a.text("callsign").unwrap_or_default()).to_uppercase();
        if !is_call(&call) {
            return say("not a call sign; ask them to say it phonetically");
        }
        self.heard(call.clone());
        let about = self.setup.memory.about(&call, self.conversation, &self.tz);
        Ok(json!({ "remembered": Self::remembers(about)? }))
    }

    fn sign_off(&mut self) -> Value {
        self.pending = None;
        self.leaving = true;
        self.proposed = Some("Voice assistant off.".into());
        json!({ "signing_off": true })
    }

    fn do_action(&mut self, a: &Args) -> Found {
        let id = a.text("action").unwrap_or_default();
        let Some(c) = self.offered().find(|c| c.id == id).cloned() else {
            return say("no such action");
        };
        let given = a.text("number").or(a.text("node")).unwrap_or_default();
        let mut arg = String::new();
        if c.takes_arg() {
            arg = given.chars().filter(char::is_ascii_digit).collect();
            if is_link(&c) {
                if !(4..=7).contains(&arg.len()) {
                    return say("needs a node number of 4 to 7 digits; ask for it");
                }
                if arg == self.voice.models.node {
                    if c.id == "unlink" {
                        return Ok(self.sign_off());
                    }
                    return say("that is you, already linked");
                }
                if arg == self.setup.node.number || self.lookup.private.contains(&arg) {
                    return say("that is this node itself. To end this session, call sign_off");
                }
            }
        }
        if self.setup.node.doing(&c, &arg).is_none() {
            return say(format!(
                "needs a number: {}; ask for it",
                c.arg.as_deref().unwrap_or("")
            ));
        }
        let asked = format!("{}? Read me a one-time code to confirm.", c.said(&arg));
        self.pending = Some(Pending {
            command: c,
            arg,
            until: Instant::now() + PENDING,
        });
        self.proposed = Some(asked.clone());
        Ok(json!({ "asked_the_user": asked }))
    }

    /// If a command waits for its code and this over has one, run it. What
    /// to say ("" for nothing) and whether to start echoing, or `None` if it
    /// wasn't about that.
    fn authorize(&mut self, text: &str) -> Option<(String, bool)> {
        static CANCEL: LazyLock<Regex> =
            LazyLock::new(|| any_case(r"\b(?:cancel|never ?mind|negative|disregard)\b"));
        static NODE: LazyLock<Regex> = LazyLock::new(|| any_case(r"\b(?:node|link)\b"));
        static CODE: LazyLock<Regex> = LazyLock::new(|| any_case(r"\bcode\b"));
        // One that waited too long is no longer asked for, nor told of.
        let mut p = self.pending.take().filter(|p| p.until > Instant::now())?;
        if CANCEL.is_match(text) {
            return Some(("Cancelled.".into(), false));
        }
        // A node number: they're asking for something else.
        if NODE
            .find_iter(text)
            .last()
            .is_some_and(|m| !CODE.is_match(&text[m.end()..]))
        {
            self.pending = Some(p);
            return None;
        }
        let runs = digit_runs(text);
        let codes: Vec<&String> = runs.iter().filter(|r| r.len() == 6).collect();
        let [code] = codes[..] else {
            self.pending = Some(p);
            return runs.iter().any(|r| r.len() >= 3).then(|| {
                let again = "I didn't get six digits. Read me the code again, one digit at a time.";
                (again.into(), false)
            });
        };
        let (word, doing) = self.check(&p, code);
        eprintln!("assistant: {} {}: {word}", p.command.id, p.arg);
        let said = match word.as_str() {
            "ok" => {
                let mut echo = false;
                match doing {
                    Some(Doing::Program(argv)) => {
                        if let Err(e) = commands::start(&argv) {
                            eprintln!("assistant: {e}");
                            return Some(("The node didn't take it.".into(), false));
                        }
                    }
                    Some(Doing::Assistant(_)) => echo = true,
                    None => {}
                }
                let said = match () {
                    _ if echo => {
                        "Echo mode on. I'll repeat each over. Say stop echo to end it.".into()
                    }
                    // It is heard for itself, so keep quiet.
                    _ if p.command.heard => String::new(),
                    _ => format!("Accepted. {}.", p.command.said(&p.arg)),
                };
                return Some((said, echo));
            }
            "bad" => "Code not accepted. Read me a new one to try again.",
            "clock" => "Code not accepted. The clock is not set, so use a backup code.",
            "locked" => "Too many wrong codes. Codes are locked for now.",
            "denied" => "That code doesn't allow this.",
            _ => "The code check failed.",
        };
        if matches!(word.as_str(), "bad" | "clock") {
            p.until = Instant::now() + PENDING;
            self.pending = Some(p);
        }
        Some((said.into(), false))
    }

    fn check(&self, p: &Pending, code: &str) -> (String, Option<Doing>) {
        let failed = |e: &dyn std::fmt::Display| {
            eprintln!("assistant: checking a code: {e}");
            ("error".to_string(), None)
        };
        let Some(auth) = &self.setup.auth else {
            return failed(&"there are no accounts");
        };
        let via = "spoken to the assistant";
        commands::authorize(
            auth,
            &self.setup.node,
            &p.command,
            &p.arg,
            code,
            &Clock::read(),
            via,
        )
        .unwrap_or_else(|e| failed(&e))
    }

    // ---- what the model is told ----

    fn system(&mut self, reminder: &str) -> String {
        let node = &self.setup.node;
        let mhz = node.frequency_mhz.map(|f| format!(", {f} MHz,"));
        let keyed: String = node
            .commands()
            .filter(|c| c.dialplan.is_some())
            .filter_map(|c| {
                let keys = c.dtmf.as_ref()?.trim_end_matches(['N', 'X']);
                let arg = c
                    .arg
                    .as_ref()
                    .map(|a| format!(" and the {}", a.to_lowercase()));
                Some(format!(
                    " For {} they key star 8 8, the code, {keys}{}.",
                    c.label.to_lowercase(),
                    arg.unwrap_or_default()
                ))
            })
            .collect();
        let mut extra = String::new();
        let notes = self.setup.notes.as_ref();
        if let Some(n) = notes.and_then(|p| std::fs::read_to_string(p).ok()) {
            extra += &format!("\nAbout this station, from its operator:\n{}\n", n.trim());
        }
        let (station, number) = (node.callsign.clone(), node.number.clone());
        if let Some(s) = self.lookup.schedule() {
            extra += &format!("\nThe operator's list of nets, by day:\n{s}");
        }
        let mut text = PROMPT
            .replace("{station}", &station)
            .replace("{node}", &number)
            .replace("{silent}", SILENT)
            .replace("{mhz}", mhz.as_deref().unwrap_or(""))
            .replace("{keyed}", &keyed)
            .replace("{notes}", &extra);
        text += &format!(
            "\nNow: {} local time.\n",
            self.tz.now().strftime("%A %Y-%m-%d %H:%M")
        );
        let ids: Vec<String> = self
            .calls
            .iter()
            .map(|(c, t)| format!("{c} {} ago", duration(t.elapsed().as_secs_f64())))
            .collect();
        text += &format!(
            "Call signs heard in this conversation: {}.\n",
            if ids.is_empty() {
                "none yet".into()
            } else {
                ids.join(", ")
            }
        );
        let memory = &self.setup.memory;
        for (c, _) in &self.calls[self.calls.len().saturating_sub(4)..] {
            if let Ok(about) = memory.about(c, self.conversation, &self.tz) {
                text += &format!("{about}\n");
            }
        }
        let past = memory
            .find(None, None, self.conversation, 6)
            .unwrap_or_default();
        if !past.is_empty() {
            text += "Your latest other conversations:\n";
        }
        for c in past {
            let who = if c.calls.is_empty() {
                "no call sign".into()
            } else {
                c.calls.join(", ")
            };
            let summary = c.summary.as_deref().unwrap_or("?");
            text += &format!("- {}, {}, {who}: {summary}\n", c.id, self.tz.time(c.end_ms));
        }
        if let Ok(links) = self.lookup.linked() {
            let links = if links.is_empty() {
                "none".into()
            } else {
                links.join(", ")
            };
            text += &format!(
                "Nodes linked now: {links}. (Who was linked earlier or recently: call \
                 node_status.)\n"
            );
        }
        text += &match self.lookup.covers() {
            Ok(None) => "There is no scanner here, only this node: only its own channel is \
                         recorded.\n"
                .into(),
            Ok(Some((low, high))) => {
                format!("The scanner is running and covers {low} to {high} MHz, nothing else.\n")
            }
            Err(_) => "The scanner isn't answering.\n".into(),
        };
        if let Some(p) = &self.pending {
            text += &format!(
                "Waiting for a one-time code to: {}.\n",
                p.command.said(&p.arg)
            );
        }
        let lately = |(_, t): &(String, Instant)| t.elapsed() < Duration::from_secs(600);
        if !self.calls.iter().any(lately) {
            text +=
                "Nobody has given a call sign lately. If you answer, end by asking for theirs.\n";
        }
        text + reminder
    }
}

#[cfg(test)]
impl Agent {
    pub fn known_calls(&self) -> Vec<&str> {
        self.calls.iter().map(|(c, _)| c.as_str()).collect()
    }
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }
    pub fn expire(&mut self) {
        if let Some(p) = &mut self.pending {
            p.until = Instant::now() - Duration::from_secs(1);
        }
    }
    pub fn conversation(&self) -> Option<i64> {
        self.conversation
    }
    pub fn said(&self) -> String {
        format!("{:?}", self.said)
    }
}
