//! The action language. One action per line; a line runs only once its newline has arrived.
//! Digits are used because three digits cost one token; see docs/GOALS.md for the measurements.

/// Pixel column and row in the image the model was shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct P { pub x: u16, pub y: u16 }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Chord { pub cmd: bool, pub ctrl: bool, pub alt: bool, pub shift: bool, pub fun: bool, pub key: String, pub times: u16, /// How long to hold it down, in milliseconds; 0 is a tap.
    pub hold: u16 }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Click(P, u16), Double(P), Right(P), Move(P), Drag(Vec<P>), Scroll(P, i32, i32),
    Keys(Vec<Chord>), Type(String),
    /// Start an app by name and bring it to the front.
    Open(String),
    /// Click, or just wait for, the thing with this text on it. It may not be on the screen yet.
    Name(String), See(String),
    /// Wait without looking: so long after the last timed line, or until the clock shows this second (tenths).
    Pause(u16), At(u16),
    Look(P), Wait(Option<u16>), Until(P, u16), Ask(String), Done(String),
    Hit { a: P, b: P, max: u16, secs: u16 }, Off, Free,
    /// A rule: when something enters the box (or, with `once`, when the box changes at all), do this.
    When { a: P, b: P, once: bool, act: std::boxed::Box<Action> },
    Say(String), Mark(P, String), Box(P, P, String), Note(String),
}

impl Action {
    /// Ends the reply: the model wants to see the result or hear from the user.
    pub fn yields(&self) -> bool { matches!(self, Action::Look(_) | Action::Wait(_) | Action::Until(..) | Action::Ask(_) | Action::Done(_)) }
    /// Reaches the computer as mouse or keyboard input.
    pub fn is_input(&self) -> bool {
        matches!(self, Action::Click(..) | Action::Double(_) | Action::Right(_) | Action::Move(_) | Action::Drag(_) | Action::Scroll(..) | Action::Keys(_) | Action::Type(_) | Action::Open(_) | Action::Name(_) | Action::See(_) | Action::Pause(_) | Action::At(_))
    }
    pub fn point(&self) -> Option<P> {
        match self {
            Action::Click(p, _) | Action::Double(p) | Action::Right(p) | Action::Move(p) | Action::Scroll(p, ..) => Some(*p),
            Action::Drag(v) => v.first().copied(),
            _ => None,
        }
    }
    /// Every point in the action, so all of them can be checked against the image.
    pub fn points(&self) -> Vec<P> {
        match self {
            Action::Drag(v) => v.clone(),
            Action::Look(p) | Action::Until(p, _) | Action::Mark(p, _) => vec![*p],
            Action::Hit { a, b, .. } | Action::Box(a, b, _) => vec![*a, *b],
            Action::When { a, b, act, .. } => [vec![*a, *b], act.points()].concat(),
            a => a.point().into_iter().collect(),
        }
    }
    pub fn encode(&self) -> String {
        let p = |p: &P| format!("{:03}{:03}", p.x, p.y);
        match self {
            Action::Click(a, 1) => p(a),
            Action::Click(a, n) => format!("{}*{n}", p(a)),
            Action::Double(a) => format!("d{}", p(a)),
            Action::Right(a) => format!("r{}", p(a)),
            Action::Move(a) => format!("m{}", p(a)),
            Action::Drag(v) => format!("g{}", v.iter().map(p).collect::<String>()),
            Action::Scroll(a, dy, 0) => format!("s{}{dy:+}", p(a)),
            Action::Scroll(a, dy, dx) => format!("s{}{dy:+}{dx:+}", p(a)),
            Action::Keys(c) => format!("k {}", c.iter().map(|c| {
                let mut s = String::new();
                for (on, n) in [(c.cmd, "cmd+"), (c.ctrl, "ctrl+"), (c.alt, "alt+"), (c.shift, "shift+"), (c.fun, "fn+")] { if on { s += n } }
                s += &c.key;
                if c.hold != 0 { s += &format!("~{}", c.hold) }
                if c.times != 1 { s += &format!("*{}", c.times) }
                s
            }).collect::<Vec<_>>().join(" ")),
            Action::Type(t) => format!("t {}", escape(t)),
            Action::Open(t) => format!("open {t}"),
            Action::Name(t) => format!("c {}", escape(t)),
            Action::Pause(n) => format!("p {n}"),
            Action::At(n) => if n % 10 == 0 { format!("at {}", n / 10) } else { format!("at {}.{}", n / 10, n % 10) },
            Action::See(t) => format!("see {}", escape(t)),
            Action::Look(a) => format!("z{}", p(a)),
            Action::Wait(None) => "w".into(),
            Action::Wait(Some(n)) => format!("w {n}"),
            Action::Until(a, n) => format!("until {} {n}", p(a)),
            Action::Hit { a, b, max, secs } => format!("hit {}{} {max} {secs}", p(a), p(b)),
            Action::When { a, b, once, act } => format!("{} {}{} {}", if *once { "once" } else { "when" }, p(a), p(b), act.encode()),
            Action::Off => "off".into(),
            Action::Free => "free".into(),
            Action::Say(t) => format!("say {}", escape(t)),
            Action::Mark(a, t) => format!("mark {} {}", p(a), escape(t)),
            Action::Box(a, b, t) => format!("box {}{} {}", p(a), p(b), escape(t)),
            Action::Ask(t) => format!("ask {}", escape(t)),
            Action::Note(t) => format!("note {}", escape(t)),
            Action::Done(t) if t.is_empty() => "done".into(),
            Action::Done(t) => format!("done {}", escape(t)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Line { Act(Action), Bad(String), Prose }

pub const MAX_LINE: usize = 8192;

/// Turns streamed bytes into complete lines. Never emits anything for an unfinished line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Parser { buf: Vec<u8> }

impl Parser {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Line> {
        let mut out = vec![];
        for &b in bytes {
            if b == b'\n' { out.extend(line(&std::mem::take(&mut self.buf))) }
            else if self.buf.len() <= MAX_LINE { self.buf.push(b) } // one byte over the limit marks it as too long
        }
        out
    }
    /// The reply ended. A leftover line counts only if the model stopped on its own.
    pub fn finish(&mut self, normal: bool) -> Option<Line> {
        let rest = std::mem::take(&mut self.buf);
        if normal { line(&rest) } else { None }
    }
    pub fn reset(&mut self) { self.buf.clear() }
}

fn line(b: &[u8]) -> Option<Line> {
    let b = b.strip_suffix(b"\r").unwrap_or(b);
    if b.is_empty() { return None }
    let quote = || String::from_utf8_lossy(b).chars().take(60).collect::<String>();
    if b.len() > MAX_LINE { return Some(Line::Bad(quote())) }
    Some(match std::str::from_utf8(b).ok().and_then(parse) { Some(a) => Line::Act(a), None if is_prose(b) => Line::Prose, None => Line::Bad(quote()) })
}

/// Thinking out loud, not a garbled action: at least three words, starting with a capital letter, and no word that names an action.
/// Skipping it is safe because no action could have been meant. Anything else unreadable stops the reply.
fn is_prose(b: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(b) else { return false };
    s.starts_with(|c: char| c.is_ascii_uppercase()) && s.split_whitespace().count() >= 3 && !s.split_whitespace().next().is_some_and(|w| VERBS.contains(&w.to_lowercase().as_str()))
}
const VERBS: &[&str] = &["t", "open", "k", "w", "c", "p", "at", "see", "d", "r", "m", "g", "s", "z", "until", "hit", "when", "once", "off", "free", "say", "mark", "box", "ask", "note", "done"];

fn digits3(s: &str) -> Option<(u16, &str)> {
    let h = s.get(..3)?;
    if !h.bytes().all(|c| c.is_ascii_digit()) { return None }
    Some((h.parse().ok()?, &s[3..]))
}
fn point(s: &str) -> Option<(P, &str)> {
    let (x, s) = digits3(s)?;
    let (y, s) = digits3(s.strip_prefix(',').unwrap_or(s))?;
    Some((P { x, y }, s))
}
fn only(s: &str) -> Option<P> { let (p, r) = point(s)?; r.is_empty().then_some(p) }
fn num(s: &str) -> Option<u16> { if (1..=4).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit()) { s.parse().ok() } else { None } }

/// Waits longer than a minute are shortened to one: a long number here is never worth stopping the reply for.
fn millis(s: &str) -> Option<u16> { if (1..=9).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit()) { Some(s.parse::<u32>().ok()?.min(60000) as u16) } else { None } }

fn parse(s: &str) -> Option<Action> {
    use Action::*;
    if s.as_bytes()[0].is_ascii_digit() {
        let (p, r) = point(s)?;
        if r.is_empty() { return Some(Click(p, 1)) }
        let n = num(r.strip_prefix('*')?)?;
        return (1..=50).contains(&n).then_some(Click(p, n));
    }
    let (verb, rest) = s.split_once(' ').map_or((s, None), |(v, r)| (v, Some(r)));
    match (verb, rest) {
        ("w", None) => return Some(Wait(None)),
        ("w", Some(n)) => return millis(n).map(|n| Wait(Some(n))),
        ("off", None) => return Some(Off),
        ("free", None) => return Some(Free),
        ("done", r) => return unescape(r.unwrap_or("")).map(Done),
        ("t", Some(t)) if !t.is_empty() => return unescape(t).map(Type),
        ("open", Some(t)) => return crate::launch::valid(t).then(|| Open(t.trim().into())),
        ("p", Some(n)) => return millis(n).map(Pause),
        ("at", Some(t)) => { let (s, d) = t.split_once('.').unwrap_or((t, "0")); let (s, d) = (num(s)?, num(d)?); return (s < 60 && d < 10).then_some(At(s * 10 + d)) }
        ("c", Some(t)) => return unescape(t).filter(|t| !t.trim().is_empty() && t.chars().count() <= 80).map(Name),
        ("see", Some(t)) => return unescape(t).filter(|t| !t.trim().is_empty() && t.chars().count() <= 80).map(See),
        ("say", Some(t)) => return unescape(t).map(Say),
        ("ask", Some(t)) => return unescape(t).map(Ask),
        ("note", Some(t)) => return unescape(t).map(Note),
        ("k", Some(c)) => return c.split(' ').map(chord).collect::<Option<Vec<_>>>().map(Keys),
        ("until", Some(r)) => { let (p, r) = point(r)?; return Some(Until(p, if r.is_empty() { 5000 } else { millis(r.strip_prefix(' ')?)? })) }
        ("mark", Some(r)) => { let (p, r) = point(r)?; return Some(Mark(p, unescape(r.strip_prefix(' ')?)?)) }
        ("box", Some(r)) => { let (a, r) = point(r)?; let (b, r) = point(r)?; return Some(Box(a, b, unescape(r.strip_prefix(' ').unwrap_or(r))?)) }
        ("when" | "once", Some(r)) => {
            let (a, r) = point(r)?; let (b, r) = point(r)?;
            // Any two opposite corners describe the same box.
            let (a, b) = (P { x: a.x.min(b.x), y: a.y.min(b.y) }, P { x: a.x.max(b.x), y: a.y.max(b.y) });
            let act = parse(r.strip_prefix(' ').filter(|r| !r.is_empty())?)?;
            return (b.x > a.x && b.y > a.y && matches!(act, Click(..) | Double(_) | Right(_) | Drag(_) | Keys(_))).then(|| When { a, b, once: verb == "once", act: std::boxed::Box::new(act) });
        }
        ("hit", Some(r)) => {
            let (a, r) = point(r)?; let (b, r) = point(r)?;
            let mut n = [20, 10];
            if !r.is_empty() {
                let v: Vec<_> = r.strip_prefix(' ')?.split(' ').map(num).collect::<Option<_>>()?;
                if v.len() > 2 { return None }
                n[..v.len()].copy_from_slice(&v);
            }
            return (b.x > a.x && b.y > a.y && n[0] >= 1 && (1..=120).contains(&n[1])).then_some(Hit { a, b, max: n[0], secs: n[1] });
        }
        _ => {}
    }
    let r = s.get(1..)?;
    match s.as_bytes()[0] {
        b'd' => only(r).map(Double),
        b'r' => only(r).map(Right),
        b'm' => only(r).map(Move),
        b'z' => only(r).map(Look),
        b'g' => { let mut v = vec![]; let mut r = r; while !r.is_empty() { let (p, n) = point(r)?; v.push(p); r = n } (v.len() >= 2).then_some(Drag(v)) }
        b's' => {
            let (p, r) = point(r)?;
            let sign = |s: &str| match s.as_bytes().first()? { b'+' => Some(1), b'-' => Some(-1), _ => None };
            let end = r.get(1..)?.find(['+', '-']).map_or(r.len(), |i| i + 1);
            let part = |s: &str| Some(sign(s)? * num(&s[1..])? as i32);
            Some(Scroll(p, part(&r[..end])?, if end < r.len() { part(&r[end..])? } else { 0 }))
        }
        _ => None,
    }
}

const NAMED: &[&str] = &["enter", "tab", "esc", "space", "backspace", "delete", "up", "down", "left", "right", "home", "end", "pgup", "pgdn", "plus", "star",
    "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12"];

fn chord(s: &str) -> Option<Chord> {
    // "*" and "+" also mark repeats and modifiers, so on their own they are the keys themselves.
    let s = match s { "*" => "star", "+" => "plus", s => s };
    let (s, times) = match s.split_once('*') { Some((a, n)) => (a, num(n).filter(|n| (1..=100).contains(n))?), None => (s, 1) };
    let (s, hold) = match s.split_once('~') { Some((a, n)) => (a, num(n).filter(|n| (1..=3000).contains(n))?), None => (s, 0) };
    let mut c = Chord { cmd: false, ctrl: false, alt: false, shift: false, fun: false, key: String::new(), times, hold };
    let mut parts: Vec<&str> = s.split('+').collect();
    let key = parts.pop()?;
    for m in parts { *match m { "cmd" | "command" | "super" | "meta" | "win" => &mut c.cmd, "ctrl" | "control" => &mut c.ctrl, "alt" | "option" => &mut c.alt, "shift" => &mut c.shift, "fn" => &mut c.fun, _ => return None } = true }
    // Other common names for the same keys. Refusing them only costs a turn.
    let key = match key { "escape" => "esc", "return" => "enter", "del" => "delete", "pageup" => "pgup", "pagedown" => "pgdn", "spacebar" => "space", k => k };
    let one = key.len() == 1 && (key.as_bytes()[0].is_ascii_lowercase() || key.as_bytes()[0].is_ascii_digit() || ",./;'[]\\-=`".contains(key));
    if !one && !NAMED.contains(&key) { return None }
    c.key = key.into();
    Some(c)
}

pub fn escape(s: &str) -> String { s.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t").replace('\r', "\\r") }
pub fn unescape(s: &str) -> Option<String> {
    let mut o = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        o.push(if c != '\\' { c } else { match it.next()? { 'n' => '\n', 't' => '\t', 'r' => '\r', '\\' => '\\', _ => return None } })
    }
    Some(o)
}
