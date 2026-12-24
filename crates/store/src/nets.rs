//! Nets: scheduled gatherings on a frequency, and what was heard of them.
//!
//! A [`Schedule`] says when and where a net meets, in local time.
//! [`sessions`] lines up what was recorded each time it was due, and
//! [`find`] looks for schedules nobody has written down: a channel that is
//! busy at the same time on the same weekday, week after week.
//!
//! [`conversations`] are the single ones long enough to be a net.
//!
//! All are pure functions of the recordings. The nets someone has named
//! are kept in the settings database (see [`crate::settings`]).

use crate::qso::{self, Call, Take};
use jiff::tz::TimeZone;
use jiff::{Timestamp, civil};
use std::collections::{BTreeMap, HashMap, HashSet};

const S: i64 = 1_000_000_000;
const MIN: i64 = 60 * S;
/// Overs further apart than this are different conversations. A net leaves
/// longer pauses than a chat while net control writes down check-ins.
const PAUSE_NS: i64 = 6 * MIN;
/// How early a net may open, and how far past its usual length it's followed.
const EARLY_NS: i64 = 5 * MIN;
const LATE_NS: i64 = 15 * MIN;

/// A recording as the net search sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Over {
    pub call: Call,
    /// The talkgroup of a DMR call.
    pub talkgroup: Option<i64>,
}

/// When and where a net meets.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Schedule {
    /// Weekdays, one bit each: Monday is 1, Sunday is 64.
    pub days: u8,
    /// Minutes after local midnight.
    pub start_min: u16,
    /// The usual length.
    pub minutes: u16,
    /// Every frequency that carries it (Hz): linked repeaters, inputs.
    pub freqs: Vec<i64>,
    /// Only this DMR talkgroup.
    #[serde(default)]
    pub talkgroup: Option<i64>,
}

/// What was heard one time a net was due.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Heard {
    /// A conversation.
    Yes,
    /// A few overs.
    Little,
    /// Nothing, though the scanner was recording.
    No,
    /// The scanner recorded nothing on any channel around then.
    Off,
}

/// One time a net was due.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    /// When it was due to start.
    pub due_ns: i64,
    pub heard: Heard,
    /// The first and last of what was heard (the due time when nothing was).
    pub start_ns: i64,
    pub end_ns: i64,
    pub talk_secs: f64,
    /// Oldest first; the same over on several frequencies is one take.
    pub takes: Vec<Take>,
}

fn channel(freq_hz: f64) -> i64 {
    (freq_hz / 2500.0).round() as i64
}

fn end_ns(c: &Call) -> i64 {
    c.start_ns + (c.secs * 1e9) as i64
}

fn local(tz: &TimeZone, ns: i64) -> civil::DateTime {
    let ts = Timestamp::from_nanosecond(ns as i128).unwrap_or(Timestamp::UNIX_EPOCH);
    tz.to_datetime(ts)
}

fn day_bit(d: civil::Date) -> u8 {
    1 << d.weekday().to_monday_zero_offset()
}

/// Overs that start in `[from, to)`, of a list sorted by start.
fn between(overs: &[Over], from: i64, to: i64) -> &[Over] {
    let a = overs.partition_point(|o| o.call.start_ns < from);
    let b = overs.partition_point(|o| o.call.start_ns < to);
    &overs[a..b.max(a)]
}

impl Schedule {
    /// Whether a recording on this frequency (and talkgroup) can be the net.
    pub fn carries(&self, freq_hz: f64, talkgroup: Option<i64>) -> bool {
        self.freqs
            .iter()
            .any(|&f| channel(f as f64) == channel(freq_hz))
            && (self.talkgroup.is_none() || self.talkgroup == talkgroup)
    }

    fn len_ns(&self) -> i64 {
        i64::from(self.minutes) * MIN
    }

    /// The times it is due in `[from, to)`, oldest first.
    pub fn due(&self, tz: &TimeZone, from: i64, to: i64) -> Vec<i64> {
        let mut out = Vec::new();
        let mut day = local(tz, from).date();
        let last = local(tz, to).date();
        let (h, m) = (self.start_min / 60, self.start_min % 60);
        while day <= last {
            if self.days & day_bit(day) != 0
                && let Ok(z) = day.at(h as i8, m as i8, 0, 0).to_zoned(tz.clone())
            {
                let ns = z.timestamp().as_nanosecond() as i64;
                if ns >= from && ns < to {
                    out.push(ns);
                }
            }
            let Ok(next) = day.tomorrow() else { break };
            day = next;
        }
        out
    }

    /// The due time whose session, by the net's usual length, `at` falls in.
    pub fn during(&self, tz: &TimeZone, at: i64) -> Option<i64> {
        self.due(tz, at - self.len_ns() + 1, at + EARLY_NS + 1)
            .pop()
    }

    /// Whether this one and `o` could be the same net: a channel and a time
    /// in common (days aside).
    pub fn like(&self, o: &Schedule) -> bool {
        let shared = self.freqs.iter().any(|&a| {
            o.freqs
                .iter()
                .any(|&b| channel(a as f64) == channel(b as f64))
        });
        let (a, b) = (i32::from(self.start_min), i32::from(o.start_min));
        shared
            && (self.talkgroup.is_none() || o.talkgroup.is_none() || self.talkgroup == o.talkgroup)
            && a < b + i32::from(o.minutes).max(35)
            && b < a + i32::from(self.minutes).max(35)
    }
}

/// What was heard each time `s` was due in `[from, to)`, newest first.
/// `overs` is sorted by start; times before its first one are left out.
pub fn sessions(overs: &[Over], s: &Schedule, tz: &TimeZone, from: i64, to: i64) -> Vec<Session> {
    let Some(oldest) = overs.first().map(|o| o.call.start_ns) else {
        return Vec::new();
    };
    let freqs: Vec<f64> = s.freqs.iter().map(|&f| f as f64).collect();
    let params = qso::Params {
        gap_secs: 1e6,
        auto_link: 0,
        links: freqs
            .iter()
            .enumerate()
            .flat_map(|(i, &a)| freqs[i + 1..].iter().map(move |&b| (a, b)))
            .collect(),
        ..Default::default()
    };
    let mut out: Vec<Session> = s
        .due(tz, from.max(oldest), to)
        .into_iter()
        .map(|due| {
            let end = due + s.len_ns();
            let mut calls: Vec<Call> = Vec::new();
            let mut quiet_from = i64::MIN;
            for o in between(overs, due - EARLY_NS, end + LATE_NS) {
                if !s.carries(o.call.freq_hz, o.talkgroup) {
                    continue;
                }
                // Another conversation after the net's time isn't the net.
                if o.call.start_ns >= end && o.call.start_ns > quiet_from.saturating_add(PAUSE_NS) {
                    break;
                }
                quiet_from = quiet_from.max(end_ns(&o.call));
                calls.push(o.call.clone());
            }
            let group = qso::group(&calls, &params).pop();
            let heard = match &group {
                Some(g) if g.voice_takes >= 5 && g.talk_secs >= 120.0 => Heard::Yes,
                Some(_) => Heard::Little,
                None if recording(overs, due, end) => Heard::No,
                None => Heard::Off,
            };
            match group {
                Some(g) => Session {
                    due_ns: due,
                    heard,
                    start_ns: g.start_ns,
                    end_ns: g.end_ns,
                    talk_secs: g.talk_secs,
                    takes: g.takes,
                },
                None => Session {
                    due_ns: due,
                    heard,
                    start_ns: due,
                    end_ns: due,
                    talk_secs: 0.0,
                    takes: Vec::new(),
                },
            }
        })
        .collect();
    out.reverse();
    out
}

/// Whether the scanner recorded anything, on any channel, within half an
/// hour of this stretch.
fn recording(overs: &[Over], from: i64, to: i64) -> bool {
    !between(overs, from - 30 * MIN, to + 30 * MIN).is_empty()
}

/// What makes a half hour look like a net, and how often it has to.
const MIN_OVERS: usize = 10;
const MIN_TALK: f64 = 240.0;
const MIN_WEEKS: usize = 3;
const MIN_SHARE: f64 = 0.75;
/// A net is looked for from just before each half hour to 25 min after.
const MARK_NS: i64 = 30 * MIN;
const BEFORE_NS: i64 = 2 * MIN;
const WINDOW_NS: i64 = 27 * MIN;
/// Longer than this isn't a net but a busy channel.
const MAX_MARKS: u16 = 8;

/// A channel and talkgroup.
type Place = (i64, Option<i64>);
/// A weekday bit and minutes after midnight.
type Slot = (u8, u16);

/// Schedules that look like nets: a channel in conversation at the same half
/// hour of the same weekday in at least three weeks, and three in four of
/// those the scanner was recording then. Channels that carried the same
/// overs are one net, and so are days with the same place and time. `overs`
/// is sorted by start.
pub fn find(overs: &[Over], tz: &TimeZone, now: i64) -> Vec<Schedule> {
    let Some(oldest) = overs.first().map(|o| o.call.start_ns) else {
        return Vec::new();
    };
    // Overs by the half hour they fall in, and place.
    let mut halves: HashMap<(i64, Place), Vec<&Call>> = HashMap::new();
    let mut freq_of: HashMap<i64, HashMap<i64, usize>> = HashMap::new();
    for o in overs.iter().filter(|o| !o.call.id_only) {
        let c = &o.call;
        let mark = (c.start_ns + BEFORE_NS).div_euclid(MARK_NS) * MARK_NS;
        if c.start_ns + BEFORE_NS - mark < WINDOW_NS {
            let ch = channel(c.freq_hz);
            halves.entry((mark, (ch, o.talkgroup))).or_default().push(c);
            *freq_of
                .entry(ch)
                .or_default()
                .entry(c.freq_hz.round() as i64)
                .or_default() += 1;
        }
    }
    halves.retain(|_, calls| long_enough(calls));

    let slot_of = |mark: i64| -> Slot {
        let t = local(tz, mark);
        (day_bit(t.date()), t.hour() as u16 * 60 + t.minute() as u16)
    };
    // How many weeks the scanner was recording at each slot.
    let mut weeks: HashMap<Slot, usize> = HashMap::new();
    let mut mark = oldest.div_euclid(MARK_NS) * MARK_NS + MARK_NS;
    while mark + WINDOW_NS <= now {
        if recording(overs, mark, mark + MARK_NS) {
            *weeks.entry(slot_of(mark)).or_default() += 1;
        }
        mark += MARK_NS;
    }
    let mut slots: BTreeMap<Slot, HashMap<Place, HashSet<i64>>> = BTreeMap::new();
    for &(mark, place) in halves.keys() {
        slots
            .entry(slot_of(mark))
            .or_default()
            .entry(place)
            .or_default()
            .insert(mark);
    }

    // The places busy at each slot week after week, copies joined.
    let mut busy: Vec<(Slot, Option<i64>, HashSet<i64>)> = Vec::new();
    for (slot, places) in &slots {
        let recorded = weeks.get(slot).copied().unwrap_or(0).max(1);
        let regular = |marks: &HashSet<i64>| {
            marks.len() >= MIN_WEEKS && marks.len() as f64 >= MIN_SHARE * recorded as f64
        };
        let mut found: Vec<&Place> = places
            .iter()
            .filter(|(_, m)| regular(m))
            .map(|(p, _)| p)
            .collect();
        found.sort();
        let mut done: HashSet<Place> = HashSet::new();
        for &&a in &found {
            if !done.insert(a) {
                continue;
            }
            let mut chans = HashSet::from([a.0]);
            for (&b, marks) in places {
                if b.1 != a.1 || done.contains(&b) {
                    continue;
                }
                let common: Vec<i64> = marks.intersection(&places[&a]).copied().collect();
                let copies = common
                    .iter()
                    .filter(|&&m| same(&halves[&(m, a)], &halves[&(m, b)]))
                    .count();
                if copies > 0 && 2 * copies >= common.len() {
                    chans.insert(b.0);
                    done.insert(b);
                }
            }
            busy.push((*slot, a.1, chans));
        }
    }

    // Half hours in a row are one net; so are days alike.
    struct Run {
        day: u8,
        start: u16,
        marks: u16,
        talkgroup: Option<i64>,
        chans: HashSet<i64>,
    }
    let mut runs: Vec<Run> = Vec::new();
    for ((day, min), talkgroup, chans) in busy {
        let before = runs.iter_mut().find(|r| {
            r.day == day
                && r.talkgroup == talkgroup
                && r.start + r.marks * 30 == min
                && !r.chans.is_disjoint(&chans)
        });
        match before {
            Some(r) => {
                r.marks += 1;
                r.chans.extend(chans);
            }
            None => runs.push(Run {
                day,
                start: min,
                marks: 1,
                talkgroup,
                chans,
            }),
        }
    }
    let mut nets: Vec<Run> = Vec::new();
    for r in runs.into_iter().filter(|r| r.marks <= MAX_MARKS) {
        let alike = nets.iter_mut().find(|n| {
            n.start == r.start && n.talkgroup == r.talkgroup && !n.chans.is_disjoint(&r.chans)
        });
        match alike {
            Some(n) => {
                n.day |= r.day;
                n.marks = n.marks.max(r.marks);
                n.chans.extend(r.chans);
            }
            None => nets.push(r),
        }
    }
    let mut out: Vec<Schedule> = nets
        .into_iter()
        .map(|n| {
            let mut freqs: Vec<i64> = n
                .chans
                .iter()
                .filter_map(|c| {
                    let seen = freq_of.get(c)?;
                    seen.iter().max_by_key(|&(f, k)| (*k, -*f)).map(|(&f, _)| f)
                })
                .collect();
            freqs.sort();
            let mut s = Schedule {
                days: n.day,
                start_min: n.start,
                minutes: n.marks * 30,
                freqs,
                talkgroup: n.talkgroup,
            };
            s.minutes = usual_minutes(overs, &s, tz, oldest, now);
            s
        })
        .collect();
    out.sort_by_key(|s| (s.days.trailing_zeros(), s.start_min, s.freqs.clone()));
    out
}

/// Whether this is as much talk as a net has.
fn long_enough(calls: &[&Call]) -> bool {
    let mut secs: Vec<f64> = calls.iter().map(|c| c.secs).collect();
    secs.sort_by(f64::total_cmp);
    // Packets and IDs make many short ones.
    secs.len() >= MIN_OVERS && secs.iter().sum::<f64>() >= MIN_TALK && secs[secs.len() / 2] > 2.0
}

/// A long conversation on one channel, and its copies on others.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    /// Hz: where most of it was heard, then the others.
    pub freqs: Vec<i64>,
    pub talkgroup: Option<i64>,
    pub start_ns: i64,
    pub end_ns: i64,
    pub talk_secs: f64,
    /// Its recordings on the first frequency, and on the others.
    pub ids: Vec<i64>,
    pub copies: Vec<i64>,
}

impl Conversation {
    /// When a net in this conversation would have opened, and whether that
    /// is on the hour or half hour.
    pub fn opening(&self) -> (i64, bool) {
        let start = self.start_ns;
        let mark = (start - EARLY_NS + MARK_NS - 1).div_euclid(MARK_NS) * MARK_NS;
        if mark <= start + 15 * MIN && mark < self.end_ns {
            (start.max(mark - MIN), true)
        } else {
            (start, false)
        }
    }

    /// Of 1, 7 and 14 days earlier, when this channel was in conversation at
    /// the time it opened.
    pub fn earlier(&self, overs: &[Over], tz: &TimeZone) -> Vec<i64> {
        let opened = Timestamp::from_nanosecond(self.opening().0.into()).unwrap_or_default();
        let opened = opened.to_zoned(tz.clone());
        [7, 14, 1]
            .into_iter()
            .filter_map(|days| {
                let then = opened.checked_sub(jiff::Span::new().days(days)).ok()?;
                let ns = then.timestamp().as_nanosecond() as i64;
                let here = |o: &Over| {
                    channel(o.call.freq_hz) == channel(self.freqs[0] as f64)
                        && o.talkgroup == self.talkgroup
                };
                let found = conversations(overs, ns + 5 * MIN, ns + 20 * MIN, here);
                (!found.is_empty()).then_some(ns)
            })
            .collect()
    }
}

/// The conversations on `on` that touch `[from, to)` and are long enough to
/// be a net, most talk first. `overs` is sorted by start.
pub fn conversations(
    overs: &[Over],
    from: i64,
    to: i64,
    on: impl Fn(&Over) -> bool,
) -> Vec<Conversation> {
    let mut runs: HashMap<Place, Vec<Vec<&Call>>> = HashMap::new();
    let last = |run: &[&Call]| run.iter().map(|c| end_ns(c)).max().unwrap_or(0);
    for o in between(overs, from - 120 * MIN, to) {
        if o.call.id_only || !on(o) {
            continue;
        }
        let place = runs
            .entry((channel(o.call.freq_hz), o.talkgroup))
            .or_default();
        match place.last_mut() {
            Some(run) if o.call.start_ns - last(run) <= PAUSE_NS => run.push(&o.call),
            _ => place.push(vec![&o.call]),
        }
    }
    let secs = |run: &[&Call]| run.iter().map(|c| c.secs).sum::<f64>();
    let mut found: Vec<(Option<i64>, Vec<&Call>)> = runs
        .into_iter()
        .flat_map(|((_, talkgroup), runs)| runs.into_iter().map(move |r| (talkgroup, r)))
        .filter(|(_, run)| long_enough(run) && last(run) > from)
        .collect();
    found.sort_by(|a, b| secs(&b.1).total_cmp(&secs(&a.1)));
    // Linked repeaters, and a repeater's input: keep the fullest copy.
    let mut out: Vec<(Conversation, Vec<&Call>)> = Vec::new();
    for (talkgroup, run) in found {
        let hz = run[0].freq_hz.round() as i64;
        let original = out
            .iter_mut()
            .find(|(c, calls)| c.talkgroup == talkgroup && copies(calls, &run, talkgroup));
        match original {
            Some((c, _)) => {
                c.copies.extend(run.iter().map(|x| x.id));
                if !c.freqs.contains(&hz) {
                    c.freqs.push(hz);
                }
            }
            None => out.push((
                Conversation {
                    freqs: vec![hz],
                    talkgroup,
                    start_ns: run[0].start_ns,
                    end_ns: last(&run),
                    talk_secs: secs(&run),
                    ids: run.iter().map(|x| x.id).collect(),
                    copies: Vec::new(),
                },
                run,
            )),
        }
    }
    out.into_iter().map(|(c, _)| c).collect()
}

/// Whether these runs of overs, with the same talkgroup if any, are one
/// conversation.
fn copies(a: &[&Call], b: &[&Call], talkgroup: Option<i64>) -> bool {
    let apart = (a[0].freq_hz - b[0].freq_hz).abs();
    if apart < 2500.0 {
        return false;
    }
    // A talkgroup is the same everywhere. A repeater's input is heard only
    // from stations nearby, so its overs needn't match.
    let input = [600e3, 5e6].iter().any(|o| (apart - o).abs() < 2500.0);
    if talkgroup.is_none() && !input {
        return same(a, b);
    }
    let span = |r: &[&Call]| {
        (
            r[0].start_ns,
            r.iter().map(|c| end_ns(c)).max().unwrap_or(0),
        )
    };
    let ((a0, a1), (b0, b1)) = (span(a), span(b));
    2 * (a1.min(b1) - a0.max(b0)) > (a1 - a0).min(b1 - b0)
}

/// How long a net runs, by its middle session, to the next 5 minutes.
fn usual_minutes(overs: &[Over], s: &Schedule, tz: &TimeZone, from: i64, to: i64) -> u16 {
    let mut lens: Vec<i64> = sessions(overs, s, tz, from, to)
        .iter()
        .filter(|x| x.heard == Heard::Yes)
        .map(|x| x.end_ns - x.due_ns)
        .collect();
    lens.sort();
    let Some(&mid) = lens.get(lens.len() / 2) else {
        return s.minutes;
    };
    let five = (mid / MIN + 4) / 5 * 5;
    five.clamp(10, 240) as u16
}

/// Whether two channels carried the same overs: at least half of the fewer
/// start when one of the other's does.
fn same(a: &[&Call], b: &[&Call]) -> bool {
    let (few, many) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let hits = few
        .iter()
        .filter(|x| {
            many.iter()
                .any(|y| (x.start_ns - y.start_ns).abs() <= 3 * S / 2)
        })
        .count();
    2 * hits >= few.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tz() -> TimeZone {
        TimeZone::get("America/Los_Angeles").unwrap()
    }

    /// Unix ns of a Pacific time in 2026.
    fn at(month: i8, day: i8, hour: i8, min: i8) -> i64 {
        civil::date(2026, month, day)
            .at(hour, min, 0, 0)
            .to_zoned(tz())
            .unwrap()
            .timestamp()
            .as_nanosecond() as i64
    }

    struct Band(Vec<Over>);
    impl Band {
        fn over(&mut self, mhz: f64, tg: Option<i64>, start_ns: i64, secs: f64, snr: f64) {
            let id = self.0.len() as i64 + 1;
            self.0.push(Over {
                call: Call {
                    id,
                    freq_hz: mhz * 1e6,
                    start_ns,
                    secs,
                    snr_db: Some(snr),
                    id_only: false,
                },
                talkgroup: tg,
            });
        }
        /// `n` overs of 20 s, one every 30 s.
        fn talk(&mut self, mhz: f64, start_ns: i64, n: i64) {
            for i in 0..n {
                self.over(mhz, None, start_ns + i * 30 * S, 20.0, 20.0);
            }
        }
        /// Something now and then, so the scanner counts as recording.
        fn hum(&mut self, from: i64, to: i64) {
            let mut t = from;
            while t < to {
                self.over(144.2, None, t, 1.0, 5.0);
                t += 20 * MIN;
            }
        }
        fn sorted(mut self) -> Vec<Over> {
            self.0.sort_by_key(|o| o.call.start_ns);
            self.0
        }
    }

    fn weekly(freqs: &[i64]) -> Schedule {
        Schedule {
            days: 1,
            start_min: 20 * 60,
            minutes: 30,
            freqs: freqs.to_vec(),
            talkgroup: None,
        }
    }

    #[test]
    fn due_times_follow_the_local_clock() {
        // Daylight time ended on 2026-11-01.
        let s = weekly(&[147_260_000]);
        let due = s.due(&tz(), at(10, 25, 0, 0), at(11, 10, 0, 0));
        assert_eq!(due, [at(10, 26, 20, 0), at(11, 2, 20, 0), at(11, 9, 20, 0)]);
        assert_eq!(due[1] - due[0], (7 * 24 + 1) * 60 * MIN);
        let daily = Schedule {
            days: 127,
            ..s.clone()
        };
        assert_eq!(daily.due(&tz(), at(11, 1, 0, 0), at(11, 8, 0, 0)).len(), 7);
        assert_eq!(s.during(&tz(), at(11, 9, 20, 29)), Some(at(11, 9, 20, 0)));
        assert_eq!(s.during(&tz(), at(11, 9, 19, 56)), Some(at(11, 9, 20, 0)));
        assert_eq!(s.during(&tz(), at(11, 9, 20, 30)), None);
        assert_eq!(s.during(&tz(), at(11, 10, 20, 5)), None);
    }

    #[test]
    fn sessions_show_what_was_heard_each_week() {
        let mut b = Band(Vec::new());
        b.hum(at(11, 22, 0, 0), at(12, 8, 0, 0));
        // Dec 1 to 15: heard, little, nothing with the scanner off.
        b.talk(147.26, at(11, 23, 20, 1), 30);
        // The input, weaker, a moment later.
        for i in 0..30 {
            b.over(
                147.86,
                None,
                at(11, 23, 20, 1) + i * 30 * S + S / 2,
                18.0,
                9.0,
            );
        }
        // A chat well after it.
        b.talk(147.26, at(11, 23, 20, 40), 5);
        b.over(147.26, None, at(11, 30, 20, 3), 4.0, 10.0);
        b.over(147.26, None, at(12, 15, 0, 0), 4.0, 10.0);
        let overs = b.sorted();
        let s = weekly(&[147_260_000, 147_860_000]);
        let got = sessions(&overs, &s, &tz(), 0, at(12, 15, 0, 0));
        assert_eq!(
            got.iter().map(|x| (x.due_ns, x.heard)).collect::<Vec<_>>(),
            [
                (at(12, 14, 20, 0), Heard::Off),
                (at(12, 7, 20, 0), Heard::No),
                (at(11, 30, 20, 0), Heard::Little),
                (at(11, 23, 20, 0), Heard::Yes),
            ]
        );
        let first = &got[3];
        assert_eq!(first.takes.len(), 30);
        assert!(first.takes.iter().all(|t| t.ids.len() == 2));
        assert_eq!(first.start_ns, at(11, 23, 20, 1));
        assert!((first.talk_secs - 600.0).abs() < 1e-6);
    }

    #[test]
    fn finds_what_repeats() {
        let mut b = Band(Vec::new());
        b.hum(at(11, 22, 0, 0), at(12, 20, 0, 0));
        for (m, d) in [(11, 24), (12, 1), (12, 8), (12, 15)] {
            // Tuesdays at 7 on two linked repeaters.
            for f in [147.04, 147.32] {
                b.talk(f, at(m, d, 19, 0), 70);
            }
            // At the same time elsewhere, not in step with it.
            for i in 0..25 {
                b.over(
                    146.5,
                    Some(31_771),
                    at(m, d, 19, 1) + i * 47 * S,
                    15.0,
                    20.0,
                );
            }
            // Packets.
            for i in 0..100 {
                b.over(144.39, None, at(m, d, 19, 0) + i * 9 * S, 0.8, 20.0);
            }
        }
        // Wednesday too, from the linked pair; a chat only twice.
        for (m, d) in [(11, 25), (12, 2), (12, 9), (12, 16)] {
            b.talk(147.04, at(m, d, 19, 0), 70);
        }
        for (m, d) in [(12, 3), (12, 10)] {
            b.talk(146.88, at(m, d, 12, 0), 40);
        }
        let overs = b.sorted();
        let got = find(&overs, &tz(), at(12, 20, 0, 0));
        assert_eq!(
            got,
            [
                Schedule {
                    days: 2,
                    start_min: 19 * 60,
                    minutes: 20,
                    freqs: vec![146_500_000],
                    talkgroup: Some(31_771),
                },
                Schedule {
                    days: 2 | 4,
                    start_min: 19 * 60,
                    minutes: 35,
                    freqs: vec![147_040_000, 147_320_000],
                    talkgroup: None,
                },
            ]
        );
        assert!(find(&[], &tz(), 0).is_empty());
    }

    #[test]
    fn schedules_alike() {
        let s = weekly(&[147_260_000]);
        assert!(s.like(&Schedule {
            start_min: 20 * 60 + 30,
            ..s.clone()
        }));
        assert!(!s.like(&Schedule {
            start_min: 21 * 60 + 30,
            ..s.clone()
        }));
        assert!(!s.like(&weekly(&[147_300_000])));
        let dmr = |tg| Schedule {
            talkgroup: Some(tg),
            ..s.clone()
        };
        assert!(s.like(&dmr(1)) && !dmr(2).like(&dmr(1)));
    }

    /// 30 s overs, 40 s apart.
    fn talk(b: &mut Band, mhz: f64, tg: Option<i64>, from: i64, n: i64) {
        for i in 0..n {
            b.over(mhz, tg, from + 40 * i * S, 30.0, 20.0);
        }
    }

    fn found(b: &mut Band, from: i64, to: i64) -> Vec<Conversation> {
        b.0.sort_by_key(|o| o.call.start_ns);
        conversations(&b.0, from, to, |_| true)
    }

    #[test]
    fn conversations_at_the_same_time_stay_apart_and_copies_dont() {
        let mut b = Band(Vec::new());
        let t = at(9, 14, 20, 1);
        talk(&mut b, 147.26, None, t, 20);
        // Another, a linked repeater, and too short a one.
        for i in 0..20 {
            b.over(146.73, None, t + 43 * i * S, 30.0, 20.0);
        }
        talk(&mut b, 147.04, None, t + S / 3, 19);
        talk(&mut b, 146.52, None, t, 5);
        // Two talkgroups on one repeater, one of them elsewhere too.
        talk(&mut b, 146.5, Some(1), t, 30);
        talk(&mut b, 146.5, Some(2), t, 30);
        talk(&mut b, 146.85, Some(2), t + 2 * S, 20);
        let mut got: Vec<_> = found(&mut b, at(9, 14, 17, 0), at(9, 14, 23, 59))
            .into_iter()
            .map(|c| (c.freqs, c.talkgroup, c.ids.len(), c.copies.len()))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                (vec![146_500_000], Some(1), 30, 0),
                (vec![146_500_000, 146_850_000], Some(2), 30, 20),
                (vec![146_730_000], None, 20, 0),
                (vec![147_260_000, 147_040_000], None, 20, 19),
            ]
        );
    }

    #[test]
    fn a_conversation_goes_on_after_a_pause_and_has_its_input() {
        let mut b = Band(Vec::new());
        let t = at(9, 14, 20, 1);
        talk(&mut b, 147.26, None, t, 8);
        talk(&mut b, 147.26, None, t + 620 * S, 20);
        talk(&mut b, 147.86, None, t, 4);
        talk(&mut b, 147.86, None, t + 621 * S, 12);
        let c = found(&mut b, t, t + 60 * MIN);
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].freqs.len(), c[0].ids.len()), (2, 28));
        assert_eq!(c[0].opening(), (t, true));
        assert!(c[0].earlier(&b.0, &tz()).is_empty());
        talk(&mut b, 147.26, None, at(9, 7, 20, 1), 25);
        talk(&mut b, 147.26, None, at(9, 21, 20, 9), 25);
        let c = found(&mut b, t, t + 60 * MIN);
        assert_eq!(c[0].earlier(&b.0, &tz()), [at(9, 7, 20, 1)]);
        // Nine minutes past is no time for a net.
        let c = found(&mut b, at(9, 21, 20, 0), at(9, 21, 22, 0));
        assert!(!c[0].opening().1);
    }
}
