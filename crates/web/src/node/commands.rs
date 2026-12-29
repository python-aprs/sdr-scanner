//! What people can have a node do: link to another node, go into packet
//! mode, say its ID. The operator lists the commands in the node's file (see
//! [`file`](super::file) and `tools/allstar/commands.toml`), and each has a
//! permission of its own, `node.run.<id>`, on every node that has it.
//!
//! They are given on the Node page, or over the air with a one-time code
//! ([`check`], see [`crate::otp`]).

use super::file::NodeFile;
use crate::auth::{AuthStore, now_ns};
use crate::otp::{Clock, DIGITS, Outcome};
use crate::perm::{self, Perms};
use serde::Deserialize;

/// The longest number a command takes: a node number is 4 to 7 digits.
const MAX_ARG: usize = 10;
pub(crate) const ASTERISK: &str = "/usr/sbin/asterisk";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    /// Names its permission, `node.run.<id>`.
    pub id: String,
    pub label: String,
    /// The heading it is under on the Node page.
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub detail: String,
    /// What to key after a code. A final `N` is one or more digits, a final
    /// `X` exactly one.
    pub dtmf: Option<String>,
    /// The node takes it without a code too, so that is what people are told.
    #[serde(default)]
    pub open: bool,
    /// What the number is, for a command that takes one: "Node number".
    pub arg: Option<String>,
    /// A program that lists what the number can be, one a line: the number, a
    /// space, what it stands for. Shown to those who may give the command.
    #[serde(default)]
    pub choices: Vec<String>,
    /// An app_rpt function, as in rpt.conf: `ilink,3`. The number, if it
    /// takes one, goes to it.
    pub rpt: Option<String>,
    /// Instead of `rpt`: a program and its arguments; `{N}` stands for the
    /// number and `{node}` for this node's.
    #[serde(default)]
    pub run: Vec<String>,
    /// Instead of either: a word for the dialplan, which does the rest of the
    /// work with the call it is in. Can't be done from the web.
    pub dialplan: Option<String>,
    /// Instead of any of these: something the voice assistant does (see
    /// [`crate::assistant`]). A node without `[assistant]` doesn't have the
    /// command.
    pub assistant: Option<Does>,
    /// How the voice assistant puts it, with `{N}` for the number: "Link to
    /// node {N}". Otherwise by its label.
    pub say: Option<String>,
    /// It is heard on the air for itself, so the assistant keeps quiet.
    #[serde(default)]
    pub heard: bool,
    /// Ask first on the web.
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Does {
    On,
    Off,
    /// Repeat each over, to hear oneself. Turns it on if it is off.
    Echo,
}

impl Does {
    pub fn word(self) -> &'static str {
        match self {
            Does::On => "on",
            Does::Off => "off",
            Does::Echo => "echo",
        }
    }

    pub fn from_word(w: &str) -> Option<Does> {
        [Does::On, Does::Off, Does::Echo]
            .into_iter()
            .find(|d| d.word() == w)
    }
}

/// What carries a command out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doing {
    /// A program and its arguments.
    Program(Vec<String>),
    Assistant(Does),
}

impl Command {
    pub fn permission(&self) -> String {
        format!("node.run.{}", self.id)
    }

    pub fn takes_arg(&self) -> bool {
        self.arg.is_some()
    }

    pub(super) fn arg_ok(&self, arg: &str) -> bool {
        let one = self.dtmf.as_ref().is_some_and(|d| d.ends_with('X'));
        if !self.takes_arg() {
            return arg.is_empty();
        }
        (1..=if one { 1 } else { MAX_ARG }).contains(&arg.len())
            && arg.bytes().all(|b| b.is_ascii_digit())
    }

    /// The number in `digits`, if they are this command ("" for one without).
    fn matches<'a>(&self, digits: &'a str) -> Option<&'a str> {
        let dtmf = self.dtmf.as_ref()?;
        let arg = digits.strip_prefix(dtmf.trim_end_matches(['N', 'X']))?;
        self.arg_ok(arg).then_some(arg)
    }

    /// Whether it can be done without a call to hand over to.
    pub fn runs(&self) -> bool {
        self.dialplan.is_none()
    }

    /// The program that does it on `node`, or `None` if `arg` isn't right
    /// for it or it is the dialplan's.
    pub(super) fn argv(&self, node: &str, arg: &str) -> Option<Vec<String>> {
        if !self.arg_ok(arg) || !self.runs() || self.assistant.is_some() {
            return None;
        }
        Some(match &self.rpt {
            Some(f) => {
                let cmd = format!("rpt cmd {node} {} {arg}", f.replace(',', " "));
                vec![ASTERISK.into(), "-rx".into(), cmd.trim_end().into()]
            }
            None => self
                .run
                .iter()
                .map(|w| w.replace("{node}", node).replace("{N}", arg))
                .collect(),
        })
    }

    /// As the voice assistant says it.
    pub fn said(&self, arg: &str) -> String {
        match &self.say {
            Some(s) => s.replace("{N}", arg),
            None => format!("{} {arg}", self.label).trim_end().into(),
        }
    }

    pub(super) fn check(&self) -> Result<(), String> {
        let bad = |m: &str| Err(format!("command {:?}: {m}", self.id));
        if !perm::valid_key(&self.permission()) || self.id.contains('.') {
            return bad("an id is lowercase letters, digits, - and _");
        }
        let ways = [
            self.rpt.is_some(),
            !self.run.is_empty(),
            self.dialplan.is_some(),
            self.assistant.is_some(),
        ];
        if ways.iter().filter(|w| **w).count() != 1 {
            return bad("needs one of rpt, run, dialplan and assistant");
        }
        let uses = |s: &String| s.contains("{N}");
        if self.rpt.is_none()
            && self.takes_arg() != (self.run.iter().any(uses) || self.dialplan.iter().any(uses))
        {
            return bad("arg and {N} go together");
        }
        if self.rpt.as_ref().is_some_and(|r| !is_function(r)) {
            return bad("rpt is a function and its number, such as ilink,3");
        }
        if [&self.run, &self.choices]
            .iter()
            .any(|p| p.first().is_some_and(|p| !p.starts_with('/')))
        {
            return bad("give the program's whole path");
        }
        if !self.choices.is_empty() && !self.takes_arg() {
            return bad("choices are for a command with arg");
        }
        if let Some(d) = &self.dtmf {
            let stem = d.strip_suffix(['N', 'X']).unwrap_or(d);
            if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
                return bad("dtmf is digits, then N or X for a number");
            }
            if (stem.len() < d.len()) != self.takes_arg() {
                return bad("arg and a final N or X in dtmf go together");
            }
        }
        Ok(())
    }
}

/// `ilink,3`: an app_rpt function and which of its methods.
pub(super) fn is_function(s: &str) -> bool {
    s.split_once(',').is_some_and(|(name, n)| {
        !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_lowercase())
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
    })
}

/// What to tell the dialplan about digits keyed after `*88`, and what to run.
///
/// | Word | |
/// |---|---|
/// | `ok` | accepted; run the command |
/// | the command's `dialplan` | accepted; the dialplan goes on from there |
/// | `unknown` | no such command (the code isn't used up) |
/// | `bad` | wrong or used code |
/// | `denied` | a right code, now used up, but not a command its owner may give |
/// | `clock` | wrong code, and the clock isn't set: use a backup code |
/// | `locked` | too many wrong codes |
pub fn check(
    auth: &AuthStore,
    node: &NodeFile,
    digits: &str,
    clock: &Clock,
) -> crate::auth::Result<(String, Option<Doing>)> {
    let word = |w: &str| Ok((w.to_string(), None));
    if digits.len() <= DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return word("unknown");
    }
    let (code, keyed) = digits.split_at(DIGITS);
    let Some((c, arg)) = node
        .commands()
        .find_map(|c| c.matches(keyed).map(|arg| (c, arg)))
    else {
        return word("unknown");
    };
    authorize(auth, node, c, arg, code, clock, "over the air")
}

/// The same for a command that is already known: whether `code` lets its
/// owner give it. `via` is for the activity log.
pub fn authorize(
    auth: &AuthStore,
    node: &NodeFile,
    c: &Command,
    arg: &str,
    code: &str,
    clock: &Clock,
    via: &str,
) -> crate::auth::Result<(String, Option<Doing>)> {
    let word = |w: &str| Ok((w.to_string(), None));
    let (user_id, username) = match auth.use_code(code, clock)? {
        Outcome::Right { user_id, username } => (user_id, username),
        Outcome::Wrong => return word("bad"),
        Outcome::ClockUnset => return word("clock"),
        Outcome::Locked => return word("locked"),
    };
    let may: Perms = auth.permissions(Some(user_id))?;
    let what = describe(c, arg);
    if !may.has(&c.permission()) {
        auth.audit(now_ns(), &username, "node_command_denied", &what, via);
        return word("denied");
    }
    auth.audit(now_ns(), &username, "node_command", &what, via);
    Ok(match &c.dialplan {
        Some(w) => (w.replace("{N}", arg), None),
        None => ("ok".into(), node.doing(c, arg)),
    })
}

/// Start a command's program and leave it to its work.
pub fn start(argv: &[String]) -> Result<(), String> {
    let (program, args) = argv.split_first().ok_or("no program")?;
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    // Someone has to be told when it ends.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// For the activity log: `link 2560`.
pub fn describe(c: &Command, arg: &str) -> String {
    format!("{} {arg}", c.id).trim_end().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::UserEdit;
    use crate::otp::tests::{NOW, clock, totp};

    const KEY: &[u8] = b"12345678901234567890";

    #[test]
    fn the_shipped_file_has_the_commands() {
        let c = NodeFile::shipped();
        let find = |digits: &str| {
            c.commands()
                .find_map(|x| x.matches(digits).map(|a| (x.id.as_str(), a.to_string())))
        };
        assert_eq!(find("32560"), Some(("link", "2560".into())));
        assert_eq!(find("81"), Some(("packet-on", String::new())));
        assert_eq!(find("82"), Some(("vara-on", String::new())));
        assert_eq!(find("83"), Some(("modem73-on", String::new())));
        assert_eq!(find("65"), Some(("phone-patch", "5".into())));
        assert_eq!(find("711"), Some(("identify", String::new())));
        for no in [
            "",
            "3",
            "7",
            "6",
            "719",
            "88",
            "81x",
            "3;id",
            "312345678901",
        ] {
            assert_eq!(find(no), None, "{no}");
        }
        let link = c.command("link").unwrap();
        assert_eq!(
            c.doing(link, "2560").unwrap(),
            Doing::Program(c.as_user(
                ["/usr/sbin/asterisk", "-rx", "rpt cmd 41759 ilink 3 2560"].map(String::from)
            ))
        );
        assert_eq!(link.said("2560"), "Link to node 2560");
        for no in ["", "25 60", "1;reboot", "٣", "12345678901"] {
            assert_eq!(c.doing(link, no), None, "{no}");
        }
        assert_eq!(c.doing(c.command("packet-on").unwrap(), "1"), None);
        assert_eq!(c.doing(c.command("phone-patch").unwrap(), "1"), None);
        let echo = c.command("voice-echo").unwrap();
        assert_eq!(c.doing(echo, ""), Some(Doing::Assistant(Does::Echo)));
    }

    #[test]
    fn a_bad_file_is_refused() {
        let one = |s: &str| NodeFile::of(&format!("[[command]]\nlabel = \"x\"\n{s}"));
        assert!(one("id = \"a\"\nrun = [\"/bin/true\"]").is_ok());
        for bad in [
            "id = \"A b\"\nrun = [\"/bin/true\"]",
            "id = \"a.b\"\nrun = [\"/bin/true\"]",
            "id = \"a\"",
            "id = \"a\"\nrun = [\"true\"]",
            "id = \"a\"\nrun = [\"/bin/true\"]\nrpt = \"status,11\"",
            "id = \"a\"\nrpt = \"status 11; core stop now\"",
            "id = \"a\"\nrun = [\"/bin/true\", \"{N}\"]",
            "id = \"a\"\nrun = [\"/bin/true\"]\ndtmf = \"3N\"",
            "id = \"a\"\nrun = [\"/bin/true\"]\ndtmf = \"3*\"",
            "id = \"a\"\nrun = [\"/bin/true\"]\nchoices = [\"/bin/true\"]",
            "id = \"a\"\nrun = [\"/bin/true\"]\ntypo = 1",
        ] {
            assert!(one(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn over_the_air_each_command_needs_its_permission() {
        let auth = AuthStore::in_memory().unwrap();
        auth.create_admin("boss", "long enough", 1).unwrap();
        let id = auth.create_user("sam", "long enough", &[], 1).unwrap();
        auth.edit_user(
            id,
            &UserEdit {
                permissions: Some(vec![
                    "node.codes".into(),
                    "node.run.link".into(),
                    "node.run.phone-patch".into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        let then = NOW - 3600;
        let codes = auth
            .set_codes(id, KEY, &totp(KEY, then), then * 1_000_000_000)
            .unwrap()
            .unwrap();
        let cmds = NodeFile::shipped();
        let go = |digits: String| check(&auth, &cmds, &digits, &clock(NOW)).unwrap();

        // An unknown command leaves the code alone.
        let code = totp(KEY, NOW);
        for tail in ["", "3", "719", "81x", "٣"] {
            assert_eq!(go(format!("{code}{tail}")).0, "unknown", "{tail}");
        }
        let (word, run) = go(format!("{code}32560"));
        assert_eq!(word, "ok");
        let Some(Doing::Program(argv)) = run else {
            panic!("{run:?}");
        };
        assert_eq!(argv.last().unwrap(), "rpt cmd 41759 ilink 3 2560");
        assert_eq!(go(format!("{code}32560")), ("bad".into(), None));
        // Not one of theirs; the code is spent all the same.
        assert_eq!(go(format!("{}81", codes[0])), ("denied".into(), None));
        assert_eq!(go(format!("{}32560", codes[0])).0, "bad");
        assert_eq!(go(format!("{}65", codes[1])), ("patch 5".into(), None));
        let log: Vec<String> = auth
            .recent_audit(9)
            .unwrap()
            .into_iter()
            .map(|e| format!("{} {} {}", e.actor, e.action, e.detail))
            .collect();
        assert_eq!(
            log,
            [
                "sam node_command phone-patch 5",
                "sam node_command_denied packet-on",
                "sam node_command link 2560"
            ]
        );
    }
}
