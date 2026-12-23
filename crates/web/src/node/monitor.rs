//! An AllStarLink node, watched over the Asterisk Manager Interface (AMI):
//! whether it is transmitting or receiving now, the nodes it is linked to,
//! and a history of both kept in the recordings folder.
//!
//! A thread logs in to AMI with events on, so app_rpt's `RPT_TXKEYED`,
//! `RPT_RXKEYED` and `RPT_ALINKS` arrive as they change, and asks for
//! `RptStatus` now and then:
//!
//! - `XStat`: the direct links (node, direction, time connected, whether
//!   established) and every node reachable through them.
//! - `SawStat`: which links are keyed. Polled every second while the node
//!   transmits, so each over can say which node it came from.
//! - `NodeStat` and `RptStat`: app_rpt's own counters (keyups and TX time
//!   today, time-outs, last DTMF command) and its uptime.
//!
//! An over is one keyup: `tx` while the node transmits (on a simplex node,
//! audio from its links, or its own ID and telemetry), `rx` while its
//! receiver hears a signal. A link row runs from when it connected to when
//! it dropped. Peer addresses are left out.

use super::*;
use rusqlite::{Connection, params};
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// History older than this is deleted.
const KEEP_DAYS: i64 = 90;
const XSTAT_EVERY: Duration = Duration::from_secs(5);
const SAWSTAT_EVERY: Duration = Duration::from_secs(5);
const SAWSTAT_KEYED_EVERY: Duration = Duration::from_secs(1);
const NODESTAT_EVERY: Duration = Duration::from_secs(30);
const RETRY_MIN: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// In an over's nodes: the node's own receiver.
const LOCAL: &str = "local";
/// A link whose connect time moved by more than this reconnected.
const RELINK_MS: i64 = 30_000;

/// What to watch.
#[derive(Debug, Clone)]
pub struct NodeOptions {
    /// The node's number, as in rpt.conf.
    pub node: String,
    /// AMI address, `host:port`.
    pub ami: String,
    pub user: String,
    pub secret: String,
    /// The history (see [`history_file`]).
    pub db: PathBuf,
    /// An AllStarLink node list (`node|callsign|description|location` per
    /// line), for names.
    pub names: Option<PathBuf>,
}

/// Where the node's history is, in the recordings folder. The one from when
/// a scanner could only have one node becomes the first node's.
pub(super) fn history_file(out: &Path, node: &str) -> std::io::Result<PathBuf> {
    let db = out.join(format!("node-{node}.sqlite"));
    let old = out.join("node.sqlite");
    if old.exists() && !db.exists() {
        // What the last run hadn't yet folded in goes along, first.
        let wal = out.join("node.sqlite-wal");
        if wal.exists() {
            std::fs::rename(wal, out.join(format!("node-{node}.sqlite-wal")))?;
        }
        std::fs::rename(old, &db)?;
    }
    Ok(db)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- state

/// The node as last seen.
#[derive(Debug, Clone, Default, Serialize)]
pub struct NodeNow {
    pub node: String,
    /// Logged in to AMI.
    pub ami: bool,
    /// Why not, when not.
    pub error: Option<String>,
    /// Unix ms: when AMI was last reached, or lost.
    pub since_ms: Option<i64>,
    pub tx: bool,
    pub tx_since_ms: Option<i64>,
    pub rx: bool,
    pub rx_since_ms: Option<i64>,
    /// Direct links.
    pub links: Vec<LinkNow>,
    /// Every node reachable through them, with app_rpt's mode letter in
    /// front (`T` transceive, `R` monitor, `C` connecting).
    pub network: Vec<String>,
    /// app_rpt's counters (`NodeStat`), as it words them.
    pub counters: Vec<(String, String)>,
    /// app_rpt's uptime at `uptime_at_ms`.
    pub uptime_s: Option<i64>,
    pub uptime_at_ms: Option<i64>,
    /// Other nodes on this Asterisk (RptStat), such as a private one.
    pub local_nodes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct LinkNow {
    pub node: String,
    /// `T`, `R`, `C` (see [`NodeNow::network`]), or empty if unknown.
    pub mode: String,
    /// `IN` or `OUT`.
    pub dir: String,
    /// Unix ms it connected.
    pub up_ms: i64,
    pub established: bool,
    /// Sending audio to the node now.
    pub keyed: bool,
    /// Unix ms it last keyed and unkeyed, when it has.
    pub keyed_ms: Option<i64>,
    pub unkeyed_ms: Option<i64>,
}

/// One AMI message: its lines in order (keys repeat, e.g. `Conn`).
#[derive(Debug, Clone, Default, PartialEq)]
struct Msg(Vec<(String, String)>);

impl Msg {
    fn parse(text: &str) -> Msg {
        Msg(text
            .lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect())
    }
    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
    fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.0
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}

/// "HH:MM:SS" (hours may pass 99) as seconds.
fn hms(s: &str) -> Option<i64> {
    let mut t = 0i64;
    let mut parts = 0;
    for p in s.split(':') {
        t = t * 60 + p.trim().parse::<i64>().ok()?;
        parts += 1;
    }
    (parts == 3).then_some(t)
}

/// Names of the bare node numbers in an ALINKS / LinkedNodes list.
fn bare(entry: &str) -> &str {
    entry.trim_start_matches(|c: char| c.is_ascii_alphabetic())
}

/// An over not yet ended.
#[derive(Debug, Clone)]
struct Open {
    row: i64,
    start_ms: i64,
    nodes: BTreeSet<String>,
}

/// The node's state and history, fed by AMI messages. Kept apart from the
/// socket so it can be tested.
struct Monitor {
    now: NodeNow,
    db: Option<Connection>,
    tx: Option<Open>,
    rx: Option<Open>,
    /// Link rows not yet ended: node → (row, up_ms).
    links: HashMap<String, (i64, i64)>,
    /// Links' keyed state from the last SawStat.
    keyed: HashMap<String, (bool, Option<i64>, Option<i64>)>,
}

impl Monitor {
    fn new(node: &str, db: Option<Connection>) -> Monitor {
        let mut m = Monitor {
            now: NodeNow {
                node: node.to_string(),
                ..Default::default()
            },
            db,
            tx: None,
            rx: None,
            links: HashMap::new(),
            keyed: HashMap::new(),
        };
        if let Some(db) = &m.db {
            // An over that was open when the scanner stopped has no end.
            let _ = db.execute("DELETE FROM overs WHERE end_ms IS NULL", []);
            if let Ok(mut st) =
                db.prepare("SELECT id, node, up_ms FROM links WHERE down_ms IS NULL")
                && let Ok(rows) = st.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
            {
                for (id, node, up) in rows.flatten() {
                    m.links.insert(node, (id, up));
                }
            }
        }
        m
    }

    fn ami_up(&mut self, t: i64) {
        self.now.ami = true;
        self.now.error = None;
        self.now.since_ms = Some(t);
    }

    /// AMI was lost: what was keyed has ended as far as we can tell; links
    /// stay open until the next XStat says otherwise.
    fn ami_down(&mut self, t: i64, error: String) {
        if self.now.ami {
            self.now.since_ms = Some(t);
        }
        self.now.ami = false;
        self.now.error = Some(error);
        self.set_tx(t, false);
        self.set_rx(t, false);
        for l in &mut self.now.links {
            l.keyed = false;
        }
    }

    fn event(&mut self, t: i64, m: &Msg) {
        if m.get("Node").is_some_and(|n| n != self.now.node) {
            return;
        }
        let on = m.get("EventValue").map(|v| v.trim() == "1");
        match (m.get("Event"), on) {
            (Some("RPT_TXKEYED"), Some(on)) => self.set_tx(t, on),
            (Some("RPT_RXKEYED"), Some(on)) => self.set_rx(t, on),
            _ => {}
        }
    }

    fn set_tx(&mut self, t: i64, on: bool) {
        if on == self.now.tx {
            return;
        }
        self.now.tx = on;
        self.now.tx_since_ms = Some(t);
        if on {
            // Which links are keyed comes with the SawStat asked for now.
            let mut nodes = BTreeSet::new();
            if self.now.rx {
                nodes.insert(LOCAL.into());
            }
            self.tx = self.open_over("tx", t, nodes);
        } else if let Some(o) = self.tx.take() {
            self.close_over(o, t);
        }
    }

    fn set_rx(&mut self, t: i64, on: bool) {
        if on == self.now.rx {
            return;
        }
        self.now.rx = on;
        self.now.rx_since_ms = Some(t);
        if on {
            self.rx = self.open_over("rx", t, BTreeSet::new());
        } else if let Some(o) = self.rx.take() {
            self.close_over(o, t);
        }
    }

    fn open_over(&mut self, kind: &str, t: i64, nodes: BTreeSet<String>) -> Option<Open> {
        let row = match &self.db {
            Some(db) => db
                .execute(
                    "INSERT INTO overs (kind, start_ms) VALUES (?1, ?2)",
                    params![kind, t],
                )
                .ok()
                .map(|_| db.last_insert_rowid())?,
            None => 0,
        };
        Some(Open {
            row,
            start_ms: t,
            nodes,
        })
    }

    fn close_over(&mut self, o: Open, t: i64) {
        if let Some(db) = &self.db {
            let nodes: Vec<&str> = o.nodes.iter().map(|s| s.as_str()).collect();
            let _ = db.execute(
                "UPDATE overs SET end_ms = ?2, nodes = ?3 WHERE id = ?1",
                params![o.row, t.max(o.start_ms), nodes.join(",")],
            );
        }
    }

    /// `RptStatus` / `XStat`: the links, the network and the key state.
    fn xstat(&mut self, t: i64, m: &Msg) {
        let network: Vec<String> = m
            .get("LinkedNodes")
            .filter(|v| !v.contains("<NONE>"))
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let mode_of = |node: &str| {
            network
                .iter()
                .find(|e| bare(e) == node)
                .and_then(|e| e.chars().next())
                .filter(|c| c.is_ascii_alphabetic())
                .map(String::from)
                .unwrap_or_default()
        };
        let mut links = Vec::new();
        for c in m.all("Conn") {
            // name, peer, reconnects, IN/OUT, HH:MM:SS, ESTABLISHED|CONNECTING
            let f: Vec<&str> = c.split_whitespace().collect();
            if f.len() < 6 {
                continue;
            }
            let n = f.len();
            let node = f[0].to_string();
            let secs = hms(f[n - 2]).unwrap_or(0);
            let (keyed, keyed_ms, unkeyed_ms) = self
                .keyed
                .get(&node)
                .cloned()
                .unwrap_or((false, None, None));
            links.push(LinkNow {
                mode: mode_of(&node),
                dir: f[n - 3].to_string(),
                up_ms: t - secs * 1000,
                established: f[n - 1] == "ESTABLISHED",
                keyed,
                keyed_ms,
                unkeyed_ms,
                node,
            });
        }
        links.sort_by(|a, b| a.up_ms.cmp(&b.up_ms).then(a.node.cmp(&b.node)));
        self.now.network = network;
        self.reconcile_links(t, &links);
        self.now.links = links;
        for (k, v) in &m.0 {
            if k == "Var"
                && let Some((name, val)) = v.split_once('=')
            {
                match name {
                    "RPT_TXKEYED" => self.set_tx(t, val == "1"),
                    "RPT_RXKEYED" => self.set_rx(t, val == "1"),
                    _ => {}
                }
            }
        }
    }

    /// Start and end link rows to match `links`.
    fn reconcile_links(&mut self, t: i64, links: &[LinkNow]) {
        let Some(db) = &self.db else { return };
        let mut seen = BTreeSet::new();
        for l in links {
            seen.insert(l.node.clone());
            let start_new = match self.links.get(&l.node) {
                Some(&(row, up)) if (l.up_ms - up).abs() > RELINK_MS => {
                    // It dropped and came back between two looks.
                    let _ = db.execute(
                        "UPDATE links SET down_ms = ?2 WHERE id = ?1",
                        params![row, l.up_ms.max(up)],
                    );
                    true
                }
                Some(_) => false,
                None => true,
            };
            if start_new
                && db
                    .execute(
                        "INSERT INTO links (node, dir, up_ms) VALUES (?1, ?2, ?3)",
                        params![l.node, l.dir, l.up_ms],
                    )
                    .is_ok()
            {
                self.links
                    .insert(l.node.clone(), (db.last_insert_rowid(), l.up_ms));
            }
        }
        let gone: Vec<String> = self
            .links
            .keys()
            .filter(|n| !seen.contains(*n))
            .cloned()
            .collect();
        for n in gone {
            if let Some((row, _)) = self.links.remove(&n) {
                let _ = db.execute(
                    "UPDATE links SET down_ms = ?2 WHERE id = ?1",
                    params![row, t],
                );
            }
            self.keyed.remove(&n);
        }
    }

    /// `RptStatus` / `SawStat`: which links are keyed.
    fn sawstat(&mut self, t: i64, m: &Msg) {
        self.keyed.clear();
        for c in m.all("Conn") {
            // name, keyed (0/1), seconds since keyed, since unkeyed (-1: never)
            let f: Vec<&str> = c.split_whitespace().collect();
            if f.len() < 4 {
                continue;
            }
            let ago = |s: &str| {
                s.parse::<i64>()
                    .ok()
                    .filter(|&s| s >= 0)
                    .map(|s| t - s * 1000)
            };
            self.keyed
                .insert(f[0].to_string(), (f[1] == "1", ago(f[2]), ago(f[3])));
        }
        for l in &mut self.now.links {
            let (k, a, b) = self.keyed.get(&l.node).cloned().unwrap_or_default();
            l.keyed = k;
            l.keyed_ms = a;
            l.unkeyed_ms = b;
        }
        // Whoever keyed while the node transmits is where the over came
        // from (a link's key can come a moment before or after the node's).
        if let Some(o) = &mut self.tx {
            for (node, (k, at, _)) in &self.keyed {
                if *k || at.is_some_and(|a| a >= o.start_ms - 1000) {
                    o.nodes.insert(node.clone());
                }
            }
        }
    }

    /// `RptStatus` / `NodeStat`: app_rpt's counters.
    fn nodestat(&mut self, m: &Msg) {
        const KEEP: &[&str] = &[
            "KeyupsToday",
            "KeyupsSinceSystemInitialization",
            "TxTimeToday",
            "TxTimeSinceSystemInitialization",
            "KerchunksToday",
            "TimeOutsSinceSystemInitialization",
            "DtmfCommandsToday",
            "LastDtmfCommandExecuted",
            "Transmitter",
            "Autopatch",
        ];
        self.now.counters = KEEP
            .iter()
            .filter_map(|k| m.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect();
    }

    /// `RptStatus` / `RptStat`: the nodes on this Asterisk and its uptime.
    fn rptstat(&mut self, t: i64, m: &Msg) {
        if let Some(n) = m.get("Nodes") {
            self.now.local_nodes = n
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && *s != self.now.node)
                .collect();
        }
        if let Some(u) = m.get("RptUptime").and_then(hms) {
            self.now.uptime_s = Some(u);
            self.now.uptime_at_ms = Some(t);
        }
    }

    fn prune(&self, t: i64) {
        if let Some(db) = &self.db {
            let cut = t - KEEP_DAYS * 86_400_000;
            let _ = db.execute("DELETE FROM overs WHERE start_ms < ?1", [cut]);
            let _ = db.execute("DELETE FROM links WHERE down_ms < ?1", [cut]);
        }
    }
}

fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS overs (
             id INTEGER PRIMARY KEY,
             kind TEXT NOT NULL,          -- 'tx' or 'rx'
             start_ms INTEGER NOT NULL,
             end_ms INTEGER,              -- NULL while keyed
             nodes TEXT NOT NULL DEFAULT '' -- links keyed during a tx over, comma-separated; 'local' is the node's own receiver
         );
         CREATE INDEX IF NOT EXISTS overs_start ON overs (start_ms);
         CREATE TABLE IF NOT EXISTS links (
             id INTEGER PRIMARY KEY,
             node TEXT NOT NULL,
             dir TEXT NOT NULL,
             up_ms INTEGER NOT NULL,
             down_ms INTEGER              -- NULL while linked
         );
         CREATE INDEX IF NOT EXISTS links_up ON links (up_ms);",
    )?;
    Ok(db)
}

// ---------------------------------------------------------------- AMI

/// The node monitor the web API reads.
pub struct NodeMonitor {
    now: RwLock<NodeNow>,
    db: PathBuf,
    names: Names,
}

impl NodeMonitor {
    /// Start watching the node on its own thread.
    pub fn start(o: NodeOptions) -> std::io::Result<Arc<NodeMonitor>> {
        let db = open_db(&o.db)
            .map_err(|e| std::io::Error::other(format!("{}: {e}", o.db.display())))?;
        let monitor = Arc::new(NodeMonitor {
            now: RwLock::new(NodeNow {
                node: o.node.clone(),
                error: Some("connecting".into()),
                ..Default::default()
            }),
            db: o.db.clone(),
            names: Names::new(o.names.clone()),
        });
        let shared = monitor.clone();
        std::thread::Builder::new()
            .name("node-ami".into())
            .spawn(move || run(o, db, shared))?;
        Ok(monitor)
    }

    pub fn now(&self) -> NodeNow {
        self.now.read().map(|g| g.clone()).unwrap_or_default()
    }

    fn publish(&self, now: &NodeNow) {
        if let Ok(mut g) = self.now.write() {
            *g = now.clone();
        }
    }
}

fn run(o: NodeOptions, db: Connection, shared: Arc<NodeMonitor>) {
    let mut m = Monitor::new(&o.node, Some(db));
    let mut wait = RETRY_MIN;
    let mut said = String::new();
    loop {
        let started = Instant::now();
        let err = session(&o, &mut m, &shared).unwrap_err();
        m.ami_down(now_ms(), err.clone());
        shared.publish(&m.now);
        if err != said {
            eprintln!("node {}: AMI: {err}", o.node);
            said = err;
        }
        if started.elapsed() > RETRY_MAX {
            wait = RETRY_MIN;
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(RETRY_MAX);
    }
}

/// An AMI connection: reads messages without blocking for long.
struct Ami {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    line: Vec<u8>,
    msg: String,
    next_id: u64,
}

impl Ami {
    fn connect(addr: &str) -> Result<Ami, String> {
        let sa = addr
            .to_socket_addrs()
            .map_err(|e| format!("{addr}: {e}"))?
            .next()
            .ok_or_else(|| format!("{addr}: no address"))?;
        let stream = TcpStream::connect_timeout(&sa, Duration::from_secs(5))
            .map_err(|e| format!("can't reach Asterisk at {addr}: {e}"))?;
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .map_err(|e| e.to_string())?;
        let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        Ok(Ami {
            stream,
            reader,
            line: Vec::new(),
            msg: String::new(),
            next_id: 1,
        })
    }

    /// Send an action; gives its ActionID.
    fn send(&mut self, action: &str, fields: &[(&str, &str)]) -> Result<String, String> {
        let id = format!("scanner-{}", self.next_id);
        self.next_id += 1;
        let mut s = format!("Action: {action}\r\nActionID: {id}\r\n");
        for (k, v) in fields {
            s.push_str(&format!("{k}: {v}\r\n"));
        }
        s.push_str("\r\n");
        self.stream
            .write_all(s.as_bytes())
            .map_err(|e| format!("AMI write: {e}"))?;
        Ok(id)
    }

    /// The next line, `None` on a read timeout.
    fn read_line(&mut self) -> Result<Option<String>, String> {
        match self.reader.read_until(b'\n', &mut self.line) {
            Ok(0) => Err("Asterisk closed the connection".into()),
            Ok(_) if self.line.ends_with(b"\n") => {
                let l = String::from_utf8_lossy(&self.line).trim_end().to_string();
                self.line.clear();
                Ok(Some(l))
            }
            Ok(_) => Ok(None),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(format!("AMI read: {e}")),
        }
    }

    /// The next whole message, `None` if none came in time.
    fn read(&mut self) -> Result<Option<Msg>, String> {
        while let Some(l) = self.read_line()? {
            if l.is_empty() {
                if !self.msg.is_empty() {
                    return Ok(Some(Msg::parse(&std::mem::take(&mut self.msg))));
                }
            } else {
                self.msg.push_str(&l);
                self.msg.push('\n');
            }
        }
        Ok(None)
    }
}

/// Which `RptStatus` an ActionID asked for.
#[derive(Debug, Clone, Copy)]
enum Asked {
    X,
    Saw,
    Node,
    Rpt,
}

/// One AMI connection, until it fails (always an error).
fn session(o: &NodeOptions, m: &mut Monitor, shared: &NodeMonitor) -> Result<(), String> {
    let mut ami = Ami::connect(&o.ami)?;
    // The greeting is one line without a blank line after it.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match ami.read_line()? {
            Some(l) if l.contains("Call Manager") => break,
            Some(_) => {}
            None if Instant::now() > deadline => return Err("no AMI greeting".into()),
            None => {}
        }
    }
    let login = ami.send(
        "Login",
        &[
            ("Username", &o.user),
            ("Secret", &o.secret),
            ("Events", "call"),
        ],
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match ami.read()? {
            Some(r) if r.get("ActionID") == Some(login.as_str()) => {
                if r.get("Response") == Some("Success") {
                    break;
                }
                return Err(format!(
                    "login as {} refused: {}",
                    o.user,
                    r.get("Message").unwrap_or("no reason given")
                ));
            }
            Some(_) => {}
            None if Instant::now() > deadline => return Err("no answer to the AMI login".into()),
            None => {}
        }
    }
    eprintln!("node {}: AMI connected", o.node);
    m.ami_up(now_ms());
    let mut asked: HashMap<String, Asked> = HashMap::new();
    let past = Instant::now() - Duration::from_secs(3600);
    let (mut xstat, mut sawstat, mut nodestat) = (past, past, past);
    let mut pruned = past;
    loop {
        let now = Instant::now();
        let mut ask = |ami: &mut Ami, what: Asked, cmd: &str| -> Result<(), String> {
            let id = ami.send("RptStatus", &[("Command", cmd), ("Node", &o.node)])?;
            asked.insert(id, what);
            Ok(())
        };
        if now >= xstat + XSTAT_EVERY {
            xstat = now;
            ask(&mut ami, Asked::X, "XStat")?;
        }
        let every = if m.now.tx {
            SAWSTAT_KEYED_EVERY
        } else {
            SAWSTAT_EVERY
        };
        if now >= sawstat + every {
            sawstat = now;
            ask(&mut ami, Asked::Saw, "SawStat")?;
        }
        if now >= nodestat + NODESTAT_EVERY {
            nodestat = now;
            ask(&mut ami, Asked::Node, "NodeStat")?;
            ask(&mut ami, Asked::Rpt, "RptStat")?;
        }
        if now >= pruned + Duration::from_secs(3600) {
            pruned = now;
            m.prune(now_ms());
        }
        let mut changed = false;
        while let Some(msg) = ami.read()? {
            let t = now_ms();
            changed = true;
            if let Some(ev) = msg.get("Event") {
                let was_tx = m.now.tx;
                m.event(t, &msg);
                match ev {
                    // Who the node is sending: look now, not in a second.
                    "RPT_TXKEYED" if m.now.tx && !was_tx => sawstat = past,
                    "RPT_ALINKS" | "RPT_NUMLINKS" => xstat = past,
                    _ => {}
                }
                continue;
            }
            let Some(what) = msg.get("ActionID").and_then(|id| asked.remove(id)) else {
                continue;
            };
            if msg.get("Response") != Some("Success") {
                let why = msg.get("Message").unwrap_or("refused").to_string();
                if let Asked::X = what {
                    return Err(format!("node {}: {why}", o.node));
                }
                continue;
            }
            match what {
                Asked::X => m.xstat(t, &msg),
                Asked::Saw => m.sawstat(t, &msg),
                Asked::Node => m.nodestat(&msg),
                Asked::Rpt => m.rptstat(t, &msg),
            }
        }
        if changed {
            shared.publish(&m.now);
        }
    }
}

// ---------------------------------------------------------------- names

/// Callsign, description and location of AllStarLink nodes, from a node
/// list file, read again when it changes.
struct Names {
    path: Option<PathBuf>,
    /// The file's mtime, when it was last looked at, and what it said.
    cache: Mutex<NameCache>,
}

type NameCache = (Option<SystemTime>, Instant, Arc<HashMap<String, NodeName>>);

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NodeName {
    pub callsign: String,
    pub description: String,
    pub location: String,
}

impl Names {
    fn new(path: Option<PathBuf>) -> Names {
        Names {
            path,
            cache: Mutex::new((
                None,
                Instant::now() - Duration::from_secs(3600),
                Default::default(),
            )),
        }
    }

    fn get(&self) -> Arc<HashMap<String, NodeName>> {
        let Some(path) = &self.path else {
            return Default::default();
        };
        let mut g = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if g.1.elapsed() > Duration::from_secs(60) {
            g.1 = Instant::now();
            let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
            if mtime != g.0 {
                g.0 = mtime;
                g.2 = Arc::new(
                    std::fs::read(path)
                        .map(|b| parse_names(&String::from_utf8_lossy(&b)))
                        .unwrap_or_default(),
                );
            }
        }
        g.2.clone()
    }
}

fn parse_names(text: &str) -> HashMap<String, NodeName> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('|').map(str::trim);
            let node = f
                .next()
                .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))?;
            Some((
                node.to_string(),
                NodeName {
                    callsign: f.next().unwrap_or("").to_string(),
                    description: f.next().unwrap_or("").to_string(),
                    location: f.next().unwrap_or("").to_string(),
                },
            ))
        })
        .collect()
}

// ---------------------------------------------------------------- API

#[derive(Debug, Serialize, Default, PartialEq)]
pub struct Totals {
    pub tx: u64,
    pub tx_secs: f64,
    pub rx: u64,
    pub rx_secs: f64,
    /// Links that came up.
    pub links: u64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct OverRow {
    pub kind: String,
    pub start_ms: i64,
    /// `None` while keyed.
    pub end_ms: Option<i64>,
    /// For `tx`: the links keyed during it (`local` is the node's own
    /// receiver); none means the node's own ID or telemetry.
    pub nodes: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct LinkRow {
    pub node: String,
    pub dir: String,
    pub up_ms: i64,
    pub down_ms: Option<i64>,
}

/// Per node, over the last week: links and talk time.
#[derive(Debug, Serialize, Default, PartialEq)]
pub struct NodeTotals {
    pub node: String,
    pub tx: u64,
    pub tx_secs: f64,
    pub linked_secs: f64,
    pub links: u64,
}

/// Time keyed per hour (last 24) or per day (last 14), oldest first.
#[derive(Debug, Serialize, Default, PartialEq)]
pub struct Bucket {
    pub start_ms: i64,
    pub tx: u64,
    pub tx_secs: f64,
    pub rx: u64,
    pub rx_secs: f64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct History {
    pub hour: Totals,
    pub day: Totals,
    pub week: Totals,
    pub hours: Vec<Bucket>,
    pub days: Vec<Bucket>,
    pub overs: Vec<OverRow>,
    pub link_log: Vec<LinkRow>,
    pub nodes: Vec<NodeTotals>,
}

/// Overs and links seen from `now - span` on, as one read.
fn history(db: &Connection, now: i64, limit: usize, day0: i64) -> rusqlite::Result<History> {
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 24 * HOUR;
    let since = (now - 14 * DAY).min(day0 - 13 * DAY);
    let mut st = db.prepare(
        "SELECT kind, start_ms, end_ms, nodes FROM overs WHERE start_ms >= ?1 ORDER BY start_ms",
    )?;
    let overs: Vec<OverRow> = st
        .query_map([since], |r| {
            let nodes: String = r.get(3)?;
            Ok(OverRow {
                kind: r.get(0)?,
                start_ms: r.get(1)?,
                end_ms: r.get(2)?,
                nodes: if nodes.is_empty() {
                    Vec::new()
                } else {
                    nodes.split(',').map(String::from).collect()
                },
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut st = db.prepare(
        "SELECT node, dir, up_ms, down_ms FROM links
         WHERE down_ms IS NULL OR down_ms >= ?1 ORDER BY up_ms",
    )?;
    let links: Vec<LinkRow> = st
        .query_map([since], |r| {
            Ok(LinkRow {
                node: r.get(0)?,
                dir: r.get(1)?,
                up_ms: r.get(2)?,
                down_ms: r.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;

    let secs = |o: &OverRow| (o.end_ms.unwrap_or(now) - o.start_ms).max(0) as f64 / 1e3;
    let totals = |from: i64| {
        let mut t = Totals::default();
        for o in overs.iter().filter(|o| o.start_ms >= from) {
            if o.kind == "tx" {
                t.tx += 1;
                t.tx_secs += secs(o);
            } else {
                t.rx += 1;
                t.rx_secs += secs(o);
            }
        }
        t.links = links.iter().filter(|l| l.up_ms >= from).count() as u64;
        t
    };
    let buckets = |first: i64, width: i64, n: i64| {
        let mut b: Vec<Bucket> = (0..n)
            .map(|i| Bucket {
                start_ms: first + i * width,
                ..Default::default()
            })
            .collect();
        for o in &overs {
            let i = (o.start_ms - first).div_euclid(width);
            if let Some(b) = usize::try_from(i).ok().and_then(|i| b.get_mut(i)) {
                if o.kind == "tx" {
                    b.tx += 1;
                    b.tx_secs += secs(o);
                } else {
                    b.rx += 1;
                    b.rx_secs += secs(o);
                }
            }
        }
        b
    };
    let hour0 = now - now.rem_euclid(HOUR);
    let week = now - 7 * DAY;
    let mut per: HashMap<&str, NodeTotals> = HashMap::new();
    for o in overs
        .iter()
        .filter(|o| o.kind == "tx" && o.start_ms >= week)
    {
        for n in o.nodes.iter().filter(|n| *n != LOCAL) {
            let e = per.entry(n).or_default();
            e.tx += 1;
            e.tx_secs += secs(o);
        }
    }
    for l in &links {
        let end = l.down_ms.unwrap_or(now);
        if end < week {
            continue;
        }
        let e = per.entry(&l.node).or_default();
        e.linked_secs += (end - l.up_ms.max(week)).max(0) as f64 / 1e3;
        e.links += 1;
    }
    let mut nodes: Vec<NodeTotals> = per
        .into_iter()
        .map(|(n, mut t)| {
            t.node = n.to_string();
            t
        })
        .collect();
    nodes.sort_by(|a, b| {
        b.tx_secs
            .total_cmp(&a.tx_secs)
            .then(b.linked_secs.total_cmp(&a.linked_secs))
            .then(a.node.cmp(&b.node))
    });
    let link_log: Vec<LinkRow> = links
        .iter()
        .rev()
        .take(50)
        .map(|l| LinkRow {
            node: l.node.clone(),
            dir: l.dir.clone(),
            up_ms: l.up_ms,
            down_ms: l.down_ms,
        })
        .collect();
    Ok(History {
        hour: totals(now - HOUR),
        day: totals(now - DAY),
        week: totals(week),
        hours: buckets(hour0 - 23 * HOUR, HOUR, 24),
        days: buckets(day0 - 13 * DAY, DAY, 14),
        link_log,
        nodes,
        overs: overs.into_iter().rev().take(limit).collect(),
    })
}

/// `GET /api/v1/node`: the node now, its history and names for the nodes
/// in either. `day0` (Unix ms) is the start of the caller's today, for the
/// daily buckets; UTC midnight without it.
pub(crate) async fn node_status(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<NodeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::NODE_VIEW)?;
    let dtmf = c.has(perm::DTMF_VIEW);
    let mon = s.node(p.node.as_deref())?.monitor.clone().ok_or(ApiError(
        StatusCode::NOT_FOUND,
        "this scanner isn't watching that node".into(),
    ))?;
    let nodes: Vec<serde_json::Value> = s
        .nodes
        .iter()
        .map(|n| serde_json::json!({ "number": n.file.number, "name": n.file.name }))
        .collect();
    let limit = p.limit.unwrap_or(100).clamp(1, 500);
    blocking(move || {
        let now = now_ms();
        let day0 = p.day0.unwrap_or(now - now.rem_euclid(86_400_000));
        let mut snapshot = mon.now();
        if !dtmf {
            snapshot.counters.retain(|(k, _)| !k.contains("Dtmf"));
        }
        let hist = if p.history == Some(false) {
            None
        } else {
            Some(
                Connection::open_with_flags(&mon.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .and_then(|db| {
                        db.busy_timeout(Duration::from_secs(2))?;
                        history(&db, now, limit, day0)
                    })
                    .map_err(|_| {
                        ApiError(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "node history unavailable".into(),
                        )
                    })?,
            )
        };
        let all = mon.names.get();
        let mut names = serde_json::Map::new();
        let mentioned = snapshot
            .links
            .iter()
            .map(|l| l.node.as_str())
            .chain(snapshot.network.iter().map(|e| bare(e)))
            .chain(hist.iter().flat_map(|h| {
                h.link_log
                    .iter()
                    .map(|l| l.node.as_str())
                    .chain(h.nodes.iter().map(|n| n.node.as_str()))
                    .chain(
                        h.overs
                            .iter()
                            .flat_map(|o| o.nodes.iter().map(|n| n.as_str())),
                    )
            }))
            .chain(std::iter::once(snapshot.node.as_str()));
        for n in mentioned {
            if let Some(v) = all.get(n) {
                names.insert(n.to_string(), serde_json::json!(v));
            }
        }
        Ok(Json(serde_json::json!({
            "now": snapshot,
            "server_ms": now,
            "history": hist,
            "names": names,
            "nodes": nodes,
        })))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct NodeQuery {
    /// Which node; the first without it.
    node: Option<String>,
    /// Overs to list (default 100).
    limit: Option<usize>,
    /// Unix ms of the start of the caller's today.
    day0: Option<i64>,
    /// `false`: only the node now, without the history (for frequent
    /// polls).
    history: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const XSTAT: &str = "Response: Success\r\nActionID: scanner-3\r\nNode: 1999\r\n\
Conn: 2000      203.0.113.5                            0           OUT        00:10:05            ESTABLISHED         \r\n\
Conn: 1998      127.0.0.1                              0           IN         00:00:30            ESTABLISHED         \r\n\
LinkedNodes: R1998, T2000, T2001\r\n\
Var: RPT_TXKEYED=0\r\nVar: RPT_RXKEYED=1\r\nVar: RPT_ALINKS=3,R1998,T2000,T2001\r\n\
parrot_ena: 0\r\n";

    fn memdb() -> Connection {
        let f = tempfile::NamedTempFile::new().unwrap();
        let db = open_db(f.path()).unwrap();
        std::mem::forget(f);
        db
    }

    fn ev(name: &str, v: &str) -> Msg {
        Msg::parse(&format!("Event: {name}\nNode: 1999\nEventValue: {v}\n"))
    }

    #[test]
    fn xstat_gives_links_and_key_state() {
        let mut m = Monitor::new("1999", Some(memdb()));
        m.xstat(1_000_000, &Msg::parse(XSTAT));
        let l = &m.now.links;
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].node, "2000");
        assert_eq!(l[0].dir, "OUT");
        assert_eq!(l[0].mode, "T");
        assert_eq!(l[0].up_ms, 1_000_000 - 605_000);
        assert!(l[0].established);
        assert_eq!(l[1].node, "1998");
        assert_eq!(l[1].mode, "R");
        assert_eq!(m.now.network, vec!["R1998", "T2000", "T2001"]);
        assert!(m.now.rx && !m.now.tx);
        let n: i64 =
            m.db.as_ref()
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM links WHERE down_ms IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn links_open_close_and_relink() {
        let mut m = Monitor::new("1999", Some(memdb()));
        m.xstat(1_000_000, &Msg::parse(XSTAT));
        // 2000 drops; 1998 stays.
        let one = XSTAT.replace("Conn: 2000", "Xonn: 2000");
        m.xstat(1_005_000, &Msg::parse(&one));
        // 1998 reconnected meanwhile (connected 00:00:01).
        let again = one.replace("00:00:30", "00:00:01");
        m.xstat(1_100_000, &Msg::parse(&again));
        let h = history(m.db.as_ref().unwrap(), 1_100_000, 100, 0).unwrap();
        let log: Vec<(&str, Option<i64>)> = h
            .link_log
            .iter()
            .map(|l| (l.node.as_str(), l.down_ms))
            .collect();
        assert_eq!(
            log,
            vec![
                ("1998", None),
                ("1998", Some(1_099_000)),
                ("2000", Some(1_005_000))
            ]
        );
    }

    #[test]
    fn tx_over_names_the_keyed_link() {
        let mut m = Monitor::new("1999", Some(memdb()));
        m.xstat(
            0,
            &Msg::parse(&XSTAT.replace("RPT_RXKEYED=1", "RPT_RXKEYED=0")),
        );
        m.event(10_000, &ev("RPT_TXKEYED", "1"));
        m.sawstat(
            10_200,
            &Msg::parse("Response: Success\nConn: 2000 1 0 -1\nConn: 1998 0 -1 -1\n"),
        );
        assert!(m.now.links[0].keyed);
        m.event(14_000, &ev("RPT_TXKEYED", "0"));
        // ID with nothing keyed.
        m.event(20_000, &ev("RPT_TXKEYED", "1"));
        m.sawstat(
            20_100,
            &Msg::parse("Response: Success\nConn: 2000 0 10 6\n"),
        );
        m.event(21_500, &ev("RPT_TXKEYED", "0"));
        // Someone local.
        m.event(30_000, &ev("RPT_RXKEYED", "1"));
        m.event(33_000, &ev("RPT_RXKEYED", "0"));
        // Another node's event is not ours.
        m.event(
            40_000,
            &Msg::parse("Event: RPT_TXKEYED\nNode: 1998\nEventValue: 1\n"),
        );
        assert!(!m.now.tx);
        let h = history(m.db.as_ref().unwrap(), 50_000, 100, 0).unwrap();
        let overs: Vec<(&str, i64, Option<i64>, Vec<String>)> = h
            .overs
            .iter()
            .map(|o| (o.kind.as_str(), o.start_ms, o.end_ms, o.nodes.clone()))
            .collect();
        assert_eq!(
            overs,
            vec![
                ("rx", 30_000, Some(33_000), vec![]),
                ("tx", 20_000, Some(21_500), vec![]),
                ("tx", 10_000, Some(14_000), vec!["2000".to_string()]),
            ]
        );
        assert_eq!(h.hour.tx, 2);
        assert_eq!(h.hour.tx_secs, 5.5);
        assert_eq!(h.hour.rx, 1);
        assert_eq!(h.nodes[0].node, "2000");
        assert_eq!(h.nodes[0].tx, 1);
        assert_eq!(h.nodes[0].tx_secs, 4.0);
    }

    #[test]
    fn ami_down_ends_overs_and_restart_drops_open_ones() {
        let f = tempfile::NamedTempFile::new().unwrap();
        {
            let mut m = Monitor::new("1999", Some(open_db(f.path()).unwrap()));
            m.ami_up(0);
            m.event(1_000, &ev("RPT_TXKEYED", "1"));
            m.ami_down(3_000, "gone".into());
            assert!(!m.now.tx && !m.now.ami);
            m.event(5_000, &ev("RPT_RXKEYED", "1"));
            // Stopped here with the rx over open.
        }
        let m = Monitor::new("1999", Some(open_db(f.path()).unwrap()));
        let h = history(m.db.as_ref().unwrap(), 10_000, 100, 0).unwrap();
        assert_eq!(h.overs.len(), 1);
        assert_eq!(h.overs[0].end_ms, Some(3_000));
    }

    #[test]
    fn nodestat_and_rptstat() {
        let mut m = Monitor::new("1999", None);
        m.nodestat(&Msg::parse(
            "Response: Success\nKeyupsToday: 12\nTxTimeToday: 00:03:10:250\nLastDtmfCommandExecuted: *84\n",
        ));
        assert_eq!(
            m.now.counters,
            vec![
                ("KeyupsToday".into(), "12".into()),
                ("TxTimeToday".into(), "00:03:10:250".into()),
                ("LastDtmfCommandExecuted".into(), "*84".into())
            ]
        );
        m.rptstat(
            5,
            &Msg::parse("Response: Success\nNodes: 1999,1998\nRptUptime: 101:02:03\n"),
        );
        assert_eq!(m.now.local_nodes, vec!["1998"]);
        assert_eq!(m.now.uptime_s, Some(101 * 3600 + 123));
    }

    #[test]
    fn an_old_history_becomes_the_first_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("node.sqlite");
        let mut m = Monitor::new("1999", Some(open_db(&old).unwrap()));
        m.event(1_000, &ev("RPT_RXKEYED", "1"));
        m.event(3_000, &ev("RPT_RXKEYED", "0"));
        // Not closed, so what it wrote is still in the -wal file.
        std::mem::forget(m);
        let first = history_file(dir.path(), "1999").unwrap();
        let h = history(&open_db(&first).unwrap(), 5_000, 9, 0).unwrap();
        assert_eq!(h.overs.len(), 1);
        assert!(!old.exists());
        let second = history_file(dir.path(), "2000").unwrap();
        assert!(first != second && !second.exists());
    }

    #[test]
    fn names_file() {
        let n =
            parse_names("2000|WB6NIL|ASL Public Hub|Los Angeles, CA\nbad line\n1999|KF7HVM||\n");
        assert_eq!(n["2000"].callsign, "WB6NIL");
        assert_eq!(n["2000"].location, "Los Angeles, CA");
        assert_eq!(n["1999"].description, "");
        assert_eq!(n.len(), 2);
    }

    #[test]
    fn hourly_buckets() {
        let mut m = Monitor::new("1999", Some(memdb()));
        let now = 10 * 3_600_000 + 1_800_000;
        m.event(now - 3_600_000, &ev("RPT_RXKEYED", "1"));
        m.event(now - 3_590_000, &ev("RPT_RXKEYED", "0"));
        let h = history(m.db.as_ref().unwrap(), now, 10, 0).unwrap();
        assert_eq!(h.hours.len(), 24);
        assert_eq!(h.hours[22].rx, 1);
        assert_eq!(h.hours[22].rx_secs, 10.0);
        assert_eq!(h.hours[23].start_ms, 10 * 3_600_000);
    }

    /// The whole client against a stand-in Asterisk.
    #[test]
    fn talks_to_ami() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let dir = tempfile::tempdir().unwrap();
        let mon = NodeMonitor::start(NodeOptions {
            node: "1999".into(),
            ami: addr,
            user: "scanner".into(),
            secret: "pw".into(),
            db: dir.path().join("node.sqlite"),
            names: None,
        })
        .unwrap();
        let (mut c, _) = listener.accept().unwrap();
        c.write_all(b"Asterisk Call Manager/7.0.3\r\n").unwrap();
        let mut got = String::new();
        let mut buf = [0u8; 4096];
        let id_of = |text: &str, action: &str| -> Option<String> {
            text.split("\r\n\r\n").find_map(|m| {
                let m = Msg::parse(m);
                (m.get("Action") == Some("Login") && action == "Login"
                    || m.get("Command") == Some(action))
                .then(|| m.get("ActionID").unwrap().to_string())
            })
        };
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        while id_of(&got, "Login").is_none() {
            let n = c.read(&mut buf).unwrap();
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(got.contains("Secret: pw\r\n") && got.contains("Events: call\r\n"));
        let login = id_of(&got, "Login").unwrap();
        c.write_all(
            format!(
                "Response: Success\r\nActionID: {login}\r\nMessage: Authentication accepted\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        while id_of(&got, "XStat").is_none() {
            let n = c.read(&mut buf).unwrap();
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        let x = id_of(&got, "XStat").unwrap();
        c.write_all(XSTAT.replace("scanner-3", &x).as_bytes())
            .unwrap();
        c.write_all(b"\r\n").unwrap();
        c.write_all(b"Event: RPT_TXKEYED\r\nPrivilege: call,all\r\nNode: 1999\r\nChannel: x\r\nEventValue: 1\r\n\r\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(mon.now().tx && mon.now().links.len() == 2) {
            assert!(Instant::now() < deadline, "{:?}", mon.now());
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(mon.now().ami);
        drop(c);
        let deadline = Instant::now() + Duration::from_secs(5);
        while mon.now().ami {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!mon.now().tx);
        assert!(mon.now().error.is_some());
    }
}
