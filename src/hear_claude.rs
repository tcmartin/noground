//! The `claude` speech engine: hears through Claude Code's own voice dictation, on the user's Claude login. No API key,
//! no local model. It runs as `noground hear-claude`, a child of noground, and writes the same JSON lines as
//! ears/ears.py (ready, draft, final). Claude Code records the microphone itself; the sound noground sends on stdin
//! only tells this side whether the user has gone quiet.
//!
//! Claude Code runs on a terminal of our own, with noground's settings only (no plugins, hooks or MCP servers of the
//! user's). Its dictation is in tap mode: a space starts it, another sends what was said. A hook catches every
//! message before it reaches the model, hands the words to us and refuses the message, so no model call is ever made.
//! The parts that read the screen and decide which key to press are pure, so every rule here is tested.

use serde_json::{json, Value};

/// Whether Claude Code is installed.
pub fn installed() -> bool {
    let (home, path) = (std::env::var("HOME").unwrap_or_default(), std::env::var("PATH").unwrap_or_default());
    crate::backend::installed("claude", &home, &path).contains('/')
}

/// What Claude Code's screen shows, as far as dictation goes.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct Screen {
    /// It asks whether to trust the folder it was started in (noground's own).
    pub trust: bool,
    /// The message box is on screen.
    pub ready: bool,
    /// The microphone is on: the box ends with the sound-level bar.
    pub recording: bool,
    /// The words in the box, without the sound-level bar or the hint shown when it is empty.
    pub text: String,
    /// Claude Code says dictation cannot work here, and why.
    pub broken: Option<String>,
}

const BARS: &[char] = &['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Reads the rows of Claude Code's screen.
pub fn read(rows: &[String]) -> Screen {
    let mut s = Screen::default();
    let all = rows.join("\n");
    if all.contains("Trust this folder?") { s.trust = true; return s }
    for why in ["Voice mode isn't available", "Voice mode requires", "Not logged in", "Please run /login", "Couldn't start recording", "No audio detected"] {
        if let Some(l) = rows.iter().find(|r| r.contains(why)) { s.broken = Some(l.trim().trim_start_matches('⎿').trim().to_string()); }
    }
    // The message box is the last row that starts with the prompt sign, down to the line under it.
    let line = |r: &String| { let t = r.trim(); !t.is_empty() && t.chars().all(|c| c == '─') };
    let prompt = |r: &String| { let mut c = r.trim_start_matches(' ').chars(); c.next() == Some('❯') && c.next().is_none_or(char::is_whitespace) };
    let Some(top) = rows.iter().rposition(prompt) else { return s };
    if top > 0 && !line(&rows[top - 1]) { return s } // a "❯" inside a menu, not the box
    s.ready = true;
    let end = rows[top..].iter().position(line).map_or(rows.len(), |n| top + n);
    let mut t = rows[top..end].iter().map(|r| r.trim()).collect::<Vec<_>>().join(" ");
    t = t.trim_start_matches('❯').trim().to_string();
    let bare = t.trim_end_matches(|c: char| BARS.contains(&c) || c == ' ');
    s.recording = bare.len() != t.len();
    t = bare.to_string();
    if !s.recording && t.starts_with("Try \"") && t.ends_with('"') { t.clear() } // the hint in an empty box
    s.text = t;
    s
}

/// What to do next: keys to send to Claude Code, and lines for noground.
#[derive(Debug, PartialEq)]
pub enum Act { Keys(&'static str), Say(Value), Fail(String) }

pub const SPACE: &str = " ";
pub const DOWN_ENTER: &str = "\x1b[B\r";
pub const ENTER: &str = "\r";
pub const CLEAR: &str = "\x15";

/// Claude Code's speech service ends a sentence with a full stop, a question mark or an exclamation mark only once it
/// hears that the sentence is over. Such words are sent when they have stayed the same this long.
pub const STILL_END: u64 = 300;
/// Words without that ending may be half a sentence: they wait this long, and for the room to be quiet.
pub const STILL: u64 = 1500;
pub const QUIET: u64 = 700;

/// The speech service heard the sentence end.
pub fn ended(t: &str) -> bool { t.trim_end_matches(['"', '\'', ')', '\u{201D}']).ends_with(['.', '?', '!']) }

/// Decides which key to press, from what the screen shows. Times are in milliseconds.
#[derive(Default)]
pub struct Driver { seen: String, changed: u64, tapped: u64, sent: Option<u64>, last: String, ready: bool, trusted: u64,
    /// What the box held when its last sentence was passed on as final; later words in the same box come after it.
    given: String }

/// The words after the part already passed on.
fn after(t: &str, given: &str) -> String {
    if given.is_empty() { return t.to_string() }
    // Compared word by word, ignoring case and punctuation, which can differ between the screen and the sent message.
    let words = |s: &str| s.split_whitespace().map(|w| w.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>()).collect::<Vec<_>>();
    let (tw, gw) = (words(t), words(given));
    if tw.len() >= gw.len() && tw[..gw.len()] == gw[..] { t.split_whitespace().skip(gw.len()).collect::<Vec<_>>().join(" ") } else { t.to_string() }
}

impl Driver {
    /// `quiet`: how long the room has been quiet, or None when no sound comes in.
    pub fn tick(&mut self, s: &Screen, now: u64, quiet: Option<u64>) -> Vec<Act> {
        if let Some(b) = &s.broken { return vec![Act::Fail(b.clone())] }
        if s.trust { if now >= self.trusted + 2000 { self.trusted = now; return vec![Act::Keys(DOWN_ENTER)] } return vec![] }
        if !s.ready { return vec![] }
        let mut out = vec![];
        if s.recording && !self.ready { self.ready = true; out.push(Act::Say(json!({"ready": "claude"}))) }
        // Words were sent: wait for the hook to hand them over (a few seconds at most).
        if let Some(t) = self.sent { if now < t + 4000 { return out } self.sent = None; self.given.clear() }
        if s.recording {
            if s.text.is_empty() { self.seen.clear(); return out }
            if s.text != self.seen {
                self.seen = s.text.clone(); self.changed = now;
                let new = after(&s.text, &self.given);
                if new.is_empty() { return out }
                out.push(Act::Say(json!({"draft": new})));
                // The speech service closed the sentence: noground may act on it now, without waiting for it to be sent.
                if ended(&new) { out.push(Act::Say(json!({"final": new}))); self.given = s.text.clone(); }
                return out
            }
            let still = now - self.changed;
            let done = if ended(&s.text) { still >= STILL_END } else { still >= STILL && quiet.is_none_or(|q| q >= QUIET) };
            if done { self.sent = Some(now); self.seen.clear(); out.push(Act::Keys(SPACE)) }
            // Words after a finished sentence that never got their own ending wait for the long pause, like any other.
            return out
        }
        // The microphone is off. A refused message comes back into the box; anything else in it was never sent.
        if !s.text.is_empty() {
            if s.text == self.last { out.push(Act::Keys(CLEAR)) } else { self.sent = Some(now); out.push(Act::Keys(ENTER)) }
            return out
        }
        // Turn the microphone (back) on: at the start, after each message, and when tap mode stopped by itself.
        if now >= self.tapped + 1000 { self.tapped = now; out.push(Act::Keys(SPACE)) }
        out
    }

    /// The hook handed over a message: these are the user's words.
    pub fn heard(&mut self, text: &str) -> Vec<Act> {
        self.sent = None;
        self.last = text.to_string();
        let t = after(text.trim(), &self.given);
        self.given.clear();
        if t.is_empty() { return vec![] } // all of it was passed on already
        vec![Act::Say(json!({"final": t}))]
    }
}

/// Claude Code's settings for the engine: dictation in tap mode, and a hook that hands every message to `exe` and refuses it.
pub fn settings(exe: &str, sock: &str) -> Value {
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    json!({
        "voice": {"enabled": true, "mode": "tap"},
        "hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": format!("{} claude-heard {}", q(exe), q(sock))}]}]}
    })
}

/// The hook: `noground claude-heard SOCKET` gets Claude Code's message on stdin, passes the words on and refuses the
/// message, so the model never sees it. Exit code 2 is how a hook refuses.
pub fn hook(sock: &str) -> i32 {
    use std::io::{Read, Write};
    let mut s = String::new();
    let _ = std::io::stdin().read_to_string(&mut s);
    let p = serde_json::from_str::<Value>(&s).ok().and_then(|v| v["prompt"].as_str().map(String::from)).unwrap_or_default();
    if let Ok(mut c) = std::os::unix::net::UnixStream::connect(sock) { let _ = c.write_all(p.as_bytes()); }
    eprintln!("heard by noground");
    2
}

/// Bytes Claude Code may send that ask the terminal something. A terminal answers them; so do we, or it may wait.
pub fn answers(out: &[u8]) -> Vec<&'static [u8]> {
    let has = |p: &[u8]| out.windows(p.len()).any(|w| w == p);
    let mut v: Vec<&'static [u8]> = vec![];
    if has(b"\x1b[6n") { v.push(b"\x1b[1;1R") }
    if has(b"\x1b[c") || has(b"\x1b[0c") { v.push(b"\x1b[?62;22c") }
    v
}

#[cfg(feature = "claude-voice")]
pub use run::hear;

#[cfg(feature = "claude-voice")]
mod run {
    use super::*;
    use std::{io::{Read, Write}, os::fd::FromRawFd, process::{Command, Stdio}, sync::{atomic::{AtomicU64, Ordering::SeqCst}, Arc, Mutex}, time::{Duration, Instant}};

    #[repr(C)] struct Winsize { rows: u16, cols: u16, x: u16, y: u16 }
    #[cfg_attr(target_os = "linux", link(name = "util"))]
    extern "C" {
        fn openpty(m: *mut i32, s: *mut i32, name: *mut i8, t: *const u8, w: *const Winsize) -> i32;
        fn setsid() -> i32;
        fn ioctl(fd: i32, req: u64, ...) -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
    }
    #[cfg(target_os = "macos")] const TIOCSCTTY: u64 = 0x2000_7461;
    #[cfg(not(target_os = "macos"))] const TIOCSCTTY: u64 = 0x540E;
    const COLS: u16 = 160; const ROWS: u16 = 40;

    fn line(v: &Value) { let mut o = std::io::stdout().lock(); let _ = writeln!(o, "{v}"); let _ = o.flush(); }

    pub fn hear() -> i32 {
        match go() { Ok(()) => 0, Err(e) => { eprintln!("claude voice: {e}"); 1 } }
    }

    fn go() -> Result<(), String> {
        let (home, path) = (std::env::var("HOME").unwrap_or_default(), std::env::var("PATH").unwrap_or_default());
        let claude = crate::backend::installed("claude", &home, &path);
        if !claude.contains('/') { return Err("Claude Code is not installed".into()) }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?.display().to_string();
        // Claude Code is started in an empty folder of noground's own. Its name is one of the words Claude Code tells the
        // speech service to expect, which helps it hear "quit noground".
        let dir = crate::ears::home().join("claude-voice").join("noground");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let sock = std::env::temp_dir().join(format!("noground-heard-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
        let conf = dir.join("settings.json");
        std::fs::write(&conf, settings(&exe, &sock.display().to_string()).to_string()).map_err(|e| e.to_string())?;

        let (mut m, mut s) = (0, 0);
        let w = Winsize { rows: ROWS, cols: COLS, x: 0, y: 0 };
        if unsafe { openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), &w) } != 0 { return Err("could not open a terminal".into()) }
        let slave = unsafe { std::fs::File::from_raw_fd(s) };
        let mut c = Command::new(&exe);
        c.arg("guard").arg(&claude)
            .args(["--model", "haiku", "--setting-sources", "", "--settings"]).arg(&conf)
            .args(["--strict-mcp-config", "--tools", ""])
            .args(std::env::var("NOGROUND_CLAUDE_DEBUG_FILE").map(|f| vec!["--debug-file".to_string(), f]).unwrap_or_default())
            .current_dir(&dir)
            .env_clear().envs(crate::keyguard::child_env(std::env::vars())).env("TERM", "xterm-256color")
            .stdin(Stdio::from(slave.try_clone().map_err(|e| e.to_string())?))
            .stdout(Stdio::from(slave.try_clone().map_err(|e| e.to_string())?))
            .stderr(Stdio::from(slave));
        if let Some(d) = std::path::Path::new(&claude).parent() { c.env("PATH", format!("{}:{path}", d.display())); }
        // A session of its own, with this terminal as its terminal; the guard ends the whole group if we go away.
        unsafe { std::os::unix::process::CommandExt::pre_exec(&mut c, || { setsid(); ioctl(0, TIOCSCTTY, 0u64); Ok(()) }); }
        let mut child = c.spawn().map_err(|e| format!("could not start Claude Code: {e}"))?;
        drop(c); // closes our copies of the terminal's far end
        let group = child.id() as i32;
        let master = unsafe { std::fs::File::from_raw_fd(m) };
        let keys = Arc::new(Mutex::new(master.try_clone().map_err(|e| e.to_string())?));

        let screen = Arc::new(Mutex::new(vt100::Parser::new(ROWS, COLS, 0)));
        // Each burst Claude Code draws wakes the loop at once, so a word is passed on as soon as it is on screen.
        let (drawn, wake) = std::sync::mpsc::channel::<()>();
        let hooked = drawn.clone();
        { let (screen, keys, mut r) = (screen.clone(), keys.clone(), master);
            std::thread::spawn(move || { let mut b = [0u8; 8192]; while let Ok(n) = r.read(&mut b) { if n == 0 { break }
                for a in answers(&b[..n]) { let _ = keys.lock().unwrap().write_all(a); }
                screen.lock().unwrap().process(&b[..n]);
                let _ = drawn.send(());
            } }); }
        let heard = Arc::new(Mutex::new(Vec::<String>::new()));
        { let heard = heard.clone(); std::thread::spawn(move || for c in listener.incoming().flatten() {
            let mut s = String::new(); let mut c = c; let _ = c.read_to_string(&mut s); heard.lock().unwrap().push(s); let _ = hooked.send(());
        }); }
        // The sound noground sends: only its loudness is used, to tell when the user stopped talking. Its end is our end.
        let t0 = Instant::now();
        let loud = Arc::new(AtomicU64::new(u64::MAX)); // ms of the last loud moment; MAX until any sound comes
        let over = Arc::new(AtomicU64::new(0));
        { let (loud, over) = (loud.clone(), over.clone()); std::thread::spawn(move || {
            let mut i = std::io::stdin().lock(); let mut b = [0u8; 960];
            while i.read_exact(&mut b).is_ok() {
                let e = b.chunks_exact(2).map(|p| (i16::from_le_bytes([p[0], p[1]]) as f64).powi(2)).sum::<f64>() / 480.0;
                let now = t0.elapsed().as_millis() as u64;
                if e.sqrt() > 600.0 || loud.load(SeqCst) == u64::MAX { loud.store(if e.sqrt() > 600.0 { now } else { 0 }, SeqCst); }
            }
            over.store(1, SeqCst);
        }); }

        let mut d = Driver::default();
        let (debug, mut was) = (std::env::var_os("NOGROUND_CLAUDE_DEBUG").is_some(), Screen::default());
        let result = loop {
            let _ = wake.recv_timeout(Duration::from_millis(50));
            while wake.try_recv().is_ok() {} // one look at the screen covers every burst so far
            if over.load(SeqCst) == 1 { break Ok(()) }
            if let Ok(Some(st)) = child.try_wait() { break Err(format!("Claude Code stopped ({st})")) }
            let now = t0.elapsed().as_millis() as u64;
            let rows: Vec<String> = { let p = screen.lock().unwrap(); p.screen().rows(0, COLS).collect() };
            let l = loud.load(SeqCst);
            let quiet = if l == u64::MAX { None } else { Some(now.saturating_sub(l)) };
            let mut acts = vec![];
            for h in std::mem::take(&mut *heard.lock().unwrap()) { acts.extend(d.heard(&h)) }
            let st = read(&rows);
            if debug && (st != was) { eprintln!("claude voice: {st:?} quiet={quiet:?}"); was = st.clone(); }
            acts.extend(d.tick(&st, now, quiet));
            let mut failed = None;
            for a in acts { match a {
                Act::Keys(k) => { let _ = keys.lock().unwrap().write_all(k.as_bytes()); }
                Act::Say(v) => { if debug { eprintln!("claude voice: {} said {v}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()) } line(&v) }
                Act::Fail(e) => failed = Some(e),
            } }
            if let Some(e) = failed { break Err(e) }
            if now > 30_000 && !d.started() { break Err("Claude Code's dictation did not start".into()) }
        };
        if result.is_err() { // what Claude Code last showed, to see why
            let p = screen.lock().unwrap();
            for r in p.screen().rows(0, COLS).filter(|r| !r.trim().is_empty()) { eprintln!("  | {}", r.trim_end()) }
        }
        unsafe { kill(-group, 15) };
        for _ in 0..30 { if unsafe { kill(-group, 0) } != 0 { break } std::thread::sleep(Duration::from_millis(50)) }
        unsafe { kill(-group, 9) };
        let _ = child.wait();
        let _ = std::fs::remove_file(&sock);
        result
    }
}

impl Driver { pub fn started(&self) -> bool { self.ready } }
