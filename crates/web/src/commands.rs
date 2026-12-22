//! What people can have the AllStarLink node do: link to another node, go
//! into packet mode, say its ID. The operator lists the commands in a file
//! (`--node-commands`, see `tools/allstar/node-commands.toml`), and each has
//! a permission of its own, `node.run.<id>`.
//!
//! They are given on the Node page, or over the air with a one-time code
//! ([`check`], see [`crate::otp`]).

use crate::auth::{AuthStore, now_ns};
use crate::otp::{Clock, DIGITS, Outcome};
use crate::perm::{self, Info, Perms};
use serde::Deserialize;
use std::path::Path;

/// The longest number a command takes: a node number is 4 to 7 digits.
const MAX_ARG: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// What authenticator apps call the codes.
    #[serde(default = "default_name")]
    name: String,
    /// Run the commands as this user, with `sudo -n`.
    run_as: Option<String>,
    #[serde(default, rename = "command")]
    commands: Vec<Command>,
}

fn default_name() -> String {
    "Radio node".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    /// Names its permission, `node.run.<id>`.
    pub id: String,
    pub label: String,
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
    /// The program and its arguments; `{N}` stands for the number.
    #[serde(default)]
    pub run: Vec<String>,
    /// Instead of `run`: a word for the dialplan, which does the rest of the
    /// work with the call it is in. Can't be done from the web.
    pub dialplan: Option<String>,
    /// Ask first on the web.
    #[serde(default)]
    pub confirm: bool,
}

impl Command {
    pub fn permission(&self) -> String {
        format!("node.run.{}", self.id)
    }

    pub fn takes_arg(&self) -> bool {
        self.arg.is_some()
    }

    fn arg_ok(&self, arg: &str) -> bool {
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

    fn check(&self) -> Result<(), String> {
        let bad = |m: &str| Err(format!("command {:?}: {m}", self.id));
        if !perm::valid_key(&self.permission()) || self.id.contains('.') {
            return bad("an id is lowercase letters, digits, - and _");
        }
        if self.run.is_empty() == self.dialplan.is_none() {
            return bad("needs either run or dialplan");
        }
        let uses = |s: &String| s.contains("{N}");
        if self.takes_arg() != (self.run.iter().any(uses) || self.dialplan.iter().any(uses)) {
            return bad("arg and {N} go together");
        }
        if self.run.first().is_some_and(|p| !p.starts_with('/')) {
            return bad("give the program's whole path");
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

/// The commands file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commands(File);

impl Commands {
    pub fn load(path: &Path) -> Result<Commands, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Commands, String> {
        let f: File = toml::from_str(text).map_err(|e| e.to_string())?;
        for (i, c) in f.commands.iter().enumerate() {
            c.check()?;
            if f.commands[..i].iter().any(|d| d.id == c.id) {
                return Err(format!("two commands are called {:?}", c.id));
            }
        }
        Ok(Commands(f))
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn iter(&self) -> impl Iterator<Item = &Command> {
        self.0.commands.iter()
    }

    pub fn get(&self, id: &str) -> Option<&Command> {
        self.iter().find(|c| c.id == id)
    }

    /// Their permissions, as the web UI lists them.
    pub fn catalog(&self) -> Vec<Info> {
        self.iter()
            .map(|c| Info {
                key: c.permission(),
                section: "Node commands",
                label: c.label.clone(),
                detail: c.detail.clone(),
            })
            .collect()
    }

    /// What to run for `c`, or `None` if `arg` isn't right for it or it is
    /// the dialplan's.
    pub fn argv(&self, c: &Command, arg: &str) -> Option<Vec<String>> {
        if !c.arg_ok(arg) || c.run.is_empty() {
            return None;
        }
        let sudo = self.0.run_as.iter().flat_map(|u| {
            ["/usr/bin/sudo", "-n", "-u", u, "--"]
                .into_iter()
                .map(String::from)
        });
        Some(
            sudo.chain(c.run.iter().map(|w| w.replace("{N}", arg)))
                .collect(),
        )
    }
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
    commands: &Commands,
    digits: &str,
    clock: &Clock,
) -> crate::auth::Result<(String, Option<Vec<String>>)> {
    let word = |w: &str| Ok((w.to_string(), None));
    if digits.len() <= DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return word("unknown");
    }
    let (code, keyed) = digits.split_at(DIGITS);
    let Some((c, arg)) = commands
        .iter()
        .find_map(|c| c.matches(keyed).map(|arg| (c, arg)))
    else {
        return word("unknown");
    };
    let (user_id, username) = match auth.use_code(code, clock)? {
        Outcome::Right { user_id, username } => (user_id, username),
        Outcome::Wrong => return word("bad"),
        Outcome::ClockUnset => return word("clock"),
        Outcome::Locked => return word("locked"),
    };
    let may: Perms = auth.permissions(Some(user_id))?;
    let what = describe(c, arg);
    if !may.has(&c.permission()) {
        auth.audit(
            now_ns(),
            &username,
            "node_command_denied",
            &what,
            "over the air",
        );
        return word("denied");
    }
    auth.audit(now_ns(), &username, "node_command", &what, "over the air");
    Ok(match &c.dialplan {
        Some(w) => (w.replace("{N}", arg), None),
        None => ("ok".into(), commands.argv(c, arg)),
    })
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

    fn shipped() -> Commands {
        Commands::parse(include_str!("../../../tools/allstar/node-commands.toml")).unwrap()
    }

    #[test]
    fn the_shipped_file_has_the_commands() {
        let c = shipped();
        let find = |digits: &str| {
            c.iter()
                .find_map(|x| x.matches(digits).map(|a| (x.id.as_str(), a.to_string())))
        };
        assert_eq!(find("32560"), Some(("link", "2560".into())));
        assert_eq!(find("84"), Some(("packet-on", String::new())));
        assert_eq!(find("75"), Some(("phone-patch", "5".into())));
        assert_eq!(find("711"), Some(("identify", String::new())));
        for no in ["", "3", "7", "719", "84x", "3;id", "312345678901"] {
            assert_eq!(find(no), None, "{no}");
        }
        let link = c.get("link").unwrap();
        assert_eq!(
            c.argv(link, "2560").unwrap()[5..],
            ["/usr/sbin/asterisk", "-rx", "rpt cmd 41759 ilink 3 2560"]
        );
        for no in ["", "25 60", "1;reboot", "٣", "12345678901"] {
            assert_eq!(c.argv(link, no), None, "{no}");
        }
        assert_eq!(c.argv(c.get("packet-on").unwrap(), "1"), None);
        assert_eq!(c.argv(c.get("phone-patch").unwrap(), "1"), None);
    }

    #[test]
    fn a_bad_file_is_refused() {
        let one = |s: &str| Commands::parse(&format!("[[command]]\nlabel = \"x\"\n{s}"));
        assert!(one("id = \"a\"\nrun = [\"/bin/true\"]").is_ok());
        for bad in [
            "id = \"A b\"\nrun = [\"/bin/true\"]",
            "id = \"a.b\"\nrun = [\"/bin/true\"]",
            "id = \"a\"",
            "id = \"a\"\nrun = [\"true\"]",
            "id = \"a\"\nrun = [\"/bin/true\", \"{N}\"]",
            "id = \"a\"\nrun = [\"/bin/true\"]\ndtmf = \"3N\"",
            "id = \"a\"\nrun = [\"/bin/true\"]\ndtmf = \"3*\"",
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
        let cmds = shipped();
        let go = |digits: String| check(&auth, &cmds, &digits, &clock(NOW)).unwrap();

        // An unknown command leaves the code alone.
        let code = totp(KEY, NOW);
        for tail in ["", "3", "719", "84x", "٣"] {
            assert_eq!(go(format!("{code}{tail}")).0, "unknown", "{tail}");
        }
        let (word, run) = go(format!("{code}32560"));
        assert_eq!(word, "ok");
        assert_eq!(run.unwrap().last().unwrap(), "rpt cmd 41759 ilink 3 2560");
        assert_eq!(go(format!("{code}32560")), ("bad".into(), None));
        // Not one of theirs; the code is spent all the same.
        assert_eq!(go(format!("{}84", codes[0])), ("denied".into(), None));
        assert_eq!(go(format!("{}32560", codes[0])).0, "bad");
        assert_eq!(go(format!("{}75", codes[1])), ("patch 5".into(), None));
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
