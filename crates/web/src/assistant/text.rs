//! Words from the air and for it: call signs and digits in a transcript,
//! one-time codes to keep from the chat model, and text as it is spoken.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};
use regex::{Captures, Regex, RegexBuilder};
use std::sync::LazyLock;

const PHONETIC: &[&str] = &[
    "alpha", "alfa", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
    "juliet", "juliett", "kilo", "lima", "mike", "november", "oscar", "papa", "quebec", "romeo",
    "sierra", "tango", "uniform", "victor", "whiskey", "whisky", "xray", "yankee", "zulu",
];
const DIGIT: &[(&str, char)] = &[
    ("zero", '0'),
    ("one", '1'),
    ("two", '2'),
    ("three", '3'),
    ("four", '4'),
    ("five", '5'),
    ("six", '6'),
    ("seven", '7'),
    ("eight", '8'),
    ("nine", '9'),
    ("oh", '0'),
    ("niner", '9'),
    ("fife", '5'),
    ("tree", '3'),
];
/// What a digit is misheard as; trusted only between two digits.
const SOUNDS: &[(&str, char)] = &[
    ("for", '4'),
    ("to", '2'),
    ("too", '2'),
    ("won", '1'),
    ("ate", '8'),
];
const CALL: &str = r"(?:[AKNW][A-Z]?|V[AEY])\d[A-Z]{1,3}";

fn look(list: &[(&str, char)], w: &str) -> Option<char> {
    list.iter().find(|(k, _)| *k == w).map(|(_, d)| *d)
}

pub(super) fn any_case(pattern: &str) -> Regex {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .expect("a pattern in the source")
}

fn exact(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a pattern in the source")
}

fn digit_words() -> String {
    let w: Vec<&str> = DIGIT.iter().map(|(w, _)| *w).collect();
    w.join("|")
}

static WHOLE_CALL: LazyLock<Regex> = LazyLock::new(|| exact(&format!("^{CALL}$")));
static CALLS: LazyLock<Regex> = LazyLock::new(|| exact(CALL));
static CALL_WORD: LazyLock<Regex> = LazyLock::new(|| any_case(&format!(r"\b{CALL}\b")));

pub fn is_call(s: &str) -> bool {
    WHOLE_CALL.is_match(s)
}

fn words(text: &str) -> Vec<String> {
    static XRAY: LazyLock<Regex> = LazyLock::new(|| any_case("x-ray"));
    // "W 7" is often heard as "West 7".
    static WEST: LazyLock<Regex> = LazyLock::new(|| {
        any_case(&format!(
            r"\b(?:west|double[ -]?(?:u|you))[ ,-]*(\d|(?:{})\b)",
            digit_words()
        ))
    });
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| exact(r"[A-Za-z]+(?:[0-9]+[A-Za-z]*)*|[0-9]+[A-Za-z]*"));
    let text = XRAY.replace_all(text, "xray");
    let text = WEST.replace_all(&text, "W $1");
    WORD.find_iter(&text).map(|m| m.as_str().into()).collect()
}

/// Call signs in a transcript, written out or spelled phonetically.
pub fn find_calls(text: &str) -> Vec<String> {
    static PART: LazyLock<Regex> = LazyLock::new(|| exact(r"^(?:[A-Z]+[0-9][A-Z]*|[0-9][A-Z]+)$"));
    let mut found: Vec<String> = Vec::new();
    let mut run = String::new();
    let end = |run: &mut String, found: &mut Vec<String>| {
        found.extend(CALLS.find_iter(run).map(|m| m.as_str().to_string()));
        run.clear();
    };
    for w in words(text) {
        let (low, up) = (w.to_lowercase(), w.to_uppercase());
        let upper =
            w.chars().any(|c| c.is_ascii_uppercase()) && !w.chars().any(|c| c.is_ascii_lowercase());
        if is_call(&up) {
            end(&mut run, &mut found);
            found.push(up);
        } else if PHONETIC.contains(&low.as_str()) {
            run.push_str(&up[..1]);
        } else if let Some(d) = look(DIGIT, &low) {
            run.push(d);
        } else if w.bytes().all(|b| b.is_ascii_digit())
            || (upper && w.len() <= 3)
            || PART.is_match(&w)
        {
            run.push_str(&w);
        } else {
            end(&mut run, &mut found);
        }
    }
    end(&mut run, &mut found);
    let mut once: Vec<String> = Vec::new();
    for c in found {
        if !once.contains(&c) {
            once.push(c);
        }
    }
    once
}

/// Runs of digits said in a transcript. Digits in call signs don't count.
pub fn digit_runs(text: &str) -> Vec<String> {
    static SPELLED: LazyLock<Regex> = LazyLock::new(|| {
        let letter = format!("(?:{}|[a-z])", PHONETIC.join("|"));
        exact(&format!(
            r"\b{letter}(?: {letter})? ?(?:[0-9]|{})(?: {letter}\b){{1,3}}",
            digit_words()
        ))
    });
    let text = CALL_WORD.replace_all(text, " call ");
    let line = words(&text).join(" ").to_lowercase();
    let line = SPELLED.replace_all(&line, "call ");
    let toks: Vec<&str> = line.split_whitespace().collect();
    let number = |w: &str| w.bytes().all(|b| b.is_ascii_digit());
    let mut runs = vec![String::new()];
    for (i, w) in toks.iter().enumerate() {
        let run = runs.last_mut().expect("never empty");
        let digit_next = toks
            .get(i + 1)
            .is_some_and(|n| number(n) || look(DIGIT, n).is_some());
        if number(w) {
            run.push_str(w);
        } else if let Some(d) = look(DIGIT, w) {
            run.push(d);
        } else if let Some(d) = look(SOUNDS, w).filter(|_| !run.is_empty() && digit_next) {
            run.push(d);
        } else if *w != "and" {
            runs.push(String::new());
        }
    }
    runs.retain(|r| !r.is_empty());
    runs
}

// ---- one-time codes ----

pub const HIDDEN: &str = "(six digits)";
const FILLER: &str = " a again alright assistant code here i is it it's its my new no okay ok one s \
so sorry the this time try uh um yeah yes ";

/// The word that starts at `i`, if one does.
fn word_at(text: &str, i: usize) -> Option<&str> {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    if text[..i].chars().next_back().is_some_and(part) {
        return None;
    }
    let rest = &text[i..];
    let len = rest.find(|c| !part(c)).unwrap_or(rest.len());
    (len > 0).then(|| &rest[..len])
}

/// Where the digit that starts at `i`, a figure or a word, ends.
fn digit_at(text: &str, i: usize) -> Option<usize> {
    if text.as_bytes().get(i).is_some_and(|b| b.is_ascii_digit()) {
        return Some(i + 1);
    }
    let w = word_at(text, i)?;
    look(DIGIT, &w.to_lowercase()).map(|_| i + w.len())
}

/// The same for a word that only sounds like one: "one two for", but not
/// "146 to 147".
fn sound_at(text: &str, i: usize) -> Option<usize> {
    let w = word_at(text, i)?;
    look(SOUNDS, &w.to_lowercase())?;
    let figure = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut before = text[..i].chars().rev();
    let mut after = text[i + w.len()..].chars();
    let near =
        |space: Option<char>, c: Option<char>| space.is_some_and(char::is_whitespace) && figure(c);
    if near(before.next(), before.next()) || near(after.next(), after.next()) {
        return None;
    }
    Some(i + w.len())
}

/// Past what people and transcripts put between digits.
fn past_gap(text: &str, mut i: usize) -> usize {
    loop {
        let mut c = text[i..].chars();
        i += match c.next() {
            Some(a) if a.is_whitespace() || a == ',' || a == '-' => a.len_utf8(),
            Some('.') if c.next().is_some_and(char::is_whitespace) => 1,
            _ => return i,
        };
    }
}

/// Where the code that starts at `i` ends: six digits, no more.
fn code_at(text: &str, i: usize) -> Option<usize> {
    if text[..i].ends_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let mut end = digit_at(text, i)?;
    for n in 2..=6 {
        let at = past_gap(text, end);
        end = digit_at(text, at).or_else(|| (n < 6).then(|| sound_at(text, at)).flatten())?;
    }
    let after = &text[end..];
    let decimal = after.starts_with('.') && digit_at(text, end + 1).is_some();
    (!decimal && digit_at(text, past_gap(text, end)).is_none()).then_some(end)
}

/// Without one-time codes, for the chat model, the log and the memory: a
/// printed code stays good until used. Six-digit node numbers stay.
pub fn hide_codes(text: &str) -> String {
    static NODE: LazyLock<Regex> =
        LazyLock::new(|| any_case(r"\b(?:node|(?:link|connect) to)(?: number)?[\s,]*$"));
    let mut out = String::new();
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        if let Some(end) = code_at(text, i) {
            let node = NODE.is_match(&text[..i]);
            out.push_str(if node { &text[i..end] } else { HIDDEN });
            i = end;
        } else {
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// Whether an over is a code and nothing to act on.
pub fn only_a_code(text: &str) -> bool {
    let rest = hide_codes(text);
    if !rest.contains(HIDDEN) {
        return false;
    }
    let rest = rest.replace(HIDDEN, "");
    words(&CALL_WORD.replace_all(&rest, ""))
        .iter()
        .all(|w| FILLER.contains(&format!(" {} ", w.to_lowercase())))
}

/// Whether the chat model says what only the program may: that it needs a
/// code (when nothing waits for one), or what came of one.
pub fn oversteps(content: &str, waiting: bool) -> bool {
    static DIALS: LazyLock<Regex> = LazyLock::new(|| exact(r"\bstar\b|\*"));
    static ASKS: LazyLock<Regex> = LazyLock::new(|| {
        any_case(
            r"\b(?:read|give|tell|say|send|need|repeat|enter|provide|without)\b[^.?!]{0,30}\bcodes?\b",
        )
    });
    static JUDGES: LazyLock<Regex> = LazyLock::new(|| {
        any_case(
            r"\bcodes?\b[^.?!]{0,30}\b(?:accepted|rejected|invalid|expired|wrong|incorrect|worked|failed)\b|\b(?:wrong|invalid|incorrect|bad) (?:one-time )?code\b",
        )
    });
    // How to dial something is fine.
    !DIALS.is_match(content) && (JUDGES.is_match(content) || (!waiting && ASKS.is_match(content)))
}

// ---- speech ----

fn spell(s: &str) -> String {
    let c: Vec<String> = s.chars().map(String::from).collect();
    c.join(" ")
}

/// Text as the speech model should read it: no markup, call signs letter by
/// letter, frequencies and node numbers digit by digit.
pub fn spoken(text: &str) -> String {
    static LINK: LazyLock<Regex> = LazyLock::new(|| exact(r"https?://\S+|[*_`#>|]+"));
    static BIG_CALL: LazyLock<Regex> = LazyLock::new(|| exact(&format!(r"\b{CALL}\b")));
    static MHZ: LazyLock<Regex> =
        LazyLock::new(|| exact(r"\b(4[0-9][0-9]|1[34][0-9])\.([0-9]{2,4})\b"));
    static NODE: LazyLock<Regex> = LazyLock::new(|| any_case(r"\b(node )([0-9]{4,7})\b"));
    let text = LINK.replace_all(text, "");
    let text = BIG_CALL.replace_all(&text, |m: &Captures| spell(&m[0]));
    let text = MHZ.replace_all(&text, |m: &Captures| {
        let frac = match m[2].trim_end_matches('0') {
            "" => "0",
            f => f,
        };
        format!("{} {} point {}", &m[1][..1], &m[1][1..], spell(frac))
    });
    let text = NODE.replace_all(&text, |m: &Captures| format!("{}{}", &m[1], spell(&m[2])));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` cut at the last sentence that fits in `limit` characters, else at
/// a word.
pub fn clip(text: &str, limit: usize) -> &str {
    let Some((cut, _)) = text.char_indices().nth(limit) else {
        return text;
    };
    let mut ends = text.char_indices().filter(|&(i, c)| {
        let after = i + c.len_utf8();
        ".?!".contains(c) && after <= cut && text[after..].starts_with(char::is_whitespace)
    });
    if let Some((i, _)) = ends.next_back() {
        return &text[..=i];
    }
    text[..cut]
        .trim_end_matches(|c: char| !c.is_whitespace())
        .trim_end_matches(|c: char| c.is_whitespace() || c == ',' || c == ';')
}

pub fn duration(secs: f64) -> String {
    let m = (secs.max(0.0) / 60.0) as i64;
    let parts: Vec<String> = [(m / 1440, "day"), (m / 60 % 24, "hour"), (m % 60, "minute")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .take(2)
        .map(|(n, w)| format!("{n} {w}{}", if n == 1 { "" } else { "s" }))
        .collect();
    if parts.is_empty() {
        return format!("{} seconds", secs.max(0.0) as i64);
    }
    parts.join(" ")
}

/// Times as people at the site say them.
#[derive(Clone)]
pub struct Local(pub TimeZone);

impl Local {
    pub fn now(&self) -> Zoned {
        Timestamp::now().to_zoned(self.0.clone())
    }

    pub fn at(&self, ms: i64) -> Zoned {
        Timestamp::from_millisecond(ms)
            .unwrap_or_default()
            .to_zoned(self.0.clone())
    }

    /// "7:05 PM", with the day when it isn't today.
    pub fn time(&self, ms: i64) -> String {
        let t = self.at(ms);
        if t.date() == self.now().date() {
            return self.clock(ms);
        }
        t.strftime("%a %b %-d %-I:%M %p").to_string()
    }

    pub fn clock(&self, ms: i64) -> String {
        self.at(ms).strftime("%-I:%M %p").to_string()
    }

    /// Unix ms of a time on a day.
    pub fn ms(&self, day: Date, hour: i8, minute: i8) -> Option<i64> {
        let t = day.at(hour, minute, 0, 0).to_zoned(self.0.clone()).ok()?;
        Some(t.timestamp().as_millisecond())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_signs_as_people_say_them() {
        for (text, want) in [
            ("KF7HVM, this is W7DG.", &["KF7HVM", "W7DG"][..]),
            (
                "this is kilo foxtrot seven hotel victor mike, what's busy?",
                &["KF7HVM"],
            ),
            ("This is N7 Delta Echo Mike", &["N7DEM"]),
            ("K F 7 H V M testing", &["KF7HVM"]),
            ("This is West 7, ABC", &["W7ABC"]),
            ("double-u seven alpha bravo charlie", &["W7ABC"]),
            ("Seven miles west 7 of us talked.", &[]),
            ("What was on 146.52 at 7 tonight? I missed it.", &[]),
        ] {
            assert_eq!(find_calls(text), want, "{text}");
        }
    }

    #[test]
    fn digits_as_people_say_them() {
        for (text, want) in [
            ("The code is 1 2 3 4 5 6.", &["123456"][..]),
            ("123-456", &["123456"]),
            (
                "KF7HVM, one two tree, fower no, four five niner",
                &["123", "459"],
            ),
            ("one two three for five six", &["123456"]),
            (
                "Kilo foxtrot seven hotel victor mike. Zero one two, three four five.",
                &["012345"],
            ),
            ("this is W7DG, code 001122", &["001122"]),
        ] {
            assert_eq!(digit_runs(text), want, "{text}");
        }
    }

    #[test]
    fn codes_are_hidden_and_numbers_are_not() {
        for (text, hidden) in [
            ("one two three for five six", true),
            ("123. 456.", true),
            ("It's 1, 2, 3, 4, 5, 6", true),
            ("Link to node 590123", false),
            ("What's busy between 144 and 148?", false),
            ("146.520 or 146.880, 7 30 to 8 30", false),
            ("from 146 to 147", false),
            ("1234567", false),
            ("Größe – 12345é6", false),
        ] {
            assert_eq!(hide_codes(text).contains(HIDDEN), hidden, "{text}");
        }
        assert!(only_a_code("W7DG, the code is 123 456"));
        assert!(!only_a_code("unlink it with 123 456"));
        assert!(!only_a_code("the code is"));
    }

    #[test]
    fn the_model_may_say_how_to_dial() {
        for fine in [
            "Key star 8 8, the code, then 7. Give the code by DTMF.",
            "The Q code QTH.",
        ] {
            assert!(!oversteps(fine, false), "{fine}");
        }
        assert!(oversteps("Read me the one-time code.", false));
        assert!(!oversteps("Read me the one-time code.", true));
        assert!(oversteps("Code not accepted.", true));
    }

    #[test]
    fn speech() {
        assert_eq!(
            spoken("**W7DG** had a net on 146.880 and node 2000 was linked for 12 minutes."),
            "W 7 D G had a net on 1 46 point 8 8 and node 2 0 0 0 was linked for 12 minutes."
        );
        let clip = |t, n| super::clip(t, n);
        assert_eq!(
            clip("One net. Two on 147.26, three on 146.88.", 24),
            "One net."
        );
        assert_eq!(
            clip("Nets on 147.04, 147.26 and 146.88", 20),
            "Nets on 147.04"
        );
        assert_eq!(clip("All of it. Fits.", 16), "All of it. Fits.");
        assert_eq!(duration(90_000.0), "1 day 1 hour");
        assert_eq!(duration(12.4), "12 seconds");
    }
}
