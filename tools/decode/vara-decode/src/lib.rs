//! Follows VARA FM links in recorded audio.
//!
//! Data frames don't say who sent them, and can only be read with a key made
//! from the answering station's call. Both come from the call that opens the
//! link, so a link whose opening wasn't recorded can't be read.

use xara_arq::fm::broadcast::{Reassembler, Received};
use xara_arq::kiss::Command;
use xara_arq::textcomp;
use xara_phy::call::call_hash;
use xara_phy::fm::ctrl::code::{
    ACK_FIRST_ONLY, ACK_SECOND_ONLY, BREAK, CONNECT_REPLY_NARROW, CONNECT_REPLY_WIDE, GO_AHEAD,
    NACK, QRT,
};
use xara_phy::fm::ctrl::{Codebook, Side};
use xara_phy::fm::frame::{Kind, Record0, parse_data};
use xara_phy::fm::level::{FmBandwidth, Record};
use xara_phy::fm::rx::receiver::{Event, Receiver, Transmission};

/// The sample rate this reads.
pub const FS: u32 = 48_000;

/// Something read from the audio. Times are seconds from its start.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    /// A station called another; `wide` is what it asked for.
    Connect {
        at: f64,
        from: String,
        to: String,
        via: Vec<String>,
        wide: bool,
    },
    /// The called station answered.
    Answered { at: f64, wide: bool },
    /// Bytes one station sent the other.
    Data {
        at: f64,
        from: String,
        bytes: Vec<u8>,
    },
    /// A frame arrived damaged and the other station accepted it, so some of
    /// what `from` sent is missing here.
    Gap { at: f64, from: String },
    /// The link was closed.
    End { at: f64 },
    /// A station tested whether another hears it.
    Ping { at: f64, from: String, to: String },
    /// A general call.
    Cq { at: f64, call: String },
    /// An AX.25 packet sent to everyone.
    Packet { at: f64, bytes: Vec<u8> },
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A call as a JSON string. Calls are plain ASCII; anything else is noise.
fn quoted(call: &str) -> String {
    let plain: String = call
        .chars()
        .filter(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\'))
        .collect();
    format!("\"{plain}\"")
}

impl Line {
    pub fn json(&self) -> String {
        match self {
            Line::Connect {
                at,
                from,
                to,
                via,
                wide,
            } => {
                let via: Vec<String> = via.iter().map(|v| quoted(v)).collect();
                format!(
                    r#"{{"t":"connect","at":{at:.2},"from":{},"to":{},"via":[{}],"wide":{wide}}}"#,
                    quoted(from),
                    quoted(to),
                    via.join(",")
                )
            }
            Line::Answered { at, wide } => {
                format!(r#"{{"t":"answered","at":{at:.2},"wide":{wide}}}"#)
            }
            Line::Data { at, from, bytes } => format!(
                r#"{{"t":"data","at":{at:.2},"from":{},"hex":"{}"}}"#,
                quoted(from),
                hex(bytes)
            ),
            Line::Gap { at, from } => {
                format!(r#"{{"t":"gap","at":{at:.2},"from":{}}}"#, quoted(from))
            }
            Line::End { at } => format!(r#"{{"t":"end","at":{at:.2}}}"#),
            Line::Ping { at, from, to } => format!(
                r#"{{"t":"ping","at":{at:.2},"from":{},"to":{}}}"#,
                quoted(from),
                quoted(to)
            ),
            Line::Cq { at, call } => {
                format!(r#"{{"t":"cq","at":{at:.2},"call":{}}}"#, quoted(call))
            }
            Line::Packet { at, bytes } => {
                format!(r#"{{"t":"packet","at":{at:.2},"hex":"{}"}}"#, hex(bytes))
            }
        }
    }
}

/// One transmission's one or two frames, waiting for the reply that says
/// which of them the other station accepted. `None` is one not read here.
struct Sent {
    at: f64,
    frames: Vec<Option<Vec<u8>>>,
}

struct Link {
    calls: [String; 2],
    vias: bool,
    /// Whether text on this link is compressed.
    text: bool,
    /// Who is sending: 0 the caller, 1 the station it called.
    talker: usize,
    /// The turn changed and nothing was sent since. A turn passes with two
    /// signals, one from each station, and either may be missed.
    passed: bool,
    sent: Option<Sent>,
    /// A second frame accepted before its first, which is sent again next.
    held: Option<Vec<u8>>,
    /// What was last taken without hearing whether the other station did, as
    /// its place in `out`.
    unsure: Option<usize>,
}

pub struct Decoder {
    rx: Receiver,
    broadcasts: Reassembler,
    link: Option<Link>,
    out: Vec<Line>,
}

/// Every kind of frame a link can carry.
fn records(bw: FmBandwidth) -> Vec<Record> {
    let mut v = vec![
        Record::Connect,
        Record::Broadcast,
        Record::Short,
        Record::Start,
    ];
    v.extend((1..=bw.num_levels()).filter_map(Record::from_index));
    v
}

fn secs(t: i64) -> f64 {
    t as f64 / xara_phy::fm::rx::FS6
}

impl Default for Decoder {
    fn default() -> Self {
        // Opening calls and broadcasts need no key, and are the same in
        // wide and narrow links.
        let rx = Receiver::new(
            FmBandwidth::Narrow,
            0,
            &[Record::Connect, Record::Broadcast],
            1,
        );
        Self {
            rx,
            broadcasts: Reassembler::default(),
            link: None,
            out: Vec::new(),
        }
    }
}

/// The time constant of the de-emphasis receivers apply to FM voice.
const DEEMPHASIS: f64 = 530e-6;

/// Audio as it was before a receiver turned its high tones down, which costs
/// the faster rates their margin over the noise.
pub fn undo_deemphasis(audio: impl Iterator<Item = f64>) -> impl Iterator<Item = f64> {
    let mut before = 0.0;
    audio.map(move |x| {
        let y = x + DEEMPHASIS * f64::from(FS) * (x - before);
        before = x;
        y / 8.0
    })
}

impl Decoder {
    /// Everything read from `audio` ([`FS`], ±1).
    pub fn decode(audio: impl Iterator<Item = f64>) -> Vec<Line> {
        let mut d = Self::default();
        let mut block = Vec::with_capacity(480);
        // A little silence lets the last frame through.
        for x in audio.chain(std::iter::repeat_n(0.0, FS as usize)) {
            block.push(x);
            if block.len() == 480 {
                for e in d.rx.feed(&block) {
                    d.on(e);
                }
                block.clear();
            }
        }
        for e in d.rx.flush() {
            d.on(e);
        }
        d.settle(None);
        d.out
    }

    fn on(&mut self, e: Event) {
        match e {
            Event::Tx(t) => match t.record {
                Record::Connect => self.on_connect(&t),
                Record::Broadcast => self.on_broadcast(&t),
                _ => self.on_data(&t),
            },
            Event::Ctrl(c) => self.on_ctrl(secs(c.det.t_end), c.det.code),
            Event::Frame(_) => {}
        }
    }

    fn on_connect(&mut self, t: &Transmission) {
        let at = secs(t.t_end);
        let Some(r) = t
            .frames
            .iter()
            .find(|f| f.ok)
            .and_then(|f| Record0::parse(&f.bytes))
        else {
            return;
        };
        let (from, to) = (r.source.to_ascii_uppercase(), r.target.to_ascii_uppercase());
        if from.is_empty() || to.is_empty() {
            return;
        }
        match r.kind {
            Kind::Ping => self.out.push(Line::Ping { at, from, to }),
            Kind::Connect => {
                self.settle(None);
                let via: Vec<String> = [&r.via1, &r.via2]
                    .into_iter()
                    .filter(|v| !v.is_empty())
                    .map(|v| v.to_ascii_uppercase())
                    .collect();
                self.out.push(Line::Connect {
                    at,
                    from: from.clone(),
                    to: to.clone(),
                    via: via.clone(),
                    wide: r.wide,
                });
                self.rx.set_key(call_hash(to.as_bytes()));
                self.width(r.wide);
                let codes: Vec<u32> = (1..=24).collect();
                let book = Codebook::for_link(from.as_bytes(), to.as_bytes());
                self.rx.set_ctrl(Side::Source, Some(book), &codes);
                self.link = Some(Link {
                    calls: [from, to],
                    vias: !via.is_empty(),
                    text: r.compression == 1,
                    // The station that was called sends first.
                    talker: 1,
                    passed: true,
                    sent: None,
                    held: None,
                    unsure: None,
                });
            }
            Kind::Reply | Kind::AutoTune => {}
        }
    }

    fn width(&mut self, wide: bool) {
        let bw = if wide {
            FmBandwidth::Wide
        } else {
            FmBandwidth::Narrow
        };
        self.rx.set_bandwidth(bw);
        self.rx.expect(&records(bw), Some(1));
    }

    fn on_data(&mut self, t: &Transmission) {
        // A new transmission without a reply heard in between.
        self.settle(None);
        let Some(link) = &mut self.link else { return };
        link.passed = false;
        let frames = t
            .frames
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let d =
                    f.ok.then(|| parse_data(t.record, &f.bytes, link.vias))
                        .flatten()?;
                if link.text && i == 0 && d.control.compressed {
                    textcomp::decompress(&d.data).map(|d| d.0)
                } else {
                    Some(d.data)
                }
            })
            .collect();
        link.sent = Some(Sent {
            at: secs(t.t_end),
            frames,
        });
    }

    fn on_ctrl(&mut self, at: f64, code: u32) {
        self.settle(Some(code));
        let Some(link) = &mut self.link else { return };
        match code {
            CONNECT_REPLY_NARROW | CONNECT_REPLY_WIDE => {
                let wide = code == CONNECT_REPLY_WIDE;
                self.width(wide);
                self.out.push(Line::Answered { at, wide });
            }
            GO_AHEAD | BREAK if !link.passed => {
                link.talker ^= 1;
                link.passed = true;
                link.unsure = None;
                link.held = None;
            }
            QRT => {
                self.link = None;
                self.out.push(Line::End { at });
            }
            _ => {}
        }
    }

    /// Takes the frames the other station accepted, going by its reply.
    fn settle(&mut self, reply: Option<u32>) {
        let Some(link) = &mut self.link else { return };
        let Some(Sent { at, mut frames }) = link.sent.take() else {
            return;
        };
        match reply {
            Some(NACK) => return,
            Some(ACK_FIRST_ONLY) => frames.truncate(1),
            Some(ACK_SECOND_ONLY) => {
                link.held = frames.into_iter().nth(1).flatten();
                return;
            }
            _ => {}
        }
        if let Some(held) = link.held.take() {
            frames.insert(1.min(frames.len()), Some(held));
        }
        let from = link.calls[link.talker].clone();
        let mut before = link.unsure.take();
        for f in frames {
            match f {
                None => self.out.push(Line::Gap {
                    at,
                    from: from.clone(),
                }),
                Some(d) if d.is_empty() => {}
                Some(d) => {
                    // The same again, or less of it at a slower rate: the
                    // other station hadn't taken it.
                    if let Some(Line::Data { bytes, .. }) =
                        before.take().and_then(|i| self.out.get_mut(i))
                        && bytes.starts_with(&d)
                    {
                        *bytes = d;
                    } else {
                        self.out.push(Line::Data {
                            at,
                            from: from.clone(),
                            bytes: d,
                        });
                    }
                    if reply.is_none() {
                        link.unsure = Some(self.out.len() - 1);
                    }
                }
            }
        }
    }

    fn on_broadcast(&mut self, t: &Transmission) {
        let at = secs(t.t_end);
        for f in t.frames.iter().filter(|f| f.ok) {
            match self.broadcasts.push(&f.bytes) {
                Some(Received::Cq(cq)) => self.out.push(Line::Cq { at, call: cq.call }),
                Some(Received::Kiss(Command::Ax25, bytes)) => {
                    self.out.push(Line::Packet { at, bytes });
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xara_phy::fm::ctrl::code::{ACK_STAY, IDLE};
    use xara_phy::fm::ctrl::frame_audio;
    use xara_phy::fm::frame::{Trailer, build_data};
    use xara_phy::fm::tx::{Modulator, TxOptions};

    const CALLER: &str = "N0CALL";
    const CALLED: &str = "N1CALL";

    /// A link's audio, one transmission after another.
    struct Air {
        modulator: Modulator,
        audio: Vec<f64>,
        seed: u32,
    }

    impl Air {
        fn new() -> Self {
            let mut a = Air {
                modulator: Modulator::new(FmBandwidth::Narrow),
                audio: vec![0.0; 12_000],
                seed: 7,
            };
            let r = Record0::connect(CALLER, CALLED, "", "", true, false)
                .to_bytes()
                .unwrap();
            a.send(Record::Connect, 0, &r, 21);
            a.ctrl(CONNECT_REPLY_NARROW);
            a.ctrl(GO_AHEAD);
            a
        }

        fn send(&mut self, record: Record, key: u32, frame: &[u8], lead: usize) {
            let seed = &mut self.seed;
            let mut random = |n: u32| {
                *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if n == 0 { 0 } else { *seed % n }
            };
            let o = TxOptions {
                drive_db: -5.0,
                pre_signal: false,
            };
            let t = self
                .modulator
                .transmission(record, key, &[frame], lead, o, &mut random);
            self.audio.extend(t);
            self.audio.extend(std::iter::repeat_n(0.0, 12_000));
        }

        fn data(&mut self, text: &str) {
            let record = Record::from_index(2).unwrap();
            let len = FmBandwidth::Narrow.level(record).frame_bytes();
            let t = Trailer {
                lead_report: 1,
                level: 0,
                chain_snr: None,
            };
            let frame = build_data(record, len, text.as_bytes(), false, 3, false, t);
            self.send(record, call_hash(CALLED.as_bytes()), &frame, 2);
        }

        fn ctrl(&mut self, code: u32) {
            let book = Codebook::for_link(CALLER.as_bytes(), CALLED.as_bytes());
            self.audio.extend(frame_audio(&book, code, 2, -5.0));
            self.audio.extend(std::iter::repeat_n(0.0, 12_000));
        }

        /// Who said what, and how it went on.
        fn heard(self) -> Vec<String> {
            Decoder::decode(self.audio.into_iter())
                .into_iter()
                .map(|l| match l {
                    Line::Data { from, bytes, .. } => {
                        format!("{from}: {}", String::from_utf8(bytes).unwrap())
                    }
                    Line::Connect { from, to, .. } => format!("{from} calls {to}"),
                    Line::Answered { .. } => "answered".into(),
                    Line::End { .. } => "end".into(),
                    l => format!("{l:?}"),
                })
                .collect()
        }
    }

    #[test]
    fn a_link_is_read_with_who_sent_what() {
        let mut a = Air::new();
        a.data("WELCOME");
        a.ctrl(BREAK);
        a.ctrl(GO_AHEAD);
        a.data("HELLO");
        a.ctrl(BREAK);
        // The answer to that wasn't heard.
        a.data("BYE");
        a.ctrl(IDLE);
        a.ctrl(QRT);
        assert_eq!(
            a.heard(),
            [
                "N0CALL calls N1CALL",
                "answered",
                "N1CALL: WELCOME",
                "N0CALL: HELLO",
                "N1CALL: BYE",
                "end"
            ]
        );
    }

    #[test]
    fn what_the_other_station_refused_is_not_read_twice() {
        let mut a = Air::new();
        a.data("ONE");
        a.ctrl(NACK);
        a.data("ONE");
        a.ctrl(ACK_STAY);
        // Really sent twice.
        a.data("ONE");
        a.ctrl(ACK_STAY);
        // Sent again after a reply that wasn't heard.
        a.data("TWO");
        a.data("TWO");
        a.ctrl(BREAK);
        let got = a.heard();
        assert_eq!(got[2..], ["N1CALL: ONE", "N1CALL: ONE", "N1CALL: TWO"]);
    }

    #[test]
    fn lines_are_json() {
        let l = Line::Data {
            at: 1.5,
            from: "N0CALL".into(),
            bytes: vec![1, 0xab],
        };
        assert_eq!(
            l.json(),
            r#"{"t":"data","at":1.50,"from":"N0CALL","hex":"01ab"}"#
        );
        assert_eq!(quoted("N\"0\n"), "\"N0\"");
    }
}
