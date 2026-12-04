//! QSOs: transmissions grouped into the conversations they belong to.
//!
//! A QSO is a run of overs on one frequency, or on a set of frequencies that
//! carry the same audio (a repeater's input and output, linked repeaters),
//! where each over starts within a gap of the last one's end. A lone over is
//! an *orphan*: a kerchunk, an ID, a test or a call nobody answered.
//!
//! The same over heard on several frequencies at once is one [`Take`] with a
//! recording per frequency, strongest first, so a QSO plays as one timeline.
//!
//! Frequencies are linked two ways: pairs given by the caller (a repeater's
//! input and output from the config), and pairs whose calls keep starting and
//! ending together in the calls being grouped (see [`Params::auto_link`]).
//!
//! Nothing here is stored: grouping is a pure function of the calls, so the
//! list, the timeline and the transcriber all agree on what a QSO is.

use std::collections::HashMap;

/// A transmission as grouping sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub id: i64,
    pub freq_hz: f64,
    pub start_ns: i64,
    /// Time on air.
    pub secs: f64,
    /// Signal strength to pick the best copy of an over by (mean SNR).
    pub snr_db: Option<f64>,
    /// A machine ID (CW): it never makes a QSO of a lone over.
    pub id_only: bool,
}

impl Call {
    fn end_ns(&self) -> i64 {
        self.start_ns + (self.secs * 1e9) as i64
    }
}

/// How calls are grouped.
#[derive(Debug, Clone)]
pub struct Params {
    /// An over starting within this long of the last one's end continues the
    /// QSO.
    pub gap_secs: f64,
    /// Two calls on different frequencies are one over when they start
    /// within this of each other and the shorter lies (almost) wholly within
    /// the longer: a repeater's output runs on past its input by the hang
    /// time, so the ends needn't match.
    pub same_secs: f64,
    /// Frequency pairs that always carry the same audio (Hz).
    pub links: Vec<(f64, f64)>,
    /// Link two frequencies when at least this many of their calls are the
    /// same over, and they are at least [`Self::auto_link_share`] of the
    /// quieter frequency's calls. 0 turns automatic linking off.
    pub auto_link: usize,
    pub auto_link_share: f64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            gap_secs: 60.0,
            same_secs: 1.5,
            links: Vec::new(),
            auto_link: 3,
            auto_link_share: 0.2,
        }
    }
}

/// One over: the recordings of it, strongest first. The first is the one
/// played unless the listener picks another.
#[derive(Debug, Clone, PartialEq)]
pub struct Take {
    pub ids: Vec<i64>,
}

/// One conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct Qso {
    /// Its first over's best recording: stable while the QSO grows.
    pub id: i64,
    pub start_ns: i64,
    pub end_ns: i64,
    /// The frequencies it was heard on, busiest first.
    pub freqs: Vec<f64>,
    /// Oldest first.
    pub takes: Vec<Take>,
    /// Sum of the best recordings' time on air.
    pub talk_secs: f64,
    /// Overs that aren't machine IDs.
    pub voice_takes: usize,
}

impl Qso {
    /// A lone over (machine IDs not counted).
    pub fn is_orphan(&self) -> bool {
        self.voice_takes <= 1
    }
}

/// Frequencies on the same 2.5 kHz step are the same channel: slots sit on
/// that raster, and an off-raster one is a grid slot retuned a little.
fn key(freq_hz: f64) -> i64 {
    (freq_hz / 2500.0).round() as i64
}

struct Dsu(Vec<usize>);
impl Dsu {
    fn new(n: usize) -> Self {
        Self((0..n).collect())
    }
    fn find(&mut self, mut i: usize) -> usize {
        while self.0[i] != i {
            self.0[i] = self.0[self.0[i]];
            i = self.0[i];
        }
        i
    }
    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b)] = a.min(b);
        }
    }
}

/// Calls on two channels that start together (see [`Params::same_secs`])
/// carry the same over when most of the shorter overlaps the longer.
fn same_over(a: &Call, b: &Call) -> bool {
    let overlap = a.end_ns().min(b.end_ns()) - a.start_ns.max(b.start_ns);
    let shorter = (a.end_ns() - a.start_ns).min(b.end_ns() - b.start_ns);
    overlap as f64 >= 0.8 * shorter as f64
}

/// Group `calls` (any order) into QSOs, newest first.
pub fn group(calls: &[Call], p: &Params) -> Vec<Qso> {
    let mut calls: Vec<&Call> = calls.iter().collect();
    calls.sort_by_key(|c| (c.start_ns, c.id));
    // Channels, numbered.
    let mut chan: HashMap<i64, usize> = HashMap::new();
    let ch: Vec<usize> = calls
        .iter()
        .map(|c| {
            let n = chan.len();
            *chan.entry(key(c.freq_hz)).or_insert(n)
        })
        .collect();
    let mut per_chan = vec![0usize; chan.len()];
    for &c in &ch {
        per_chan[c] += 1;
    }

    // The same over on two channels: starts and ends together.
    let same_ns = (p.same_secs * 1e9) as i64;
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for i in 0..calls.len() {
        for j in i + 1..calls.len() {
            if calls[j].start_ns - calls[i].start_ns > same_ns {
                break;
            }
            if ch[i] != ch[j] && same_over(calls[i], calls[j]) {
                pairs.push((i, j));
            }
        }
    }

    // Linked channels: given, or seen together often enough.
    let mut links = Dsu::new(chan.len());
    for &(a, b) in &p.links {
        if let (Some(&a), Some(&b)) = (chan.get(&key(a)), chan.get(&key(b))) {
            links.union(a, b);
        }
    }
    if p.auto_link > 0 {
        let mut together: HashMap<(usize, usize), usize> = HashMap::new();
        for &(i, j) in &pairs {
            let (a, b) = (ch[i].min(ch[j]), ch[i].max(ch[j]));
            *together.entry((a, b)).or_default() += 1;
        }
        for ((a, b), n) in together {
            let quieter = per_chan[a].min(per_chan[b]) as f64;
            if n >= p.auto_link && n as f64 >= p.auto_link_share * quieter {
                links.union(a, b);
            }
        }
    }

    // Overs: calls on linked channels that are the same over.
    let mut overs = Dsu::new(calls.len());
    for &(i, j) in &pairs {
        if links.find(ch[i]) == links.find(ch[j]) {
            overs.union(i, j);
        }
    }
    // Takes per channel group, in start order (the first call of an over
    // is its earliest, so takes come out sorted).
    let mut takes: HashMap<usize, Vec<Vec<usize>>> = HashMap::new();
    let mut take_of: HashMap<usize, (usize, usize)> = HashMap::new();
    for (i, &c) in ch.iter().enumerate() {
        let root = overs.find(i);
        if let Some(&(g, t)) = take_of.get(&root) {
            takes.get_mut(&g).unwrap()[t].push(i);
            continue;
        }
        let g = links.find(c);
        let list = takes.entry(g).or_default();
        take_of.insert(root, (g, list.len()));
        list.push(vec![i]);
    }

    let strength = |c: &Call| c.snr_db.unwrap_or(f64::NEG_INFINITY);
    let gap_ns = (p.gap_secs.max(0.0) * 1e9) as i64;
    let mut out = Vec::new();
    for (_, list) in takes {
        let mut cur: Option<Qso> = None;
        let mut freq_n: HashMap<i64, (f64, usize)> = HashMap::new();
        for members in list {
            let mut m: Vec<&Call> = members.iter().map(|&i| calls[i]).collect();
            m.sort_by(|a, b| strength(b).total_cmp(&strength(a)).then(a.id.cmp(&b.id)));
            let start = m.iter().map(|c| c.start_ns).min().unwrap();
            let end = m.iter().map(|c| c.end_ns()).max().unwrap();
            let best = m[0];
            let joins = cur.as_ref().is_some_and(|q| start <= q.end_ns + gap_ns);
            if !joins {
                if let Some(q) = cur.take() {
                    out.push(finish(q, &mut freq_n));
                }
                cur = Some(Qso {
                    id: best.id,
                    start_ns: start,
                    end_ns: end,
                    freqs: Vec::new(),
                    takes: Vec::new(),
                    talk_secs: 0.0,
                    voice_takes: 0,
                });
            }
            let q = cur.as_mut().unwrap();
            q.end_ns = q.end_ns.max(end);
            q.talk_secs += best.secs;
            if !m.iter().all(|c| c.id_only) {
                q.voice_takes += 1;
            }
            for c in &m {
                freq_n.entry(key(c.freq_hz)).or_insert((c.freq_hz, 0)).1 += 1;
            }
            q.takes.push(Take {
                ids: m.iter().map(|c| c.id).collect(),
            });
        }
        if let Some(q) = cur {
            out.push(finish(q, &mut freq_n));
        }
    }
    out.sort_by(|a, b| b.start_ns.cmp(&a.start_ns).then(b.id.cmp(&a.id)));
    out
}

fn finish(mut q: Qso, freq_n: &mut HashMap<i64, (f64, usize)>) -> Qso {
    let mut f: Vec<(f64, usize)> = freq_n.drain().map(|(_, v)| v).collect();
    f.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.total_cmp(&b.0)));
    q.freqs = f.into_iter().map(|(f, _)| f).collect();
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    fn call(id: i64, mhz: f64, start_s: i64, secs: f64, snr: f64) -> Call {
        Call {
            id,
            freq_hz: mhz * 1e6,
            start_ns: start_s * S,
            secs,
            snr_db: Some(snr),
            id_only: false,
        }
    }

    #[test]
    fn overs_within_the_gap_make_a_qso_and_a_lone_one_is_an_orphan() {
        let calls = [
            call(1, 146.52, 0, 10.0, 20.0),
            call(2, 146.52, 20, 8.0, 15.0),
            call(3, 146.52, 85, 5.0, 15.0), // 57 s after the last end
            call(4, 146.52, 300, 3.0, 15.0),
            call(5, 147.52, 5, 3.0, 15.0), // another channel, alone
        ];
        let q = group(&calls, &Params::default());
        assert_eq!(q.len(), 3);
        assert_eq!(q[0].id, 4);
        assert!(q[0].is_orphan());
        let net = q.iter().find(|q| q.id == 1).unwrap();
        assert_eq!(net.takes.len(), 3);
        assert!(!net.is_orphan());
        assert_eq!(net.end_ns, 90 * S);
        assert!((net.talk_secs - 23.0).abs() < 1e-9);
        assert!(q.iter().any(|q| q.id == 5 && q.is_orphan()));
    }

    #[test]
    fn given_links_merge_an_input_and_output_and_the_stronger_copy_leads() {
        let calls = [
            call(1, 146.80, 0, 10.0, 12.0),
            call(2, 146.20, 0, 10.1, 25.0), // the input, heard stronger
            call(3, 146.80, 15, 6.0, 18.0),
        ];
        let p = Params {
            links: vec![(146.80e6, 146.20e6)],
            ..Params::default()
        };
        let q = group(&calls, &p);
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].takes[0].ids, vec![2, 1]);
        assert_eq!(q[0].takes[1].ids, vec![3]);
        assert_eq!(q[0].id, 2);
        assert_eq!(q[0].freqs, vec![146.80e6, 146.20e6]);
        // Without the link they are separate, and each first over alone.
        let q = group(
            &calls,
            &Params {
                auto_link: 0,
                ..Params::default()
            },
        );
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn channels_that_keep_carrying_the_same_overs_link_by_themselves() {
        let mut calls = Vec::new();
        for k in 0..4 {
            let t = k * 30;
            calls.push(call(10 + k, 147.24, t, 8.0, 10.0));
            calls.push(call(20 + k, 145.31, t, 8.2, 14.0));
        }
        // One coincidence elsewhere isn't enough to link.
        calls.push(call(30, 146.52, 0, 8.0, 30.0));
        let q = group(&calls, &Params::default());
        let linked: Vec<_> = q.iter().filter(|q| q.freqs.len() == 2).collect();
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].takes.len(), 4);
        assert!(linked[0].takes.iter().all(|t| t.ids[0] >= 20));
        assert!(q.iter().any(|q| q.id == 30 && q.is_orphan()));
    }

    #[test]
    fn a_machine_id_after_a_kerchunk_is_still_an_orphan() {
        let mut id = call(2, 146.80, 5, 4.0, 20.0);
        id.id_only = true;
        let q = group(&[call(1, 146.80, 0, 1.0, 20.0), id], &Params::default());
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].takes.len(), 2);
        assert!(q[0].is_orphan());
    }

    #[test]
    fn a_retuned_grid_slot_is_the_same_channel() {
        let q = group(
            &[
                call(1, 145.3100, 0, 5.0, 10.0),
                call(2, 145.31025, 10, 5.0, 10.0),
            ],
            &Params::default(),
        );
        assert_eq!(q.len(), 1);
    }
}
