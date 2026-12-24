//! Changing single settings in Asterisk's configuration files, so that the
//! rest of what AllStarLink ships, and its comments, stay.

/// A file's lines.
pub struct Conf(Vec<String>);

/// Module loader lines, of which a module has one.
const LOADS: [&str; 5] = ["load", "noload", "preload", "require", "preload-require"];

/// `key = value ; comment`, or `#include "x"`, as key, value and where the
/// value is.
fn parse(line: &str) -> Option<(&str, &str)> {
    let l = line.trim();
    if l.starts_with('#') {
        return Some(l.split_once(' ').unwrap_or((l, "")));
    }
    if l.is_empty() || l.starts_with([';', '[']) {
        return None;
    }
    let (key, value) = l.split_once('=')?;
    let value = value.strip_prefix('>').unwrap_or(value);
    Some((key.trim(), value[..comment_at(value)].trim()))
}

/// Where a comment starts; `\;` isn't one.
fn comment_at(s: &str) -> usize {
    let b = s.as_bytes();
    let is = |i: &usize| b[*i] == b';' && (*i == 0 || b[*i - 1] != b'\\');
    (0..b.len()).find(is).unwrap_or(s.len())
}

/// A section's name, if this line starts one.
fn header(line: &str) -> Option<&str> {
    line.strip_prefix('[')?.split_once(']').map(|(n, _)| n)
}

/// What tells lines of the same key apart, where it may come repeatedly.
fn identity<'a>(key: &str, value: &'a str) -> &'a str {
    match key {
        // number:password@server
        "register" => value.split(':').next().unwrap_or(value),
        _ => value,
    }
}

/// A section's name without the template it may be given with:
/// `41759(node-main)`.
fn bare(section: &str) -> &str {
    section.split('(').next().unwrap_or(section)
}

fn line(key: &str, value: &str) -> String {
    if key.starts_with('#') {
        return format!("{key} {value}");
    }
    let sep = if key == "register" { "=>" } else { "=" };
    format!("{key} {sep} {value}").trim_end().into()
}

impl Conf {
    pub fn new(text: &str) -> Conf {
        Conf(text.lines().map(String::from).collect())
    }

    pub fn text(&self) -> String {
        self.0.iter().map(|l| format!("{l}\n")).collect()
    }

    /// The lines of a section after its header, up to its last setting.
    fn section(&self, name: &str) -> Option<std::ops::Range<usize>> {
        let start = self.0.iter().position(|l| header(l) == Some(name))? + 1;
        let next = self.0[start..].iter().position(|l| header(l).is_some());
        let end = next.map_or(self.0.len(), |n| start + n);
        let last = self.0[start..end].iter().rposition(|l| parse(l).is_some());
        Some(start..last.map_or(start, |n| start + n + 1))
    }

    /// The same, made at the end of the file if there is none. `name` may
    /// have its template with it: `41759(node-main)`.
    fn section_or_new(&mut self, name: &str) -> std::ops::Range<usize> {
        let (bare, template) = match name.split_once('(') {
            Some((n, _)) => (n, &name[n.len()..]),
            None => (name, ""),
        };
        if let Some(r) = self.section(bare) {
            return r;
        }
        if self.0.last().is_some_and(|l| !l.is_empty()) {
            self.0.push(String::new());
        }
        self.0.push(format!("[{bare}]{template}"));
        self.0.len()..self.0.len()
    }

    fn find(&self, r: std::ops::Range<usize>, is: impl Fn(&str, &str) -> bool) -> Vec<usize> {
        r.filter(|&i| parse(&self.0[i]).is_some_and(|(k, v)| is(k, v)))
            .collect()
    }

    /// Whether the section has the key (and, for one that repeats, this
    /// item).
    pub fn has(&self, section: &str, key: &str, item: Option<&str>) -> bool {
        let bare = bare(section);
        let same = |v: &str| item.is_none_or(|x| identity(key, x) == identity(key, v));
        self.section(bare)
            .is_some_and(|r| !self.find(r, |k, v| k == key && same(v)).is_empty())
    }

    fn comment_out(&mut self, i: usize) {
        self.0[i] = format!("; {}", self.0[i]);
    }

    /// Put `new` on line `i`, keeping its comment, unless it says that
    /// already.
    fn put(&mut self, i: usize, key: &str, value: &str) {
        let old = &self.0[i];
        if parse(old) == Some((key, value)) {
            return;
        }
        let note = if key.starts_with('#') {
            ""
        } else {
            &old[comment_at(old)..]
        };
        let new = line(key, value);
        self.0[i] = match note {
            "" => new,
            n => format!("{new:<36} {n}"),
        };
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        let r = self.section_or_new(section);
        let end = r.end;
        match *self.find(r, |k, _| k == key) {
            [] => self.0.insert(end, line(key, value)),
            // Which of several counts depends on who reads them.
            [first, ref more @ ..] => {
                self.put(first, key, value);
                more.iter().for_each(|&i| self.comment_out(i));
            }
        }
    }

    /// Have a line for `item` among those of a key that repeats.
    pub fn add(&mut self, section: &str, key: &str, item: &str) {
        let r = self.section_or_new(section);
        let is_load = LOADS.contains(&key);
        let same = |k: &str, v: &str| {
            (k == key || (is_load && LOADS.contains(&k))) && identity(key, v) == identity(key, item)
        };
        match *self.find(r.clone(), same) {
            [] => {
                let others = self.find(r.clone(), |k, _| k == key);
                let at = others.last().map_or(r.end, |i| i + 1);
                self.0.insert(at, line(key, item));
            }
            [first, ref more @ ..] => {
                self.put(first, key, item);
                more.iter().for_each(|&i| self.comment_out(i));
            }
        }
    }

    pub fn unset(&mut self, section: &str, key: &str) {
        let Some(r) = self.section(bare(section)) else {
            return;
        };
        for i in self.find(r, |k, _| k == key) {
            self.comment_out(i);
        }
    }

    /// Take a section out.
    pub fn remove(&mut self, section: &str) {
        if let Some(r) = self.section(bare(section)) {
            self.0.drain(r.start - 1..r.end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RPT: &str = "\
[general]
; node lookups
node_lookup_method=both

[1999](node-main)
rxchannel = SimpleUSB/1999

; about the next one
[node-main](!)
hangtime = 1000         ; squelch tail
;totime = 1
unlinkedct = ct2
";

    fn edited(text: &str, f: impl Fn(&mut Conf)) -> String {
        let mut c = Conf::new(text);
        f(&mut c);
        let once = c.text();
        // Again changes nothing.
        let mut c = Conf::new(&once);
        f(&mut c);
        assert_eq!(c.text(), once);
        once
    }

    #[test]
    fn settings_change_and_the_rest_stays() {
        let out = edited(RPT, |c| {
            c.set("node-main", "hangtime", "100");
            c.set("node-main", "totime", "60000");
            c.unset("node-main", "unlinkedct");
            c.remove("1999");
            c.set("41759(node-main)", "duplex", "1");
            c.set("41759(node-main)", "linkunkeyct_1997", "");
            c.add("41759(node-main)", "#tryinclude", "\"custom/x.conf\"");
            c.add("41759(node-main)", "#tryinclude", "\"custom/y.conf\"");
        });
        let want = "\
[general]
; node lookups
node_lookup_method=both


; about the next one
[node-main](!)
hangtime = 100                       ; squelch tail
;totime = 1
; unlinkedct = ct2
totime = 60000

[41759](node-main)
duplex = 1
linkunkeyct_1997 =
#tryinclude \"custom/x.conf\"
#tryinclude \"custom/y.conf\"
";
        assert_eq!(out, want);
    }

    #[test]
    fn a_section_given_with_its_template_is_the_same_one() {
        let text =
            "[41759](node-main)\nduplex = 1\ntotime = 60000\n\n[1999](node-main)\nduplex = 2\n";
        let out = edited(text, |c| {
            c.unset("41759(node-main)", "totime");
            c.remove("1999(node-main)");
        });
        assert_eq!(out, "[41759](node-main)\nduplex = 1\n; totime = 60000\n\n");
    }

    #[test]
    fn a_module_is_loaded_or_not() {
        let text = "[modules]\nautoload = no\nnoload => chan_usrp.so ; USRP\nload = a.so\nload = b.so\n\n[global]\n";
        let out = edited(text, |c| {
            c.add("modules", "load", "chan_usrp.so");
            c.add("modules", "load", "a.so");
            c.add("modules", "noload", "b.so");
            c.add("modules", "load", "new.so");
        });
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines,
            [
                "[modules]",
                "autoload = no",
                "load = chan_usrp.so                  ; USRP",
                "load = a.so",
                "load = new.so",
                "noload = b.so",
                "",
                "[global]"
            ]
        );
    }

    #[test]
    fn a_registration_is_told_by_its_node() {
        let text = "[registrations]\nregister => 2000:old@x.org\n";
        let out = edited(text, |c| {
            c.add("registrations", "register", "2000:new@x.org");
            c.add("registrations", "register", "3000:pw@x.org");
        });
        assert_eq!(
            out,
            "[registrations]\nregister => 2000:new@x.org\nregister => 3000:pw@x.org\n"
        );
        let c = Conf::new(&out);
        assert!(c.has("registrations", "register", Some("3000:else@x.org")));
        assert!(!c.has("registrations", "register", Some("4000:pw@x.org")));
    }
}
