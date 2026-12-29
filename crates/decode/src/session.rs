//! What stations sent each other with a data modem: VARA FM and Modem73.
//!
//! A session is many short transmissions, and the scanner may have made a
//! recording of each. They are decoded joined together, once the frequency
//! is quiet: a VARA link can only be read from its beginning.

use crate::modem::{self, Programs, RATE};
use crate::unknown;
use scanner_core::afsk::Frame;
use scanner_core::dsp::Resampler;
use scanner_core::winlink::{Heard, Kind, Stream, sessions};
use scanner_store::data::{Part, plain, unhex};
use scanner_store::index::PacketRow;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// The longest silence kept between two recordings (s).
const PAUSE: f64 = 2.0;
/// Characters of text kept for a session's row; all of it is in its turns.
const TEXT: usize = 20_000;

/// Something to store as a [`scanner_store::data::NewData`] of the kind
/// `session`.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    /// The recording it began in.
    pub recording: i64,
    pub mode: String,
    pub start_ns: i64,
    pub end_ns: i64,
    pub text: Option<String>,
    /// `type` is
    /// - `link`: `from` called `to` (`via` others); `answered`, `ended`,
    ///   `sent` (bytes from each), `missing` (pieces that weren't read),
    ///   `winlink`, and `turns` as [`scanner_store::data`] has them;
    /// - `call`: `from` called everyone, `count` times;
    /// - `ping`: `from` tested whether it is heard by `to`;
    /// - `packets`: `count` packets from `stations`, stored as such, and
    ///   `other` frames of something else;
    /// - `unread`: only what it was sent with is known; `why` is `start` when
    ///   the start wasn't heard, `program` without the program to read it.
    pub detail: Value,
}

#[derive(Debug, Clone, Default)]
pub struct Sessions {
    pub sessions: Vec<Session>,
    pub packets: Vec<PacketRow>,
    /// Data nobody could read, stored as the kind `unidentified`.
    pub unidentified: Option<Unidentified>,
}

/// Data-like signals on one frequency, a moment apart.
#[derive(Debug, Clone, PartialEq)]
pub struct Unidentified {
    pub recording: i64,
    pub start_ns: i64,
    pub end_ns: i64,
    /// `count` recordings of it, `secs` it was sent for in all, and
    /// `low_hz` to `high_hz`, where most of its power was.
    pub detail: Value,
}

/// The recordings of a session one after the other.
struct Tape<'a> {
    dir: &'a Path,
    parts: &'a [Part],
    /// Where each part starts (samples at [`RATE`]).
    at: Vec<u64>,
}

impl<'a> Tape<'a> {
    fn new(dir: &'a Path, parts: &'a [Part]) -> Self {
        let mut at = Vec::new();
        let mut pos = 0u64;
        for (i, p) in parts.iter().enumerate() {
            at.push(pos);
            if let Some(next) = parts.get(i + 1) {
                let secs = (p.job.end_ns - p.job.start_ns) as f64 / 1e9;
                let pause = (next.job.start_ns - p.job.end_ns) as f64 / 1e9;
                let secs = secs.max(0.0) + pause.clamp(0.0, PAUSE);
                pos += (secs * RATE as f64) as u64;
            }
        }
        Tape { dir, parts, at }
    }

    /// The part playing at a position, and the time then.
    fn when(&self, pos: u64) -> (&'a Part, i64) {
        let i = self.at.partition_point(|&a| a <= pos).saturating_sub(1);
        let p = &self.parts[i];
        let ns = p.job.start_ns + ((pos - self.at[i]) as f64 / RATE as f64 * 1e9) as i64;
        (p, ns.min(p.job.end_ns.max(p.job.start_ns)))
    }

    fn play(&self, to: &mut dyn FnMut(&[i16]) -> std::io::Result<()>) -> Result<(), String> {
        let mut pos = 0u64;
        for (p, &at) in self.parts.iter().zip(&self.at) {
            let silence = vec![0; at.saturating_sub(pos) as usize];
            to(&silence).map_err(|e| e.to_string())?;
            pos = pos.max(at);
            let (rate, x) = scanner_store::wav::read(&self.dir.join(&p.job.wav_path))
                .map_err(|e| format!("reading {}: {e}", p.job.wav_path))?;
            let nyquist = rate as f64 / 2.0;
            let mut up = Resampler::new(rate as f64, RATE as f64, nyquist, nyquist / 5.0);
            // Where a recording is longer than its time on the clock, the
            // next one starts later; never one over the other.
            let mut out = Vec::new();
            for chunk in x.chunks(rate.max(1) as usize) {
                out.clear();
                up.process(chunk, &mut out);
                let pcm: Vec<i16> = out
                    .iter()
                    .map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16)
                    .collect();
                to(&pcm).map_err(|e| e.to_string())?;
                pos += pcm.len() as u64;
            }
        }
        Ok(())
    }
}

/// Read a session's recordings. `is_vara` says one sounded like VARA.
pub fn decode(
    dir: &Path,
    parts: &[Part],
    is_vara: bool,
    programs: &Programs,
    stop: &AtomicBool,
) -> Result<Sessions, String> {
    let mut found = Sessions::default();
    if parts.is_empty() {
        return Ok(found);
    }
    let tape = Tape::new(dir, parts);
    let play = |to: &mut dyn FnMut(&[i16]) -> std::io::Result<()>| tape.play(to);
    if is_vara {
        let mut why = "program";
        if let Some(p) = &programs.vara {
            why = "start";
            let mut lines = modem::vara(p, &play, false)?;
            if gaps(&lines) || lines.is_empty() {
                let again = modem::vara(p, &play, true)?;
                if worth(&again) > worth(&lines) {
                    lines = again;
                }
            }
            read_vara(&tape, &lines, &mut found);
        }
        if found.sessions.is_empty() && found.packets.is_empty() {
            let (first, last) = (&parts[0], &parts[parts.len() - 1]);
            found.sessions.push(Session {
                recording: first.job.recording,
                mode: "VARA FM".into(),
                start_ns: first.job.start_ns,
                end_ns: last.job.end_ns,
                text: None,
                detail: json!({ "type": "unread", "why": why }),
            });
        }
    } else if let Some(p) = &programs.modem73 {
        let frames = modem::modem73(p, programs.modem73_speed, &play, stop)?;
        read_modem73(&tape, &frames, &mut found);
    }
    if !is_vara && found.sessions.is_empty() {
        found.unidentified = unidentified(dir, parts);
    }
    Ok(found)
}

/// The recordings nobody could read that still sound like data.
fn unidentified(dir: &Path, parts: &[Part]) -> Option<Unidentified> {
    let mut found: Option<(Unidentified, unknown::Unknown, usize)> = None;
    for p in parts {
        let Some(u) = scanner_store::wav::read(&dir.join(&p.job.wav_path))
            .ok()
            .and_then(|(rate, x)| unknown::look(&x, rate))
        else {
            continue;
        };
        match &mut found {
            Some((f, all, count)) => {
                f.end_ns = p.job.end_ns;
                all.secs += u.secs;
                all.low_hz = all.low_hz.min(u.low_hz);
                all.high_hz = all.high_hz.max(u.high_hz);
                *count += 1;
            }
            None => {
                let f = Unidentified {
                    recording: p.job.recording,
                    start_ns: p.job.start_ns,
                    end_ns: p.job.end_ns,
                    detail: Value::Null,
                };
                found = Some((f, u, 1));
            }
        }
    }
    found.map(|(mut f, u, count)| {
        f.detail = json!({
            "count": count,
            "secs": (u.secs * 10.0).round() / 10.0,
            "low_hz": u.low_hz.round(),
            "high_hz": u.high_hz.round(),
        });
        f
    })
}

fn gaps(lines: &[Value]) -> bool {
    lines.iter().any(|l| l["t"] == "gap")
}

/// How much was read, to choose between two attempts.
fn worth(lines: &[Value]) -> usize {
    let one = |l: &Value| match l["t"].as_str() {
        Some("gap") => 0,
        _ => 1 + l["hex"].as_str().map_or(0, str::len),
    };
    lines.iter().map(one).sum()
}

/// A link as it is put together.
struct Link {
    recording: i64,
    start_ns: i64,
    end_ns: i64,
    ends: [String; 2],
    via: Vec<String>,
    wide: bool,
    answered: bool,
    ended: bool,
    sent: Vec<(i64, usize, Option<Vec<u8>>)>,
}

impl Link {
    fn session(self) -> Session {
        let bytes = |who: usize| -> usize {
            let of = self.sent.iter().filter(|s| s.1 == who);
            of.filter_map(|s| s.2.as_ref()).map(Vec::len).sum()
        };
        let mut detail = json!({
            "type": "link",
            "from": self.ends[0],
            "to": self.ends[1],
            "via": self.via,
            "answered": self.answered,
            "ended": self.ended,
            "sent": [bytes(0), bytes(1)],
            "missing": self.sent.iter().filter(|s| s.2.is_none()).count(),
        });
        detail["turns"] = self
            .sent
            .iter()
            .map(|(ns, from, b)| {
                let at = (ns - self.start_ns) as f64 / 1e9;
                match b {
                    Some(b) => json!({ "at": at, "from": from, "hex": hex(b) }),
                    None => json!({ "at": at, "from": from }),
                }
            })
            .collect();
        let mode = if self.wide { "VARA FM wide" } else { "VARA FM" };
        let mut text = self.ends.join(" ");
        let mut said = String::new();
        for (_, _, b) in &self.sent {
            said.push_str(&plain(b.as_deref().unwrap_or(b"\n")));
        }
        let mail = sessions(
            &[],
            &[Stream {
                id: 0,
                modem: mode.into(),
                freq_hz: 0.0,
                start_ns: self.start_ns,
                end_ns: self.end_ns,
                ends: self.ends.clone(),
                sent: self.sent,
            }],
        );
        // Mail is for those who may read mail, so nothing of it goes into
        // the text everyone's search looks through.
        let winlink = !mail.sessions.is_empty();
        detail["winlink"] = winlink.into();
        if !winlink {
            text.push('\n');
            text.extend(said.chars().take(TEXT));
        }
        Session {
            recording: self.recording,
            mode: mode.into(),
            start_ns: self.start_ns,
            end_ns: self.end_ns,
            text: Some(text.trim_end().to_string()),
            detail,
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_vara(tape: &Tape, lines: &[Value], found: &mut Sessions) {
    let mut open: Option<Link> = None;
    for l in lines {
        let pos = (l["at"].as_f64().unwrap_or(0.0).max(0.0) * RATE as f64) as u64;
        let (part, ns) = tape.when(pos);
        let call = |k: &str| l[k].as_str().unwrap_or_default().to_string();
        let bytes = || l["hex"].as_str().map(unhex);
        if let Some(k) = &mut open {
            k.end_ns = k.end_ns.max(ns);
        }
        let one = |detail: Value| {
            let text = ["from", "to"].map(|k| detail[k].as_str().unwrap_or_default());
            Session {
                recording: part.job.recording,
                mode: "VARA FM".into(),
                start_ns: ns,
                end_ns: ns,
                text: Some(text.join(" ").trim().to_string()),
                detail,
            }
        };
        match l["t"].as_str().unwrap_or_default() {
            "connect" => {
                let ends = [call("from"), call("to")];
                // Calling again until it is answered.
                if let Some(k) = &open
                    && k.ends == ends
                    && !k.answered
                    && k.sent.is_empty()
                {
                    continue;
                }
                found.sessions.extend(open.take().map(Link::session));
                let via = l["via"].as_array().into_iter().flatten();
                open = Some(Link {
                    recording: part.job.recording,
                    start_ns: ns,
                    end_ns: ns,
                    ends,
                    via: via.filter_map(|v| Some(v.as_str()?.to_string())).collect(),
                    wide: l["wide"] == true,
                    answered: false,
                    ended: false,
                    sent: Vec::new(),
                });
            }
            "answered" => {
                if let Some(k) = &mut open {
                    k.answered = true;
                    k.wide = l["wide"] == true;
                }
            }
            "data" | "gap" => {
                if let Some(k) = &mut open {
                    k.answered = true;
                    let from = usize::from(call("from") == k.ends[1]);
                    k.sent.push((ns, from, bytes()));
                }
            }
            "end" => {
                if let Some(mut k) = open.take() {
                    k.ended = true;
                    found.sessions.push(k.session());
                }
            }
            "ping" => found.sessions.push(one(
                json!({ "type": "ping", "from": call("from"), "to": call("to") }),
            )),
            "cq" => {
                let from = call("call");
                let same = |s: &&mut Session| {
                    s.detail["type"] == "call" && s.detail["from"] == from.as_str()
                };
                match found.sessions.iter_mut().rev().find(same) {
                    Some(s) => {
                        s.end_ns = ns;
                        s.detail["count"] = (s.detail["count"].as_u64().unwrap_or(1) + 1).into();
                    }
                    None => {
                        let call = json!({ "type": "call", "from": from, "count": 1 });
                        found.sessions.push(one(call));
                    }
                }
            }
            "packet" => {
                let b = bytes().unwrap_or_default();
                found.packets.extend(packet(part, ns, &b, "VARA FM"));
            }
            _ => {}
        }
    }
    found.sessions.extend(open.map(Link::session));
}

fn packet(part: &Part, time_ns: i64, raw: &[u8], modem: &str) -> Option<PacketRow> {
    let f = Frame::parse(raw)?;
    // Anything parses as an address; calls are letters and digits.
    let call = |c: &str| {
        let base = c.split('-').next().unwrap_or_default();
        !base.is_empty()
            && base
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    };
    (call(&f.source) && call(&f.dest)).then(|| PacketRow {
        id: 0,
        time_ns,
        freq_hz: part.job.freq_hz,
        channel: part.channel.clone(),
        source: f.source.clone(),
        dest: f.dest.clone(),
        path: f.path.join(","),
        text: f.tnc2(),
        frame: Kind::of(f.control).label(),
        modem: Some(modem.into()),
        raw: f.raw.clone(),
    })
}

fn read_modem73(tape: &Tape, frames: &[(u64, Vec<u8>)], found: &mut Sessions) {
    let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
        return;
    };
    let mut other = Vec::new();
    for (pos, raw) in frames {
        let (part, ns) = tape.when(*pos);
        match packet(part, ns, raw, "Modem73") {
            Some(p) => found.packets.push(p),
            None => other.push(hex(raw)),
        }
    }
    let heard: Vec<Heard> = found
        .packets
        .iter()
        .map(|p| Heard {
            id: 0,
            time_ns: p.time_ns,
            freq_hz: p.freq_hz,
            raw: p.raw.clone(),
            modem: p.modem.clone(),
        })
        .collect();
    let mut stations: Vec<&str> = Vec::new();
    for p in &found.packets {
        for c in [&p.source, &p.dest] {
            if !stations.contains(&c.as_str()) {
                stations.push(c);
            }
        }
    }
    let (part, start_ns) = tape.when(first.0);
    found.sessions.push(Session {
        recording: part.job.recording,
        mode: "Modem73".into(),
        start_ns,
        end_ns: tape.when(last.0).1,
        text: Some(stations.join(" ")),
        detail: json!({
            "type": "packets",
            "count": found.packets.len(),
            "stations": stations,
            "other": other,
            "winlink": !sessions(&heard, &[]).sessions.is_empty(),
        }),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use scanner_store::data::Job;

    const S: i64 = 1_000_000_000;

    fn part(id: i64, start_s: i64, secs: i64) -> Part {
        Part {
            job: Job {
                recording: id,
                wav_path: format!("{id}.wav"),
                start_ns: start_s * S,
                end_ns: (start_s + secs) * S,
                freq_hz: 144.96e6,
                audio_rate: 8000,
            },
            channel: Some("Winlink".into()),
        }
    }

    fn lines(s: &str) -> Vec<Value> {
        s.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_tape_knows_when_and_where_it_is() {
        // 5 s, a pause of 20 s kept as 2, then 5 s more.
        let parts = [part(1, 100, 5), part(2, 125, 5)];
        let t = Tape::new(Path::new("."), &parts);
        let at = |s: f64| {
            let (p, ns) = t.when((s * RATE as f64) as u64);
            (p.job.recording, ns as f64 / 1e9)
        };
        assert_eq!(at(1.5), (1, 101.5));
        assert_eq!(at(6.0), (1, 105.0), "in the pause");
        assert_eq!(at(7.5), (2, 125.5));
        assert_eq!(at(99.0), (2, 130.0));
    }

    #[test]
    fn a_link_becomes_one_session() {
        let parts = [part(1, 100, 5), part(2, 125, 5)];
        let tape = Tape::new(Path::new("."), &parts);
        let mut f = Sessions::default();
        let l = r#"{"t":"cq","at":0.1,"call":"K7X"}
{"t":"cq","at":0.5,"call":"K7X"}
{"t":"connect","at":1.0,"from":"N0CALL","to":"W1AW","via":[],"wide":true}
{"t":"connect","at":3.0,"from":"N0CALL","to":"W1AW","via":[],"wide":true}
{"t":"answered","at":4.0,"wide":false}
{"t":"data","at":7.5,"from":"W1AW","hex":"48690d0a"}
{"t":"gap","at":8.0,"from":"N0CALL"}
{"t":"end","at":9.0}
{"t":"connect","at":9.5,"from":"K7X","to":"N7Y","via":["W7Z"],"wide":false}"#;
        read_vara(&tape, &lines(l), &mut f);
        let kinds: Vec<_> = f.sessions.iter().map(|s| &s.detail["type"]).collect();
        assert_eq!(kinds, ["call", "link", "link"]);
        assert_eq!(f.sessions[0].detail["count"], 2);
        let s = &f.sessions[1];
        assert_eq!((s.mode.as_str(), s.recording), ("VARA FM", 1));
        assert_eq!((s.start_ns, s.end_ns), (101 * S, 127 * S));
        assert_eq!(s.text.as_deref(), Some("N0CALL W1AW\nHi"));
        assert_eq!(s.detail["sent"], json!([0, 4]));
        assert_eq!(s.detail["missing"], 1);
        assert_eq!(s.detail["ended"], true);
        assert_eq!(s.detail["winlink"], false);
        assert_eq!(
            s.detail["turns"],
            json!([{ "at": 24.5, "from": 1, "hex": "48690d0a" }, { "at": 25.0, "from": 0 }])
        );
        let s = &f.sessions[2];
        assert_eq!((s.recording, &s.detail["answered"]), (2, &json!(false)));
        assert_eq!(s.detail["via"], json!(["W7Z"]));
    }

    #[test]
    fn mail_stays_out_of_the_text() {
        let parts = [part(1, 100, 30)];
        let tape = Tape::new(Path::new("."), &parts);
        let mut f = Sessions::default();
        let l = format!(
            r#"{{"t":"connect","at":1.0,"from":"N0CALL","to":"W1AW","via":[],"wide":false}}
{{"t":"data","at":7.5,"from":"W1AW","hex":"{}"}}"#,
            hex(b"[WL2K-5.0-B2FWIHJM$]\r;PM: N0CALL ABC 1 K7X Secret\r")
        );
        read_vara(&tape, &lines(&l), &mut f);
        assert_eq!(f.sessions[0].text.as_deref(), Some("N0CALL W1AW"));
        assert_eq!(f.sessions[0].detail["winlink"], true);
    }

    #[test]
    fn modem73_frames_become_packets() {
        let parts = [part(1, 100, 30)];
        let tape = Tape::new(Path::new("."), &parts);
        let mut raw = Vec::new();
        for (i, c) in ["W1AW", "N0CALL"].iter().enumerate() {
            raw.extend(format!("{c:<6}").bytes().map(|c| c << 1));
            raw.push(0x60 | i as u8);
        }
        raw.push(0x3f);
        let at = |s: u64| s * RATE as u64;
        let mut f = Sessions::default();
        read_modem73(&tape, &[(at(3), raw), (at(4), vec![1, 2, 3])], &mut f);
        assert_eq!(f.packets.len(), 1);
        let p = &f.packets[0];
        assert_eq!((p.source.as_str(), p.time_ns), ("N0CALL", 103 * S));
        assert_eq!(p.frame.as_deref(), Some("connect"));
        assert_eq!(p.modem.as_deref(), Some("Modem73"));
        let d = &f.sessions[0].detail;
        assert_eq!((&d["count"], &d["other"]), (&json!(1), &json!(["010203"])));
        assert_eq!(d["stations"], json!(["N0CALL", "W1AW"]));
    }

    /// The whole way, with the real programs on audio they were made with:
    ///
    ///     VARA_DECODE=... MODEM73=... SESSION_AUDIO=folder cargo test -- --ignored
    ///
    /// with `vara.wav` and `modem73.wav` in the folder, each a session of a
    /// station logging in to a gateway.
    #[test]
    #[ignore = "needs the modem programs and audio"]
    fn the_programs_read_real_audio() {
        let var = |k: &str| std::path::PathBuf::from(std::env::var(k).unwrap());
        let dir = var("SESSION_AUDIO");
        let programs = Programs {
            vara: Some(var("VARA_DECODE")),
            modem73: Some(var("MODEM73")),
            modem73_speed: 4.0,
        };
        for mode in ["vara", "modem73"] {
            let (rate, x) = scanner_store::wav::read(&dir.join(format!("{mode}.wav"))).unwrap();
            let mut p = part(1, 100, (x.len() / rate as usize) as i64);
            p.job.wav_path = format!("{mode}.wav");
            let is_vara = crate::ofdm::is_vara(&x, rate);
            assert_eq!(is_vara, mode == "vara");
            let stop = AtomicBool::new(false);
            let f = decode(&dir, &[p], is_vara, &programs, &stop).unwrap();
            assert_eq!(f.sessions.len(), 1);
            let d = &f.sessions[0].detail;
            eprintln!("{mode}: {d:.300}");
            assert_eq!(d["winlink"], true);
            assert_eq!(f.packets.is_empty(), is_vara);
        }
    }
}
