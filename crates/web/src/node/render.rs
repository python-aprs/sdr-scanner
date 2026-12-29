//! The node's part of the Asterisk configuration, written from its file, so
//! that what can be keyed on the air and what the web offers are one list.
//!
//! - `rpt`: the functions of a node that wants one-time codes. The commands
//!   that are `open` are in it; the rest go through `*88`, which hands the
//!   digits to the dialplan. `node-ctl lock` points the node at it. The
//!   radio, linked nodes and phone apps all get this table, as app_rpt can't
//!   tell a phone app from a linked node.
//! - `extensions`: that dialplan, which has the scanner check the code
//!   (`scanner node request`) and says how it went.

use super::commands::{Command, is_function};
use super::file::{AssistantFile, NodeFile};
use crate::otp::DIGITS;
use std::fmt::Write;

/// Where Asterisk reads a file from, under `/etc/asterisk/custom`, and what
/// goes in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub path: String,
    pub text: String,
}

/// What starts the command with a code: app_rpt's autopatch, which collects
/// digits until the dialplan knows them.
fn codes_function(node: &str) -> String {
    format!(
        "88 = autopatchup,noct=1,quiet=1,farenddisconnect=1,dialtime=10000,context=scanner-{node}\n"
    )
}

/// The right side of `c`'s line in the function table.
fn function(c: &Command, node: &str) -> Result<String, String> {
    if let Some(f) = &c.rpt {
        return Ok(f.clone());
    }
    if let (Some(_), Some(d)) = (c.assistant, &c.dtmf) {
        // Only the running scanner can do that.
        return Ok(format!("cmd,/usr/local/bin/node-ctl open {node} {d}"));
    }
    let argv = match c.argv(node, "") {
        Some(a) if !c.takes_arg() => a,
        _ => {
            return Err(format!(
                "command {:?}: only rpt can be open and take a number",
                c.id
            ));
        }
    };
    // app_rpt splits at commas and hands the rest to a shell.
    let plain = |w: &String| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-=:@+".contains(&b))
    };
    if !argv.iter().all(plain) {
        return Err(format!(
            "command {:?}: an open command's words are plain",
            c.id
        ));
    }
    Ok(format!("cmd,{}", argv.join(" ")))
}

fn functions(n: &NodeFile) -> Result<String, String> {
    let node = &n.number;
    let mut out = codes_function(node);
    let mut taken = vec!["88"];
    for c in n.commands().filter(|c| c.open) {
        let Some(d) = &c.dtmf else { continue };
        let keys = d.trim_end_matches(['N', 'X']);
        taken.push(keys);
        writeln!(out, "{keys} = {:<50} ; {}", function(c, node)?, c.label).unwrap();
    }
    for (keys, f) in &n.functions {
        if keys.is_empty() || !keys.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("functions: {keys:?} is not digits"));
        }
        if taken.contains(&keys.as_str()) {
            return Err(format!("functions: {keys} is a command's"));
        }
        let name = f.split(',').next().unwrap_or("");
        if !(is_function(f) || name.starts_with("autopatch")) || f.contains([';', '\n', '[']) {
            return Err(format!(
                "functions: {keys} = {f:?} is not an app_rpt function"
            ));
        }
        writeln!(out, "{keys} = {f}").unwrap();
    }
    Ok(out)
}

/// The voice assistant's private node. It gets no telemetry and no IDs, and
/// as its links can send it commands, the short table.
fn assistant_node(node: &str, a: &AssistantFile) -> String {
    let own = &a.node;
    // Asterisk's end first: ours is where it sends to.
    let (host, port) = a.listen.rsplit_once(':').unwrap_or((&a.listen, "34003"));
    let back = a.send.rsplit_once(':').map_or("32003", |(_, p)| p);
    format!(
        "
; The voice assistant. Needs `load = chan_usrp.so` in modules.conf, and
; `linkunkeyct_{own} =` in [{node}] for no courtesy tone after its answers.
[nodes](+)
{own} = radio@127.0.0.1/{own},NONE

[{own}](node-main)
rxchannel = USRP/{host}:{port}:{back}
duplex = 0
hangtime = 0
althangtime = 0
telemdefault = 0
nounkeyct = 1
idtime = 86400000
politeid = 0
functions = functions-{node}
link_functions = functions-{node}
phone_functions = functions-{node}
"
    )
}

/// The patterns that start a check as soon as all digits are in.
fn patterns(n: &NodeFile) -> Result<String, String> {
    let code = "X".repeat(DIGITS);
    let check = format!("1,Goto(scanner-{}-check,${{EXTEN}},1)", n.number);
    // Digits that begin a command with a number of any length.
    let mut long = Vec::new();
    let mut lines = String::new();
    for c in n.commands() {
        let Some(d) = &c.dtmf else { continue };
        if let Some(stem) = d.strip_suffix('N') {
            if stem.len() != 1 {
                return Err(format!("command {:?}: one digit, then N", c.id));
            }
            long.push(stem);
            if !c.open {
                // A node number has at least 4 digits.
                writeln!(lines, "exten => _{code}{stem}XXX.,{check}").unwrap();
            }
        } else if !c.open && d.len() != 2 {
            return Err(format!("command {:?}: two digits after a code", c.id));
        }
    }
    let short: String = ('0'..='9')
        .filter(|d| !long.contains(&d.to_string().as_str()))
        .collect();
    // Unknown ones too: someone waits to hear about it.
    Ok(format!("exten => _{code}[{short}]X,{check}\n{lines}"))
}

/// `alone` when it is the machine's only node: `[functions]` is every node's
/// until `node-ctl lock`, so a `*88` in it could only be for one of them.
pub fn render(n: &NodeFile, alone: bool) -> Result<Vec<Rendered>, String> {
    let node = &n.number;
    let head =
        format!("; Written by `scanner node render` from node {node}'s file. Change that.\n\n");
    let try_out = match alone {
        true => format!(
            "\n; To try codes out before `node-ctl lock`.\n[functions](+)\n{}",
            codes_function(node)
        ),
        false => String::new(),
    };
    let rpt = format!(
        "{head}[functions-{node}]\n{}{try_out}{}",
        functions(n)?,
        n.assistant
            .as_ref()
            .map_or(String::new(), |a| assistant_node(node, a)),
    );
    let mut ext = format!(
        "{head}[scanner-{node}]\n{}\n[scanner-{node}-check]\nexten => _X.,1,Answer()\n",
        patterns(n)?
    );
    let mut then = |app: &str| writeln!(ext, " same => n{app}").unwrap();
    then(&format!(
        ",Set(RESULT=${{SHELL(/usr/local/bin/node-ctl code {node} ${{EXTEN}})}})"
    ));
    then(",NoOp(scanner: ${RESULT})");
    then(",Wait(1)");
    if n.commands().any(|c| {
        c.dialplan
            .as_deref()
            .is_some_and(|w| w.starts_with("patch "))
    }) {
        then(",GotoIf($[\"${RESULT:0:6}\" = \"patch \"]?phone-patch,${RESULT:6},1)");
    }
    then(",GotoIf($[\"${RESULT}\" = \"ok\"]?ok)");
    then(",GotoIf($[\"${RESULT}\" = \"\"]?failed)");
    then(",Playback(/usr/local/share/radio-otp/${RESULT})");
    then(",Hangup()");
    then("(ok),Playback(beep)");
    then(",Hangup()");
    then("(failed),Playback(/usr/local/share/radio-otp/error)");
    then(",Hangup()");
    Ok(vec![
        Rendered {
            path: format!("rpt/scanner-{node}.conf"),
            text: rpt,
        },
        Rendered {
            path: format!("extensions/scanner-{node}.conf"),
            text: ext,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_commands_are_functions_and_the_rest_need_a_code() {
        let [rpt, ext] = render(&NodeFile::shipped(), true)
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(rpt.path, "rpt/scanner-41759.conf");
        let table = rpt.text.split("[functions](+)").next().unwrap();
        let has = |keys: &str| {
            table
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{keys} = ")))
                .map(|v| v.split(';').next().unwrap().trim())
        };
        assert_eq!(has("1"), Some("ilink,1"));
        assert_eq!(has("711"), Some("status,11"));
        assert_eq!(
            has("731"),
            Some("cmd,/usr/local/bin/node-report 41759 network")
        );
        assert_eq!(has("91"), Some("cmd,/usr/local/bin/node-ctl open 41759 91"));
        assert!(
            rpt.text
                .contains("[1997](node-main)\nrxchannel = USRP/127.0.0.1:34003:32003\n")
        );
        assert_eq!(has("70"), Some("ilink,5"));
        for coded in ["2", "3", "4", "5", "81", "82", "83", "95"] {
            assert_eq!(has(coded), None, "{coded}");
        }
        for line in [
            "exten => _XXXXXX[0456789]X,1,Goto(scanner-41759-check,${EXTEN},1)",
            "exten => _XXXXXX3XXX.,1,Goto(scanner-41759-check,${EXTEN},1)",
            " same => n,Set(RESULT=${SHELL(/usr/local/bin/node-ctl code 41759 ${EXTEN})})",
        ] {
            assert!(ext.text.lines().any(|l| l == line), "{line}\n{}", ext.text);
        }
        // Unlinking is open, so not here.
        assert!(!ext.text.contains("_XXXXXX1"));
    }

    #[test]
    fn a_code_can_only_go_to_the_node_it_was_keyed_on() {
        let rpt = |alone| {
            let files = render(&NodeFile::shipped(), alone).unwrap();
            files.into_iter().next().unwrap().text
        };
        assert_eq!(rpt(true).matches("\n88 = ").count(), 2);
        // `[functions]` belongs to all nodes.
        assert!(!rpt(false).contains("[functions](+)"));
        assert_eq!(rpt(false).matches("\n88 = ").count(), 1);
        assert!(rpt(false).contains("\n[1997](node-main)\n"));
    }

    #[test]
    fn what_app_rpt_would_misread_is_refused() {
        let one = |s: &str| {
            render(
                &NodeFile::of(&format!("[[command]]\nid = \"a\"\nlabel = \"A\"\n{s}")).unwrap(),
                true,
            )
        };
        assert!(one("dtmf = \"81\"\nopen = true\nrun = [\"/bin/true\", \"x\"]").is_ok());
        for bad in [
            "dtmf = \"81\"\nopen = true\nrun = [\"/bin/true\", \"a,b\"]",
            "dtmf = \"81\"\nopen = true\nrun = [\"/bin/true\", \"a;b\"]",
            "dtmf = \"8N\"\narg = \"x\"\nopen = true\nrun = [\"/bin/true\", \"{N}\"]",
            "dtmf = \"811\"\nrun = [\"/bin/true\"]",
        ] {
            assert!(one(bad).is_err(), "{bad}");
        }
        for bad in [
            "88 = \"cop,6\"",
            "7x = \"cop,6\"",
            "70 = \"cmd,/bin/rm\"",
            "70 = \"x\"",
        ] {
            let n = NodeFile::of(&format!("[functions]\n{bad}")).unwrap();
            assert!(render(&n, true).is_err(), "{bad}");
        }
    }
}
