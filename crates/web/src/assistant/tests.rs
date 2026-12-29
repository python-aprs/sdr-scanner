//! The assistant against the real API and database, with a stand-in for
//! Mistral and for the node's channel.

use super::agent::Reply;
use super::lookup::{Args, Found, Trouble, list};
use super::usrp::tests::Radio;
use super::*;
use crate::auth::AuthStore;
use crate::node::Node;
use crate::otp::tests::totp;
use crate::{LiveStatus, Public};
use base64::Engine;
use scanner_core::clock::now_ns;
use scanner_store::index::{Index, NewRow, PacketRow};
use scanner_store::nets::Schedule;
use scanner_store::settings::{NetInfo, Settings};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::RwLock;

const S: i64 = 1_000_000_000;
const KEY: &[u8] = b"12345678901234567890";

/// Mistral's part: `overs` are the transcripts to return in turn, `replies`
/// the chat model's messages.
#[derive(Default)]
struct Ai {
    overs: VecDeque<String>,
    replies: VecDeque<Value>,
    chats: Vec<Value>,
    spoken: Vec<String>,
    summed: Vec<String>,
    down: bool,
}

struct World {
    dir: tempfile::TempDir,
    ai: Arc<Mutex<Ai>>,
    base: String,
    rt: tokio::runtime::Runtime,
    state: AppState,
    ix: Index,
    file: NodeFile,
    memory: Arc<Memory>,
    backup: Vec<String>,
}

fn serve_ai(ai: Arc<Mutex<Ai>>) -> String {
    use axum::Json;
    use axum::body::Bytes;
    use axum::http::StatusCode;
    use axum::routing::post;
    let up = |ai: &Mutex<Ai>| match ai.lock().unwrap().down {
        true => Err(StatusCode::UNAUTHORIZED),
        false => Ok(()),
    };
    let (a, b, c) = (ai.clone(), ai.clone(), ai);
    let hear = async move |body: Bytes| {
        up(&a)?;
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("RIFF") && body.contains("name=\"model\""));
        // Of a recording, or of what was just said.
        let text = match body.contains("over.wav") {
            true => a.lock().unwrap().overs.pop_front().unwrap(),
            false => "a transcript".into(),
        };
        Ok::<_, StatusCode>(Json(json!({ "text": text, "segments": [] })))
    };
    let speak = async move |Json(body): Json<Value>| {
        up(&b)?;
        let said = body["input"].as_str().unwrap().to_string();
        b.lock().unwrap().spoken.push(said);
        let tone: Vec<i16> = (0..12000)
            .map(|i| ((i as f64 * 0.2).sin() * 9000.0) as i16)
            .collect();
        let wav = scanner_store::wav::bytes(24000, &tone);
        let audio = base64::engine::general_purpose::STANDARD.encode(&wav);
        Ok::<_, StatusCode>(Json(json!({ "audio_data": audio })))
    };
    let chat = async move |Json(body): Json<Value>| {
        up(&c)?;
        let mut ai = c.lock().unwrap();
        let m = if body["response_format"].is_null() {
            ai.chats.push(body);
            ai.replies.pop_front().expect("a reply for every chat")
        } else {
            let said = body["messages"][1]["content"].as_str().unwrap().to_string();
            ai.summed.push(said);
            let people = json!([
                { "callsign": "W7DG", "name": "Dan", "notes": "Has a new antenna." },
                { "callsign": "K7ZZZ", "name": "Nobody", "notes": "Never spoke." },
            ]);
            let s = json!({ "summary": "Dan asked about the net.", "people": people });
            json!({ "content": s.to_string() })
        };
        Ok::<_, StatusCode>(Json(json!({ "choices": [{ "message": m }] })))
    };
    let app = axum::Router::new()
        .route("/v1/audio/transcriptions", post(hear))
        .route("/v1/audio/speech", post(speak))
        .route("/v1/chat/completions", post(chat));
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let l = tokio::net::TcpListener::from_std(l).unwrap();
            axum::serve(l, app).await.unwrap();
        });
    });
    url
}

fn calls(name: &str, args: Value) -> Value {
    let f = json!({ "name": name, "arguments": args.to_string() });
    json!({ "content": "", "tool_calls": [{ "id": "abc", "function": f }] })
}

fn text(s: &str) -> Value {
    json!({ "content": s })
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let ai: Arc<Mutex<Ai>> = Arc::default();
        let base = serve_ai(ai.clone());
        let ix = Index::open(&dir.path().join("index.sqlite")).unwrap();
        let auth = AuthStore::in_memory().unwrap();
        let now = now_ns();
        let id = auth
            .create_admin("masen", "correct horse battery", now)
            .unwrap();
        let backup = auth
            .set_codes(id, KEY, &totp(KEY, now / S), now)
            .unwrap()
            .unwrap();
        let ran = dir.path().display();
        let own = format!(
            r#"
            number = "41759"
            callsign = "KF7HVM"
            frequency_mhz = 144.96
            private = ["1998"]
            [assistant]
            node = "1997"
            idle_minutes = 1.0
            [[command]]
            id = "link"
            label = "Link"
            arg = "Node number"
            rpt = "ilink,3"
            say = "Link to node {{N}}"
            [[command]]
            id = "unlink"
            label = "Unlink"
            arg = "Node number"
            rpt = "ilink,1"
            say = "Unlink node {{N}}"
            [[command]]
            id = "report"
            label = "Play the report"
            run = ["/usr/bin/touch", "{ran}/report"]
            heard = true
            [[command]]
            id = "lamp"
            label = "Lamp"
            arg = "Lamp"
            run = ["/usr/bin/touch", "{ran}/lamp{{N}}"]
            [[command]]
            id = "voice-off"
            label = "Assistant off"
            open = true
            assistant = "off"
            [[command]]
            id = "voice-echo"
            label = "Echo mode"
            say = "Start echo mode"
            assistant = "echo"
            "#
        );
        let file = NodeFile::parse_alone(&own).unwrap();
        let mut state = AppState::new(
            Arc::new(RwLock::new(LiveStatus {
                sample_rate: 8e6,
                center_freq_hz: 146e6,
                ..Default::default()
            })),
            dir.path().to_owned(),
            // Visitors see nothing: the assistant has its own group.
            Public {
                live: false,
                recordings: false,
                audio: false,
            },
            Some(Arc::new(auth)),
        );
        state.settings = Some(Arc::new(Settings::in_memory().unwrap()));
        state.nodes = vec![Arc::new(Node::new(file.clone(), None))];
        World {
            dir,
            ai,
            base,
            rt: tokio::runtime::Runtime::new().unwrap(),
            state,
            ix,
            file,
            memory: Arc::new(Memory::in_memory()),
            backup,
        }
    }

    fn mistral(&self) -> Mistral {
        Mistral {
            base: self.base.clone(),
            key: "k3y".into(),
            timeout: Duration::from_secs(10),
        }
    }

    /// With something to transcribe recordings, too.
    fn transcribing(mut self) -> World {
        let api = crate::transcribe::Api {
            mistral: self.mistral(),
            model: "m".into(),
            summary_model: "m".into(),
        };
        let t = crate::transcribe::Transcriber::start(
            self.dir.path().to_owned(),
            api,
            self.state.channels.clone(),
            None,
            &self.state.stored,
        );
        self.state.transcriber = Some(t.unwrap());
        self
    }

    fn assistant(&self, listen: &str, send: &str) -> Arc<Assistant> {
        let mut file = self.file.assistant.clone().unwrap();
        (file.listen, file.send) = (listen.into(), send.into());
        let a = Arc::new(Assistant {
            node: self.file.clone(),
            file,
            mistral: self.mistral(),
            memory: self.memory.clone(),
            monitor: None,
            scanner: OnceLock::new(),
            session: Mutex::new(None),
            asked: Mutex::new(None),
        });
        a.connect(&self.state, self.rt.handle().clone());
        a
    }

    fn agent(&self) -> Agent {
        let a = self.assistant("", "");
        let api = a.scanner.get().unwrap().api.clone();
        a.agent(api, None, self.memory.clone())
    }

    fn rec(&self, mhz: f64, start_ns: i64, secs: f64, channel: Option<&str>) -> i64 {
        let id = self
            .ix
            .insert(&NewRow {
                freq_hz: mhz * 1e6,
                channel,
                origin: "listed",
                mode: "nbfm",
                start_ns,
                audio_rate: 8000,
                wav_path: "x.wav",
            })
            .unwrap();
        self.ix
            .complete(id, 0, secs, secs, 20.0, 15.0, "x.wav", 14)
            .unwrap();
        id
    }

    fn transcript(&self, id: i64, text: &str) {
        let now = now_ns();
        self.ix.request_transcripts(&[id], false, now).unwrap();
        self.ix
            .finish_transcript(id, Ok(("m", text, &[])), now)
            .unwrap();
    }

    /// 20 overs of 30 s; the first one's id.
    fn talk_at(&self, start_ns: i64, mhz: f64) -> i64 {
        let ids: Vec<i64> = (0..20)
            .map(|i| self.rec(mhz, start_ns + i * 40 * S, 30.0, Some("N7DEM")))
            .collect();
        ids[0]
    }

    fn reply(&self, replies: impl IntoIterator<Item = Value>) {
        self.ai.lock().unwrap().replies = replies.into_iter().collect();
    }

    /// The last chat's system message, and its last message.
    fn sent(&self) -> (String, String) {
        let ai = self.ai.lock().unwrap();
        let m = list(&ai.chats.last().unwrap()["messages"]);
        let at = |i: usize| m[i]["content"].as_str().unwrap().to_string();
        (at(0), at(m.len() - 1))
    }

    fn talk(&self, a: &mut Agent, said: &str, reply: &str) -> String {
        self.reply([text(reply)]);
        let got = a.answer(said).unwrap().text;
        if !got.is_empty() {
            a.remember("you", &got);
        }
        got
    }

    /// The last command given, from the activity log.
    fn given(&self) -> Option<String> {
        let log = self.state.auth.as_ref().unwrap().recent_audit(50).unwrap();
        let e = log.into_iter().find(|e| e.action == "node_command")?;
        assert_eq!(e.client, "spoken to the assistant");
        Some(e.detail)
    }
}

fn look(a: &mut Agent, name: &str, args: Value) -> Found {
    let m = args.as_object().unwrap().clone();
    a.lookup.call(name, &Args(&m)).unwrap()
}

fn says<T: std::fmt::Debug>(f: Found<T>) -> String {
    match f {
        Err(Trouble::Say(s)) => s,
        x => panic!("{x:?}"),
    }
}

/// 8:01 PM yesterday, and that evening's window.
fn eight(w: &World) -> (i64, Value) {
    let tz = Local(w.state.time_zone.clone());
    let day = tz.now().date().yesterday().unwrap();
    let ms = tz.ms(day, 20, 1).unwrap();
    let window = json!({ "start": format!("{day} 17:00"), "end": format!("{day} 23:59") });
    (ms * 1_000_000, window)
}

fn wait(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("never happened");
}

#[test]
fn answers_from_a_tool_and_tracks_call_signs() {
    let w = World::new();
    for ago in [100, 130] {
        w.rec(146.88, now_ns() - ago * S, 10.0, Some("W7DG Longview"));
    }
    let mut a = w.agent();
    w.reply([
        calls("busy_channels", json!({ "hours": 3 })),
        text("146.88 is busiest."),
    ]);
    let r = a.answer("What's busy? This is W7DG.").unwrap();
    assert_eq!(r.text, "146.88 is busiest.");
    let (system, result) = w.sent();
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["busiest"][0]["channel"], "W7DG Longview", "{result}");
    assert!(system.contains("W7DG 0 "), "{system}");
    assert!(system.contains("covers 142 to 150 MHz"), "{system}");
    assert!(!system.contains('{'), "every placeholder is filled in");
    w.reply([text("SILENT")]);
    assert_eq!(a.answer("Bob, are you there?").unwrap(), Reply::default());
}

#[test]
fn every_lookup_answers() {
    let w = World::new();
    w.rec(146.88, now_ns() - 100 * S, 10.0, Some("W7DG Longview"));
    w.rec(146.52, now_ns() - 900 * S, 10.0, None);
    w.rec(144.96, now_ns() - 50 * S, 10.0, None);
    let address = |call: &str, ssid: u8| {
        let mut a: Vec<u8> = format!("{call:<6}").bytes().map(|b| b << 1).collect();
        a.push(0x60 | ssid << 1);
        a
    };
    let mut connect = [address("N7Y", 10), address("K7X", 0)].concat();
    connect[13] |= 1;
    connect.push(0x3f);
    w.ix.insert_packet(&PacketRow {
        id: 0,
        time_ns: now_ns() - 60 * S,
        freq_hz: 144.92e6,
        channel: None,
        source: "K7X".into(),
        dest: "N7Y-10".into(),
        path: String::new(),
        text: "K7X>N7Y-10".into(),
        frame: Some("connect".into()),
        modem: None,
        raw: connect,
    })
    .unwrap();
    let mut a = w.agent();
    let r = look(&mut a, "recent_transmissions", json!({})).unwrap();
    assert_eq!(r["count"], 2, "not the node's own: {r}");
    let r = look(
        &mut a,
        "recent_transmissions",
        json!({ "frequency_mhz": 147 }),
    )
    .unwrap();
    assert_eq!(r["last_heard"], "never");
    let r = look(&mut a, "recent_packets", json!({})).unwrap();
    assert_eq!(r["busiest_stations"], json!([{ "K7X": 1 }]));
    let r = look(&mut a, "scanner_status", json!({})).unwrap();
    assert_eq!(r["covers_mhz"], json!([142.0, 150.0]));
    let r = look(&mut a, "winlink_activity", json!({})).unwrap();
    let other = json!([{ "mhz": "144.920", "stations": "K7X and N7Y-10", "packets": 1 }]);
    assert_eq!(r["other_packet_connections"], other, "{r}");
    // Trouble is told to the model.
    assert!(says(look(&mut a, "what_was_said", json!({}))).contains("ask for it"));
    let later = a.lookup.tz.now().saturating_add(jiff::Span::new().hours(3));
    let later = later.strftime("%Y-%m-%d %H:%M").to_string();
    let r = look(&mut a, "find_nets", json!({ "start": later }));
    assert!(says(r).contains("hasn't happened yet"));
    assert_eq!(a.call("nonsense", &json!("{}"))["error"], "no such tool");
}

#[test]
fn node_status_leaves_out_its_own_nodes() {
    let w = World::new();
    let mut a = w.agent();
    let up = now_ns() / 1_000_000 - 600_000;
    let node = json!({
        "now": { "ami": true, "uptime_s": 7200, "network": ["T2000", "R1998"],
            "links": [{ "node": "2000", "up_ms": up, "keyed": false }, { "node": "1997" }] },
        "names": { "2000": { "callsign": "WB6NIL", "location": "Hub" } },
        "history": {
            "day": { "tx": 3, "tx_secs": 120, "rx_secs": 60 },
            "link_log": [
                { "node": "2000", "up_ms": up, "down_ms": null },
                { "node": "W7DG", "up_ms": up, "down_ms": up },
                { "node": "2000", "up_ms": up, "down_ms": up },
                { "node": "1997", "up_ms": up, "down_ms": up },
            ],
        },
    });
    let get = axum::routing::get(async move || axum::Json(node));
    a.lookup.api.app = axum::Router::new().route("/api/v1/node", get);
    let n = look(&mut a, "node_status", json!({})).unwrap();
    assert_eq!(n["linked_now"][0]["node"], "2000 WB6NIL Hub");
    assert_eq!(list(&n["linked_now"]).len(), 1);
    assert_eq!(n["nodes_in_network"], 1);
    assert_eq!(n["airtime"]["day"]["transmit_time"], "2 minutes");
    let recent: Vec<_> = list(&n["stations_that_linked_to_this_node_lately"])
        .iter()
        .map(|k| (k["who"].as_str().unwrap(), k["times"].as_i64().unwrap()))
        .collect();
    let app = "a phone app logged in as W7DG";
    assert_eq!(recent, [("2000 WB6NIL Hub", 2), (app, 1)]);
}

#[test]
fn sees_only_what_its_group_may() {
    let w = World::new();
    w.rec(146.88, now_ns() - 100 * S, 10.0, None);
    let mut a = w.agent();
    let auth = w.state.auth.as_ref().unwrap();
    let only = accounts::GroupEdit {
        permissions: Some(vec!["live.view".into()]),
        ..Default::default()
    };
    auth.edit_group(accounts::ASSISTANT, &only).unwrap();
    let r = a.call("recent_transmissions", &json!("{}"));
    assert!(r["error"].as_str().unwrap().contains("operator"), "{r}");
    assert!(look(&mut a, "scanner_status", json!({})).is_ok());
}

#[test]
fn what_was_said_transcribes_within_its_budget() {
    let w = World::new();
    std::fs::write(
        w.dir.path().join("x.wav"),
        scanner_store::wav::bytes(8000, &[1000; 8000]),
    )
    .unwrap();
    let now = now_ns();
    let long = w.rec(146.88, now - 1900 * S, 700.0, Some("W7DG"));
    let new = w.rec(146.88, now - 130 * S, 20.0, Some("W7DG"));
    let had = w.rec(146.88, now - 100 * S, 10.0, Some("W7DG"));
    w.transcript(had, "already here");
    let w = w.transcribing(); // now, or it could take that one too
    let mut a = w.agent();
    let said = look(&mut a, "what_was_said", json!({ "frequency_mhz": 146.88 })).unwrap();
    let words: Vec<_> = list(&said["said"])
        .iter()
        .map(|s| s.as_str().unwrap().split(": ").nth(1).unwrap())
        .collect();
    assert_eq!(words, ["a transcript", "already here"], "{said}");
    assert_eq!(a.lookup.transcribed, 20.0);
    assert_eq!(said["not_transcribed"], 1);
    let made = w.ix.transcripts(&[long, new]).unwrap();
    assert_eq!(made.len(), 1);
}

#[test]
fn a_net_is_told_by_what_was_said_at_its_opening() {
    let w = World::new();
    let (at, evening) = eight(&w);
    let first = w.talk_at(at, 147.26);
    w.transcript(
        first,
        "This is the Monday Night Net, W7DG is net control. Check-ins?",
    );
    // Too little talk to be one, and the node's own channel.
    w.rec(146.52, at, 30.0, None);
    w.talk_at(at, 144.96);
    let mut a = w.agent();
    let found = look(&mut a, "find_nets", evening).unwrap();
    let [net] = list(&found["long_conversations"]) else {
        panic!("{found}");
    };
    assert_eq!(net["verdict"], "a net, going by what was said");
    assert_eq!(net["name"], "Monday Night Net");
    assert_eq!(net["channel"], "N7DEM");
    assert_eq!(net["call_signs"], json!(["W7DG"]));
    assert!(net["opened_about"].as_str().unwrap().ends_with("8:00 PM"));
    let named = found["nets"][0].as_str().unwrap();
    assert!(named.starts_with("Monday Night Net on 147.26 at "));
}

#[test]
fn a_net_that_nobody_transcribed() {
    let w = World::new();
    let (at, evening) = eight(&w);
    w.talk_at(at, 147.26);
    // A chat that began at an odd time.
    let chat = w.talk_at(at + 9 * 60 * S, 146.72);
    (chat..chat + 20).for_each(|i| w.transcript(i, "Nice weather."));
    let mut a = w.agent();
    let found = look(&mut a, "find_nets", evening.clone()).unwrap();
    let verdict = |v: &Value, mhz: f64| {
        let x = list(&v["long_conversations"])
            .iter()
            .find(|x| x["mhz"][0] == mhz);
        x.unwrap()["verdict"].as_str().unwrap().to_string()
    };
    assert!(verdict(&found, 147.26).starts_with("can't tell"), "{found}");
    assert!(verdict(&found, 146.72).starts_with("no sign"), "{found}");
    // The same time a week earlier makes it likely.
    let w = World::new();
    w.talk_at(at, 147.26);
    w.talk_at(at - 7 * 86_400 * S, 147.26);
    let mut a = w.agent();
    let found = look(&mut a, "find_nets", evening).unwrap();
    assert!(verdict(&found, 147.26).starts_with("probably"), "{found}");
}

#[test]
fn the_scanners_list_of_nets() {
    let w = World::new();
    let (at, evening) = eight(&w);
    let tz = Local(w.state.time_zone.clone());
    let day = tz.at(at / 1_000_000).weekday().to_monday_zero_offset() as usize;
    let net = |name: &str, is_net, mhz: i64| NetInfo {
        name: name.into(),
        is_net,
        when: Schedule {
            days: 1 << day,
            start_min: 20 * 60,
            minutes: 30,
            freqs: vec![mhz * 10_000],
            talkgroup: None,
        },
        auto_transcribe: false,
        note: String::new(),
    };
    let settings = w.state.settings.as_ref().unwrap();
    for n in [net("County ACS", true, 14726), net("Music", false, 14724)] {
        settings.save_net(None, &n, now_ns(), "masen").unwrap();
    }
    w.talk_at(at, 147.26);
    // The scanner was up a week ago.
    let week = 7 * 86_400 * S;
    for h in -3..3 {
        w.rec(146.52, at - week + h * 1800 * S, 5.0, None);
    }
    let mut a = w.agent();
    let found = look(&mut a, "find_nets", evening).unwrap();
    let named = found["nets"][0].as_str().unwrap();
    assert!(named.starts_with("County ACS on 147.26"), "{found}");
    for name in ["the county net", "147.26"] {
        let h = look(&mut a, "net_history", json!({ "name": name })).unwrap();
        let s = &h[0]["sessions"];
        assert_eq!(
            (&s[0]["result"], &s[0]["overs"]),
            (&"heard".into(), &20.into())
        );
        assert_eq!(s[1]["result"], "not heard", "{h}");
        assert!(s[1]["from"].is_null());
    }
    says(look(&mut a, "net_history", json!({ "name": "nothing" })));
    let missed = look(&mut a, "net_history", json!({})).unwrap();
    let missed = missed["answer_with"].as_str().unwrap();
    assert!(missed.starts_with("Not heard in the last two weeks: County ACS on "));
    let s = a.lookup.schedule().unwrap();
    let lines: Vec<&str> = s.lines().collect();
    assert!(lines[day].contains("(yesterday), 1: County ACS at 8:00 PM on 147.26"));
    assert!(lines[7].starts_with("Still to come today and tonight, "));
    assert!(lines[8].ends_with("heard: County ACS at 8:00 PM"), "{s}");
}

// ---- memory ----

#[test]
fn carries_on_a_recent_conversation() {
    let w = World::new();
    let mut a = w.agent();
    w.talk(&mut a, "This is W7DG, my new antenna is a J-pole.", "Nice.");
    w.talk(&mut a, "Bob, are you there?", "SILENT");
    let id = a.conversation();
    w.memory.age(20 * 60_000);
    let mut b = w.agent();
    assert_eq!(b.conversation(), id);
    w.talk(&mut b, "What antenna did I say?", "A J-pole.");
    let (system, _) = w.sent();
    assert!(system.contains("W7DG 20 minutes ago"), "{system}");
    let ai = w.ai.lock().unwrap();
    let sent = list(&ai.chats.last().unwrap()["messages"]);
    let roles: Vec<_> = sent.iter().map(|m| m["role"].as_str().unwrap()).collect();
    let want = ["system", "user", "assistant", "user", "assistant", "user"];
    assert_eq!(roles, want);
    assert!(sent[1]["content"].as_str().unwrap().contains("J-pole"));
}

#[test]
fn remembers_people_and_older_conversations() {
    let w = World::new();
    let mut a = w.agent();
    let when = "This is W7DG, Dan here. When is the net?";
    w.talk(&mut a, when, "Seven tonight, Dan.");
    w.memory.age(3 * 86_400_000);
    let mut b = w.agent();
    assert_eq!(b.conversation(), None);
    // Not only the person: `a` sums up too, and if `age` comes between, its
    // summary is dropped and `b` writes it.
    wait(|| {
        w.memory.find(Some("W7DG"), None, None, 1).unwrap()[0]
            .summary
            .is_some()
    });
    assert!(w.ai.lock().unwrap().summed[0].contains("When is the net?"));
    assert!(w.memory.person("K7ZZZ").unwrap().is_none(), "wasn't in it");
    w.talk(&mut b, "Hello, anyone home?", "Hi, your call sign?");
    let (system, _) = w.sent();
    assert!(system.contains("Dan asked about the net."), "{system}");
    assert!(!system.contains("Has a new antenna"));
    w.reply([
        calls("recall_conversation", json!({ "callsign": "w7dg" })),
        text("The net, Dan."),
    ]);
    b.answer("W7DG. What did I ask you last time?").unwrap();
    let (system, result) = w.sent();
    assert!(system.contains("Has a new antenna."), "{system}");
    assert!(result.contains("When is the net?"), "{result}");
    let none = b.call("recall_conversation", &json!({ "about": "antenna farm" }));
    assert_eq!(none, json!({ "found": 0 }));
}

#[test]
fn a_call_sign_only_the_model_made_out() {
    let w = World::new();
    let mut a = w.agent();
    w.reply([
        calls("caller_is", json!({ "callsign": "w7dg" })),
        text("Hello W7DG."),
    ]);
    a.answer("This is whiskey, the seventh, DG").unwrap();
    assert_eq!(a.known_calls(), ["W7DG"]);
    let ask = "end by asking for theirs";
    assert!(!w.sent().0.contains(ask));
    assert!(w.ai.lock().unwrap().chats[0].to_string().contains(ask));
    let r = a.call("caller_is", &json!({ "callsign": "BOB" }));
    assert!(r["error"].as_str().unwrap().contains("ask"));
}

// ---- actions ----

fn propose(w: &World, a: &mut Agent, args: Value) -> String {
    w.reply([calls("do_action", args)]);
    a.answer("please do that").unwrap().text
}

#[test]
fn an_action_needs_a_code_and_the_model_never_sees_it() {
    let w = World::new();
    let mut a = w.agent();
    assert_eq!(
        propose(&w, &mut a, json!({ "action": "lamp", "number": 7 })),
        "Lamp 7? Read me a one-time code to confirm."
    );
    assert_eq!(w.given(), None);
    let code = &w.backup[0];
    let spoken = format!("{} {}", &code[..3], &code[3..]);
    assert_eq!(a.answer(&spoken).unwrap().text, "Accepted. Lamp 7.");
    wait(|| w.dir.path().join("lamp7").exists());
    assert!(w.given().unwrap().contains("lamp 7"), "{:?}", w.given());
    // Used up: the next one is for nothing, and stays away from the model.
    let asked = w.ai.lock().unwrap().chats.len();
    let r = a.answer("The code is one two three four five six").unwrap();
    assert!(r.text.contains("Nothing is waiting"));
    assert_eq!(w.ai.lock().unwrap().chats.len(), asked);
    w.talk(&mut a, "Okay, try that with the code 123 456", "What?");
    let sent = json!(w.ai.lock().unwrap().chats).to_string();
    assert!(!sent.contains("one two three") && !sent.contains("123 456"));
    assert!(sent.contains("with the code (six digits)"));
    let kept = a.said();
    assert!(!kept.contains("123 456") && !kept.contains(code));
    // What is heard for itself isn't announced.
    propose(&w, &mut a, json!({ "action": "report" }));
    assert_eq!(a.answer(&w.backup[1]).unwrap(), Reply::default());
    wait(|| w.dir.path().join("report").exists());
}

#[test]
fn the_model_can_not_ask_for_or_judge_codes() {
    let w = World::new();
    let mut a = w.agent();
    w.reply([
        text("Unlink 2000? Read me the one-time code to confirm."),
        calls("do_action", json!({ "action": "unlink", "number": "2000" })),
    ]);
    assert_eq!(
        a.answer("Unlink node 2000").unwrap().text,
        "Unlink node 2000? Read me a one-time code to confirm."
    );
    assert!(w.sent().0.contains("Only the program does that"));
    a.expire();
    let made_up = "Unlink 2000 not done. Code not accepted.";
    w.reply([text(made_up), text(made_up)]);
    let r = a.answer("Did that work?").unwrap();
    assert!(r.text.starts_with("Tell me again"));
}

#[test]
fn turns_itself_off_without_a_code() {
    let w = World::new();
    let mut a = w.agent();
    let itself = json!({ "action": "unlink", "number": "1997" });
    for call in [calls("sign_off", json!({})), calls("do_action", itself)] {
        w.reply([call]);
        let r = a.answer("You can turn off now.").unwrap();
        assert_eq!(r.text, "Voice assistant off.");
        assert!(r.leaving && !a.waiting());
        w.reply([text("Still here.")]);
        assert!(!a.answer("Are you there?").unwrap().leaving);
    }
}

#[test]
fn wrong_cancelled_and_expired_codes() {
    let w = World::new();
    let mut a = w.agent();
    let report = json!({ "action": "report" });
    propose(&w, &mut a, report.clone());
    let wrong = if w.backup.contains(&"999999".into()) {
        "999998"
    } else {
        "999999"
    };
    assert!(a.answer(wrong).unwrap().text.contains("not accepted"));
    let r = a.answer("one two three four").unwrap();
    assert!(r.text.contains("six digits"));
    assert!(a.waiting());
    assert_eq!(a.answer("Never mind.").unwrap().text, "Cancelled.");
    propose(&w, &mut a, report);
    a.expire();
    let r = a.answer(&w.backup[0]).unwrap();
    assert!(r.text.contains("Nothing is waiting"));
    assert_eq!(w.given(), None);
}

#[test]
fn only_real_nodes_and_offered_actions() {
    let w = World::new();
    let mut a = w.agent();
    propose(&w, &mut a, json!({ "action": "link", "number": "2000" }));
    // A corrected node number is not a code.
    w.reply([calls(
        "do_action",
        json!({ "action": "link", "number": "590123" }),
    )]);
    let r = a.answer("No, I said node 590123").unwrap();
    assert!(r.text.contains("590123"), "{}", r.text);
    a.expire();
    for (action, number) in [
        ("link", ""),
        ("link", "41759"),
        ("link", "1997"),
        ("link", "1998"),
        ("link", "12; reboot"),
        ("lamp", ""),
        ("voice-off", ""),
        ("reboot", ""),
    ] {
        let r = a.call("do_action", &json!({ "action": action, "number": number }));
        assert!(r["error"].is_string(), "{action} {number}: {r}");
    }
    let chat = json!(w.ai.lock().unwrap().chats[0]["tools"]).to_string();
    assert!(chat.contains("voice-echo") && !chat.contains("voice-off"));
}

// ---- on the air ----

struct Air {
    w: World,
    radio: Radio,
    a: Arc<Assistant>,
}

fn on_air(what: Does) -> Air {
    let w = World::new();
    let (radio, listen, send) = Radio::new();
    let a = w.assistant(&listen, &send);
    a.does(what).unwrap();
    assert!(radio.listen(5.0) > 0.4, "it says that it is on");
    Air { w, radio, a }
}

impl Air {
    fn hears(&self, over: &str, replies: impl IntoIterator<Item = Value>) {
        self.w.ai.lock().unwrap().overs.push_back(over.into());
        self.w.reply(replies);
        self.radio.key(1.0);
    }

    fn last(&self) -> String {
        self.w.ai.lock().unwrap().spoken.last().unwrap().clone()
    }
}

#[test]
fn an_over_is_answered_and_it_signs_off() {
    let air = on_air(Does::On);
    air.hears("W7DG, is the scanner up?", [text("Yes, W7DG.")]);
    let secs = air.radio.listen(5.0);
    assert!((0.4..1.3).contains(&secs), "{secs}");
    assert_eq!(air.last(), "Yes, W 7 D G.");
    air.radio.key(0.2); // a kerchunk
    assert_eq!(air.radio.listen(1.0), 0.0);
    // Out of reach of Mistral for one over.
    air.w.ai.lock().unwrap().down = true;
    air.radio.key(1.0);
    std::thread::sleep(Duration::from_secs(1));
    air.w.ai.lock().unwrap().down = false;
    air.hears("Assistant, turn off", [calls("sign_off", json!({}))]);
    assert!(air.radio.listen(5.0) > 0.4);
    assert_eq!(air.last(), "Voice assistant off.");
    wait(|| air.a.session().is_none());
}

#[test]
fn turned_off_it_says_nothing_more_but_that() {
    let air = on_air(Does::On);
    // It is thinking (the stand-in is held up), and is turned off.
    let ai = air.w.ai.lock().unwrap();
    let greeting = ai.spoken.len();
    air.radio.key(1.0);
    std::thread::sleep(Duration::from_secs(1));
    air.a.does(Does::Off).unwrap();
    drop(ai);
    air.w
        .ai
        .lock()
        .unwrap()
        .overs
        .push_back("What was said?".into());
    let secs = air.radio.listen(3.0);
    wait(|| air.a.session().is_none());
    let ai = air.w.ai.lock().unwrap();
    assert!(ai.chats.is_empty(), "it went on looking things up");
    assert_eq!(ai.spoken.len(), greeting, "{:?}", ai.spoken);
    drop(ai);
    assert!(secs < 3.0);

    // While it is talking.
    let (radio, listen, send) = Radio::new();
    let (link, _overs) = Link::open(&listen, &send).unwrap();
    link.say(&vec![9000; RATE * 10], false);
    std::thread::sleep(Duration::from_millis(500));
    link.silence();
    assert!(!link.played());
    assert!(radio.listen(1.0) < 1.5);
    assert!(!link.say(&[0; RATE], false), "nor anything after");
    link.allow();
    assert!(link.say(&[0; RATE], false));
    assert!(radio.listen(3.0) > 0.9);
    link.close();
}

#[test]
fn echo_mode_plays_the_over_back() {
    let air = on_air(Does::On);
    let echo = json!({ "action": "voice-echo" });
    air.hears("Echo mode please", [calls("do_action", echo)]);
    assert!(air.radio.listen(5.0) > 0.4);
    air.hears(&air.w.backup[0], []);
    assert!(air.radio.listen(5.0) > 0.4);
    assert!(air.last().contains("stop echo"), "{}", air.last());
    air.hears("testing one two", []);
    let secs = air.radio.listen(5.0);
    assert!((0.9..1.6).contains(&secs), "{secs}");
    air.hears("Stop echo", []);
    assert!(air.radio.listen(5.0) > 0.4);
    assert_eq!(air.last(), "Echo mode off.");
    air.a.stop();
    wait(|| air.a.session().is_none());
}
