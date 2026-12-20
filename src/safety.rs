//! Local rules that can pause or refuse an action. They can never choose one, and no line the model writes turns them off.

use crate::{grammar::{Action, Chord}, sched::Verdict};

/// What the operating system says about the thing an action would touch. Empty when it says nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target { pub app: String, pub role: String, pub labels: Vec<String>, pub secure_field: bool, pub default_button: String,
    /// The app did not answer, so nothing is known about this place. Unknown is not the same as harmless.
    pub silent: bool }

#[derive(Clone, Debug, Default)]
pub struct Policy { pub apps: Vec<String>, pub strict: bool,
    /// Wait for the user's yes before risky actions. Off by default: noground then never stops to ask.
    pub ask: bool }

const RISKY: &[&str] = &["send", "send now", "post", "publish", "reply all", "tweet", "submit", "delete", "remove", "trash", "move to trash", "erase", "empty trash", "discard", "don't save", "format",
    "pay", "buy", "purchase", "place order", "order now", "checkout", "check out", "donate", "transfer", "confirm", "sign in", "log in", "unsubscribe", "uninstall", "reset", "shut down", "restart", "overwrite", "replace"];
const CHAT_APPS: &[&str] = &["messages", "mail", "slack", "discord", "whatsapp", "telegram", "signal", "microsoft teams", "outlook"];

fn words(s: &str) -> String { let w: Vec<String> = s.to_lowercase().replace('’', "'").split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).map(Into::into).collect(); format!(" {} ", w.join(" ")) }
/// The risky phrase in a button label, if any. Long text is content, not a button.
pub fn risky(label: &str) -> Option<&'static str> {
    if label.chars().count() > 60 { return None }
    let w = words(label);
    RISKY.iter().copied().filter(|r| w.contains(&words(r))).max_by_key(|r| r.len())
}

/// Keys that end the user's session or take the computer away from them: never sent.
/// The list follows Freefall's (github.com/walidboulanouar/freefall, MIT), which found that Control-Command-Q locks
/// the screen even when it is sent to a single app.
pub fn session_key(c: &Chord) -> Option<&'static str> {
    let k = c.key.as_str();
    match (c.cmd, c.ctrl, c.alt, c.shift, k) {
        (true, true, _, _, "q") => Some("lock the screen"),
        (true, false, _, true, "q") => Some("log out"),
        (true, _, true, _, "esc") => Some("force quit apps"),
        (false, true, true, _, "delete" | "backspace") => Some("end the session"),
        (true, false, false, false, "l") if cfg!(target_os = "linux") => Some("lock the screen"),
        _ => None,
    }
}

/// Keys that quit an app or close a window or tab. Always asked about, even without --strict: work can be lost.
pub fn closing_key(c: &Chord) -> Option<&'static str> {
    match (c.cmd, c.ctrl, c.alt, c.key.as_str()) {
        (true, false, false, "q") | (false, true, false, "q") => Some("quit the app"),
        (true, false, false, "w") | (false, true, false, "w") | (false, true, false, "f4") => Some("close this window or tab"),
        (false, false, true, "f4") => Some("close this window"),
        _ => None,
    }
}

const TERMINALS: &[&str] = &["terminal", "iterm", "iterm2", "xterm", "uxterm", "gnome-terminal", "gnome-terminal-server", "konsole", "alacritty", "kitty", "wezterm", "wezterm-gui", "ghostty", "warp", "xfce4-terminal", "tilix", "terminator", "urxvt", "st", "foot", "hyper", "tabby", "lxterminal", "mate-terminal", "qterminal", "ptyxis", "console"];
pub fn is_terminal(app: &str) -> bool { let a = app.to_lowercase(); TERMINALS.contains(&a.as_str()) || a.ends_with("-terminal") || a.ends_with(" terminal") }

/// Shell text that must never be typed into a terminal, whoever asked for it. Returns what it would do.
/// Quoting tricks, line continuations and spacing are undone first, so `r''m -r\\\n f /` is still rm -rf /.
pub fn dangerous_command(text: &str) -> Option<&'static str> {
    let t = unshell(text);
    let flat: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    if flat.contains(":(){:|:&};:") || flat.contains("(){:|:&}") { return Some("start a fork bomb") }
    let fetches = |w: &str| matches!(w, "curl" | "wget" | "fetch" | "aria2c" | "http" | "iwr" | "invoke-webrequest" | "irm" | "invoke-restmethod");
    let runs = |w: &str| matches!(w, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "python" | "python3" | "perl" | "ruby" | "node" | "php" | "iex" | "invoke-expression" | "source" | ".");
    let has_fetch = t.split(|c: char| !(c.is_alphanumeric() || c == '-')).any(fetches);
    // Downloaded code run straight away: curl … | sh, sh <(curl …), sh -c "$(curl …)", eval "$(curl …)".
    if has_fetch && (t.contains("<(") || t.contains("$(") || t.contains('`')) && t.split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '-')).any(|w| runs(w) || w == "eval") { return Some("run code straight from the internet") }
    for command in t.split(|c| matches!(c, ';' | '\n' | '&')).flat_map(|c| c.split("||")) {
        let stages: Vec<Vec<&str>> = command.split('|').map(|s| words_of(s)).collect();
        let mut fed = None::<&'static str>;
        for st in &stages {
            let Some(&first) = st.first() else { continue };
            if let Some(f) = fed { if runs(first) { return Some(f) } }
            if fetches(first) { fed = Some("run code straight from the internet") }
            if first == "base64" && st.iter().any(|w| matches!(*w, "-d" | "--decode" | "-D")) || first == "xxd" && st.contains(&"-r") { fed = Some("run hidden code") }
            if let Some(d) = one_command(st) { return Some(d) }
        }
    }
    None
}

/// The words of one simple command, without the wrappers that only change how it runs.
fn words_of(s: &str) -> Vec<&str> {
    let mut w: Vec<&str> = s.split_whitespace().collect();
    while let Some(&f) = w.first() { if matches!(f, "env" | "command" | "exec" | "nohup" | "time" | "nice" | "builtin" | "then" | "do" | "else" | "{" | "(") || f.contains('=') && !f.starts_with('-') { w.remove(0); } else { break } }
    w
}

fn one_command(w: &[&str]) -> Option<&'static str> {
    let first = *w.first()?;
    let args = &w[1..];
    if matches!(first, "sudo" | "doas" | "su" | "pkexec") { return Some("run something as the administrator") }
    if matches!(first, "shutdown" | "reboot" | "halt" | "poweroff") || first == "systemctl" && args.iter().any(|a| matches!(*a, "poweroff" | "reboot" | "halt")) { return Some("shut the computer down") }
    if first.starts_with("mkfs") || first == "diskutil" && args.iter().any(|a| a.starts_with("erase") || *a == "zerodisk" || *a == "partitiondisk") { return Some("erase a disk") }
    if first == "dd" && args.iter().any(|a| a.starts_with("of=/dev/")) { return Some("write over a disk") }
    if w.iter().zip(w.iter().skip(1)).any(|(a, b)| a.ends_with('>') && b.starts_with("/dev/") && !b.starts_with("/dev/null") && !b.starts_with("/dev/std") && !b.starts_with("/dev/tty")) || w.iter().any(|a| a.starts_with(">/dev/sd") || a.starts_with(">/dev/nvme") || a.starts_with(">/dev/disk")) { return Some("write over a disk") }
    let flags: String = args.iter().filter(|a| a.starts_with('-') && !a.starts_with("--")).flat_map(|a| a.chars().skip(1)).collect::<String>().to_lowercase();
    let long = |f: &str| args.contains(&f);
    let everything = |a: &&str| matches!(*a, "/" | "/*" | "~" | "~/" | "~/*" | "$home" | "$home/" | "${home}" | "${home}/" | "$home/*" | ".." | "../" | "/home" | "/users" | "/etc" | "/usr" | "/var" | "/bin" | "/system" | "/library" | "/opt" | "/boot" | "/root");
    if first == "rm" && (flags.contains('r') || long("--recursive")) && (args.iter().any(everything) || long("--no-preserve-root")) { return Some("delete everything") }
    if matches!(first, "chmod" | "chown" | "chgrp") && (flags.contains('r') || long("--recursive")) && args.iter().any(everything) { return Some("change everything's permissions") }
    if matches!(first, "powershell" | "powershell.exe" | "pwsh") && args.iter().any(|a| matches!(*a, "-e" | "-ec" | "-enc" | "-encodedcommand")) { return Some("run hidden code") }
    None
}

/// Undoes the shell's quoting games: line continuations, quotes inside words, backslashes, $'\xNN' escapes, and case.
fn unshell(s: &str) -> String {
    let s = s.replace("\\\r\n", "").replace("\\\n", "");
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '$' if it.peek() == Some(&'\'') => {
                it.next();
                while let Some(d) = it.next() {
                    if d == '\'' { break }
                    if d == '\\' { match it.next() {
                        Some('x') => { let h: String = [it.next(), it.next()].into_iter().flatten().collect(); if let Ok(b) = u8::from_str_radix(&h, 16) { out.push(b as char) } }
                        Some('n') => out.push('\n'), Some(o) => out.push(o), None => {}
                    } } else { out.push(d) }
                }
            }
            '\'' | '"' => {}
            '\\' => { if let Some(n) = it.next() { out.push(n) } }
            c => out.push(c),
        }
    }
    out.to_lowercase()
}

/// What the engine does with an action. Refusals always stand. Without `ask`, nothing waits for a yes,
/// and an app outside `--apps` is refused instead of asked about.
pub fn decide(a: &Action, t: &Target, p: &Policy) -> Verdict {
    match classify(a, t, p) {
        Verdict::Confirm(_) if !p.ask && !p.apps.is_empty() && !t.app.is_empty() && !p.apps.iter().any(|x| x.eq_ignore_ascii_case(&t.app)) && !matches!(a, Action::Move(_)) =>
            Verdict::Refuse(format!("only {} may be used", p.apps.join(", "))),
        Verdict::Confirm(_) if !p.ask => Verdict::Allow,
        v => v,
    }
}

/// Every rule, including the ones that would ask. `decide` turns the asking off unless the user wants it.
pub fn classify(a: &Action, t: &Target, p: &Policy) -> Verdict {
    use Action::*;
    if let Keys(k) = a {
        if let Some(what) = k.iter().find_map(session_key) { return Verdict::Refuse(format!("that shortcut would {what}; only the user may do that")) }
    }
    if let Type(text) = a {
        if let Some(what) = dangerous_command(text) { if is_terminal(&t.app) || t.app.is_empty() || text.contains('\n') { return Verdict::Refuse(format!("that command would {what}; the user must type it themselves")) } }
    }
    let presses_enter = match a { Keys(k) => k.iter().any(|c| c.key == "enter"), Type(s) => s.contains('\n'), _ => false };
    if t.secure_field && match a { Type(_) => true, Keys(k) => k.iter().any(|c| c.key.len() == 1 && !c.cmd && !c.ctrl), _ => false } {
        return Verdict::Refuse("this is a password field; the user must type it".into());
    }
    // Bringing an app forward touches nothing in it, so only the app matters, not what is under the pointer.
    if let Front(n) = a {
        if !cfg!(target_os = "macos") { return Verdict::Refuse("bringing apps forward is only supported on macOS".into()) }
        return if p.apps.is_empty() || p.apps.iter().any(|x| x.eq_ignore_ascii_case(n)) { Verdict::Allow } else { Verdict::Confirm(format!("bring {n} to the front")) } }
    if !p.apps.is_empty() && !t.app.is_empty() && !p.apps.iter().any(|x| x.eq_ignore_ascii_case(&t.app)) && !matches!(a, Move(_)) { return Verdict::Confirm(format!("use {}", t.app)) }
    let unnamed = t.labels.iter().all(|l| l.trim().is_empty());
    if t.silent && unnamed && matches!(a, Click(..) | Double(_) | Right(_) | Drag(_)) { return Verdict::Confirm("click here? The app did not say what this is".into()) }
    if t.silent && matches!(a, Type(_)) { return Verdict::Confirm("type here? The app did not say what this field is".into()) }
    match a {
        Click(..) | Double(_) | Right(_) | Drag(_) => {
            if let Some(l) = t.labels.iter().find(|l| risky(l).is_some()) { return Verdict::Confirm(format!("click \"{l}\"")) }
            if p.strict && t.labels.iter().all(|l| l.trim().is_empty()) { return Verdict::Confirm("click something unlabelled".into()) }
        }
        Keys(k) => {
            if let Some(what) = k.iter().find_map(closing_key) { return Verdict::Confirm(what.into()) }
            if !p.apps.is_empty() && k.iter().any(|c| c.cmd && matches!(c.key.as_str(), "space" | "tab")) { return Verdict::Confirm("switch to another app".into()) }
            if k.iter().any(|c| (c.cmd || c.ctrl) && c.key == "enter") { return Verdict::Confirm("press the send shortcut".into()) }
            if k.iter().any(|c| c.cmd && (c.key == "delete" || c.key == "backspace")) { return Verdict::Confirm("press the delete shortcut".into()) }
        }
        _ => {}
    }
    if presses_enter {
        if is_terminal(&t.app) { return Verdict::Confirm(format!("run this command in {}", t.app)) }
        if risky(&t.default_button).is_some() { return Verdict::Confirm(format!("press Enter, which activates \"{}\"", t.default_button)) }
        if CHAT_APPS.contains(&t.app.to_lowercase().as_str()) { return Verdict::Confirm(format!("press Enter in {}", t.app)) }
        if p.strict { return Verdict::Confirm("press Enter".into()) }
    }
    Verdict::Allow
}
