//! The voice assistant: people on the air ask it what the scanner heard and
//! what the node is doing, and it can have the node do things for someone
//! with a one-time code.
//!
//! It is a private node's USRP channel ([`usrp`]), linked to the radio node
//! while it is on. Radio is half duplex and says when someone unkeys, so a
//! turn is one over: transcribe it, ask the chat model, which can call the
//! tools in [`lookup`] and [`nets`], and speak the answer ([`speech`]).
//! Between overs nothing is sent to Mistral.
//!
//! It sees what the group `assistant` may see, by the web API's own checks,
//! and tells it to anyone who can key the node. [`agent`] has what it may do.

mod agent;
mod lookup;
mod memory;
mod nets;
mod speech;
#[cfg(test)]
mod tests;
mod text;
mod usrp;

use crate::accounts;
use crate::mistral::{Failure, Mistral};
use crate::node::commands::{self, Does};
use crate::node::file::{AssistantFile, NodeFile};
use crate::node::monitor::NodeMonitor;
use crate::{AppState, router};
use agent::{Agent, Setup};
use lookup::{Api, Lookup};
use memory::Memory;
use regex::Regex;
use speech::Voice;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use text::{Local, any_case, hide_codes};
use usrp::{Link, RATE};

/// Shorter is a kerchunk or a courtesy tone.
const MIN_OVER: f64 = 0.6;
/// Of 32767; quieter is an open carrier.
const MIN_PEAK: u16 = 300;
/// A session has an end even if someone keeps it busy.
const LONGEST: Duration = Duration::from_secs(3600);
const ECHO_OVERS: usize = 10;
const ECHO_IDLE: Duration = Duration::from_secs(300);
/// Typed questions are one conversation until this long after the last.
const ASK_IDLE: Duration = Duration::from_secs(600);
/// While the link to the radio node is being made.
const LINKING: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 3 });

/// A node's assistant.
pub struct Assistant {
    node: NodeFile,
    file: AssistantFile,
    mistral: Mistral,
    memory: Arc<Memory>,
    monitor: Option<Arc<NodeMonitor>>,
    scanner: OnceLock<Scanner>,
    session: Mutex<Option<Arc<Session>>>,
    asked: Mutex<Option<(Agent, Instant)>>,
}

/// What it asks.
struct Scanner {
    api: Api,
    state: AppState,
}

/// How a session under way is told things.
struct Session {
    link: Arc<Link>,
    off: AtomicBool,
    echo: AtomicBool,
    over: AtomicBool,
}

impl Session {
    /// End it. What it is saying or about to say isn't said.
    fn turn_off(&self) {
        // Not again: it may be saying that it is off.
        if !self.off.load(Ordering::Relaxed) {
            self.link.silence();
            self.off.store(true, Ordering::Relaxed);
        }
    }
}

impl Assistant {
    /// `None` without a Mistral key.
    pub fn new(
        node: &NodeFile,
        file: &AssistantFile,
        monitor: Option<Arc<NodeMonitor>>,
        out: &Path,
    ) -> Option<Arc<Assistant>> {
        let mistral = Mistral {
            // Someone is waiting on the air.
            timeout: Duration::from_secs(30),
            ..Mistral::from_env(out)?
        };
        let path = out.join(memory::FILE);
        let memory = Memory::open(&path).unwrap_or_else(|e| {
            eprintln!("assistant: no lasting memory: {}: {e}", path.display());
            Memory::in_memory()
        });
        Some(Arc::new(Assistant {
            node: node.clone(),
            file: file.clone(),
            mistral,
            memory: Arc::new(memory),
            monitor,
            scanner: OnceLock::new(),
            session: Mutex::new(None),
            asked: Mutex::new(None),
        }))
    }

    /// Give it the scanner to ask.
    pub fn connect(self: &Arc<Self>, state: &AppState, rt: tokio::runtime::Handle) {
        let state = AppState {
            acting: Some(accounts::ASSISTANT),
            // Nothing leaves this machine.
            egress: None,
            ..state.clone()
        };
        let api = Api {
            app: router(state.clone()),
            rt,
        };
        let _ = self.scanner.set(Scanner { api, state });
        let me = self.clone();
        std::thread::spawn(move || me.unlink_leftover());
    }

    /// If the last run ended without unlinking.
    fn unlink_leftover(&self) {
        let Some(m) = &self.monitor else { return };
        for _ in 0..60 {
            std::thread::sleep(Duration::from_secs(1));
            if m.now().links.iter().any(|l| l.node == self.file.node) {
                let session = self.session();
                if session.is_none() {
                    self.link(false);
                }
                return;
            }
        }
    }

    fn session(&self) -> MutexGuard<'_, Option<Arc<Session>>> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Link the assistant's node to the radio node, or unlink it.
    fn link(&self, on: bool) {
        let cmd = format!(
            "rpt cmd {} ilink {} {}",
            self.node.number,
            if on { 3 } else { 1 },
            self.file.node
        );
        let argv = self
            .node
            .as_user([commands::ASTERISK, "-rx", &cmd].map(String::from));
        if let Err(e) = commands::start(&argv) {
            eprintln!("assistant: {e}");
        }
    }

    pub fn does(self: &Arc<Self>, what: Does) -> Result<(), String> {
        let mut session = self.session();
        if let Some(s) = &*session {
            match what {
                Does::On => {}
                Does::Off => s.turn_off(),
                Does::Echo => s.echo.store(true, Ordering::Relaxed),
            }
            return Ok(());
        }
        if what == Does::Off {
            return Ok(());
        }
        if let Some(unit) = &self.file.not_while
            && std::process::Command::new("systemctl")
                .args(["-q", "is-active", unit])
                .status()
                .is_ok_and(|s| s.success())
        {
            return Err(format!("not while {unit} is running"));
        }
        let scanner = self.scanner.get().ok_or("the scanner is starting")?;
        let (link, overs) = Link::open(&self.file.listen, &self.file.send)
            .map_err(|e| format!("{}: {e}", self.file.listen))?;
        let s = Arc::new(Session {
            link: link.clone(),
            off: AtomicBool::new(false),
            echo: AtomicBool::new(what == Does::Echo),
            over: AtomicBool::new(false),
        });
        *session = Some(s.clone());
        drop(session);
        let me = self.clone();
        let api = scanner.api.clone();
        std::thread::Builder::new()
            .name("assistant".into())
            .spawn(move || {
                me.link(true);
                let agent = me.agent(api, Some(link.clone()), me.memory.clone());
                // However it ends, unlink.
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    me.run(agent, &link, &overs, &s)
                }));
                if ran.is_err() {
                    eprintln!("assistant: the session broke off");
                }
                link.close();
                me.link(false);
                *me.session() = None;
                s.over.store(true, Ordering::Relaxed);
            })
            .map_err(|e| {
                *self.session() = None;
                e.to_string()
            })?;
        Ok(())
    }

    /// End a session, for when the scanner stops.
    pub fn stop(self: &Arc<Self>) {
        let Some(s) = self.session().clone() else {
            return;
        };
        s.turn_off();
        let end = Instant::now() + Duration::from_secs(15);
        while !s.over.load(Ordering::Relaxed) {
            if Instant::now() > end {
                self.link(false);
                // Asterisk takes a moment to hear of it.
                std::thread::sleep(Duration::from_millis(500));
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Answer typed text, to try it off the air. Remembers nothing.
    pub fn ask(&self, text: &str) -> Result<String, String> {
        let scanner = self.scanner.get().ok_or("the scanner is starting")?;
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        let mut agent = match asked.take() {
            Some((a, at)) if at.elapsed() < ASK_IDLE => a,
            _ => self.agent(scanner.api.clone(), None, Arc::new(Memory::in_memory())),
        };
        let reply = agent.answer(text).map_err(|e| e.to_string())?;
        if !reply.text.is_empty() {
            agent.remember("you", &reply.text);
        }
        if !reply.leaving {
            *asked = Some((agent, Instant::now()));
        }
        Ok(reply.text)
    }

    fn agent(&self, api: Api, link: Option<Arc<Link>>, memory: Arc<Memory>) -> Agent {
        let state = self.scanner.get().map(|s| &s.state);
        let zone = state.map_or_else(jiff::tz::TimeZone::system, |s| s.time_zone.clone());
        let voice = Arc::new(Voice {
            mistral: self.mistral.clone(),
            models: self.file.clone(),
            link,
        });
        let mut private = self.node.private.clone();
        private.push(self.file.node.clone());
        let lookup = Lookup {
            api,
            tz: Local(zone),
            voice,
            node: self.node.number.clone(),
            private,
            own_hz: self.node.frequency_mhz.map(|f| f * 1e6),
            transcribed: 0.0,
            nets: None,
        };
        let setup = Setup {
            node: self.node.clone(),
            auth: state.and_then(|s| s.auth.clone()),
            memory,
            notes: self.file.notes.clone(),
        };
        Agent::new(setup, lookup)
    }

    fn run(&self, agent: Agent, link: &Arc<Link>, overs: &Receiver<Vec<i16>>, s: &Session) {
        let mut air = OnAir {
            voice: agent.lookup.voice.clone(),
            agent,
            link: link.clone(),
            station: self.node.callsign.clone(),
            echo: None,
        };
        let begun = Instant::now();
        std::thread::sleep(LINKING);
        if !s.echo.load(Ordering::Relaxed) {
            air.voice.speak(&format!(
                "Voice assistant on, {}. Go ahead with your call sign and question.",
                self.node.callsign
            ));
        }
        let idle = Duration::from_secs_f64(self.file.idle_minutes * 60.0);
        let mut active = Instant::now();
        // Whether Asterisk was there to begin with: a monitor can fail too.
        let mut up = false;
        loop {
            if s.off.load(Ordering::Relaxed) {
                // The link is still up while we say so.
                link.allow();
                air.voice.speak_here("Voice assistant off.");
                return;
            }
            if s.echo.swap(false, Ordering::Relaxed) {
                air.start_echo();
                air.voice
                    .speak("Echo mode on. I'll repeat each over. Say stop echo to end it.");
                active = Instant::now();
            }
            if let Some(m) = &self.monitor {
                let ami = m.now().ami;
                if up && !ami {
                    eprintln!("assistant: Asterisk is gone");
                    return;
                }
                up = ami;
            }
            let over = match overs.recv_timeout(Duration::from_millis(200)) {
                Ok(o) => o,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let late = active.elapsed() > idle || begun.elapsed() > LONGEST;
                    if late && !link.busy() {
                        air.voice.speak("Voice assistant off.");
                        return;
                    }
                    continue;
                }
            };
            link.taken();
            let heard = air.over(&over);
            if s.off.load(Ordering::Relaxed) {
                continue;
            }
            match heard {
                Ok(Heard::Nothing) => {}
                Ok(Heard::Answered) => active = Instant::now(),
                Ok(Heard::Goodbye) => return,
                Err(e) => {
                    eprintln!("assistant: {e}");
                    air.voice
                        .speak_here("I can't reach my server. Try again in a minute.");
                }
            }
        }
    }
}

enum Heard {
    Nothing,
    Answered,
    Goodbye,
}

/// A session on the air.
struct OnAir {
    agent: Agent,
    voice: Arc<Voice>,
    link: Arc<Link>,
    station: String,
    /// Overs left to repeat, and when the last was.
    echo: Option<(usize, Instant)>,
}

impl OnAir {
    fn start_echo(&mut self) {
        self.echo = Some((ECHO_OVERS, Instant::now()));
    }

    fn transcribe(&self, pcm: &[i16]) -> Result<String, Failure> {
        let node = &self.agent.lookup.node;
        let bias =
            format!("Amateur radio, AllStar node {node}. Call signs, phonetic alphabet, digits.");
        let fields = [
            ("model", self.voice.models.transcribe_model.as_str()),
            ("language", "en"),
            ("context_bias", &bias),
            ("context_bias", &self.station),
        ];
        let wav = scanner_store::wav::bytes(RATE as u32, pcm);
        let v = self.voice.mistral.transcribe(&fields, "over.wav", &wav)?;
        Ok(v["text"].as_str().unwrap_or("").trim().into())
    }

    fn over(&mut self, pcm: &[i16]) -> Result<Heard, Failure> {
        let secs = pcm.len() as f64 / RATE as f64;
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let text = if secs >= MIN_OVER && peak >= MIN_PEAK {
            self.transcribe(pcm)?
        } else {
            String::new()
        };
        eprintln!(
            "assistant: heard {secs:.1} s, peak {peak}: {}",
            hide_codes(&text)
        );
        self.echo.take_if(|(_, at)| at.elapsed() > ECHO_IDLE);
        if let Some((left, _)) = self.echo {
            if text.is_empty() {
                return Ok(Heard::Nothing);
            }
            self.repeat(pcm, &text, left - 1);
            return Ok(Heard::Answered);
        }
        if self.voice.off() {
            return Ok(Heard::Nothing);
        }
        let reply = if !text.is_empty() {
            self.agent.answer(&text)?
        } else {
            // A kerchunk cut off the last answer.
            match self.agent.again()? {
                Some(r) => r,
                None => return Ok(Heard::Nothing),
            }
        };
        if reply.echo {
            self.start_echo();
        }
        if reply.text.is_empty() {
            return Ok(Heard::Nothing);
        }
        if self.voice.off() {
            return Ok(Heard::Nothing);
        }
        if self.link.waiting() {
            eprintln!("assistant: dropped the answer: someone is talking");
            self.agent.unsaid();
            return Ok(Heard::Answered);
        }
        self.agent.remember("you", &reply.text);
        // Talked over while signing off: they may want it to stay.
        Ok(match self.voice.speak(&reply.text) && reply.leaving {
            true => Heard::Goodbye,
            false => Heard::Answered,
        })
    }

    fn repeat(&mut self, pcm: &[i16], text: &str, left: usize) {
        static STOP: LazyLock<Regex> =
            LazyLock::new(|| any_case(r"\b(?:stop|end|exit|quit|cancel)\b"));
        let stop = STOP.is_match(text) && text.split_whitespace().count() < 12;
        if !stop {
            let most = (usrp::MAX_TX - 1.0) as usize * RATE;
            self.link.say(&pcm[..pcm.len().min(most)], false);
            self.link.played();
        }
        self.echo = (!stop && left > 0).then(|| (left, Instant::now()));
        if self.echo.is_none() {
            self.voice.speak("Echo mode off.");
        }
    }
}
