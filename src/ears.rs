//! Voice through any speech engine: a separate program hears sound on its input and writes JSON lines. ears/ears.py is one such
//! program. This side decides what the words mean: an answer, a command, or an instruction for the model.

use crate::{engine::{Hub, Platform}, sched::Event};
use serde_json::{json, Value};
use std::{io::{BufRead, BufReader, Read, Write}, process::{Child, ChildStdin, Command, Stdio}, sync::{atomic::Ordering::SeqCst, Arc, Mutex}, time::Duration};

/// Turns what was heard into events. Pure, so every rule here is tested.
#[derive(Default)]
pub struct Meaning { draft: Option<String>, last: Option<String> }

/// Phrases that close noground altogether, said on their own.
/// Speech services often hear the name as two words.
pub const QUIT: &[&str] = &["quit", "quit noground", "close noground", "exit noground",
    "quit no ground", "quit not ground", "close no ground", "close not ground", "exit no ground", "exit not ground"];
pub fn is_quit(s: &str) -> bool { QUIT.contains(&plain(s).as_str()) }

fn plain(s: &str) -> String { s.to_lowercase().replace('\u{2019}', "'").split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ") }

impl Meaning {
    /// `asking` is the id of the yes/no question on screen, or 0.
    pub fn of(&mut self, line: &Value, asking: u32) -> Vec<Event> {
        if line["stop"].is_string() { self.draft = None; return vec![Event::Stop] }
        if let Some(t) = line["draft"].as_str() {
            // Short phrases may be answers or commands, so they wait until they are final. So does anything said while a question is open.
            if asking != 0 || plain(t).split(' ').count() < 3 || self.draft.as_deref() == Some(t) { return vec![] }
            self.draft = Some(t.into());
            return vec![Event::Draft(t.into())];
        }
        let Some(t) = line["final"].as_str().filter(|t| !plain(t).is_empty()) else { return vec![] };
        let k = plain(t);
        // The same long sentence twice in a row is one sentence heard twice. A short one ("next") may be meant twice.
        if self.last.replace(k.clone()).as_deref() == Some(k.as_str()) && self.draft.is_none() && k.split(' ').count() >= 4 { return vec![] }
        let drafted = self.draft.take();
        if drafted.is_none() {
            if k.split(' ').count() <= 3 && k.split(' ').any(|w| w == "stop") { return vec![Event::Stop] }
            if asking != 0 {
                if ["yes", "yeah", "yep", "do it", "send it", "go ahead", "yes please", "yes send it"].contains(&k.as_str()) { return vec![Event::Yes(asking)] }
                if ["no", "nope", "cancel", "don't", "no don't", "don't send it", "no thanks"].contains(&k.as_str()) { return vec![Event::No(asking)] }
            }
            if ["go on", "continue", "resume", "keep going"].contains(&k.as_str()) { return vec![Event::Resume] }
            // Engines invent these from coughs and music.
            if ["you", "thank you", "thanks for watching", "bye", "uh", "um", "hmm", "mm hmm", "mhm", "okay", "ok"].contains(&k.as_str()) { return vec![] }
            return vec![Event::Steer(t.into())];
        }
        if drafted.as_deref() == Some(t) { vec![Event::Commit] } else { vec![Event::Draft(t.into()), Event::Commit] }
    }
}

/// Where the sound comes from.
pub enum Source { Program(String), File(String), Pushed }

pub struct Ears { child: Arc<Mutex<Option<Child>>>, pub input: Arc<Mutex<Option<ChildStdin>>>, _rec: Mutex<Option<Child>> }
// The engine is told to finish by the end of its sound, so it can close what it started (Codex's server, for one);
// it is killed only if it has not finished within 2.5 s.
impl Drop for Ears { fn drop(&mut self) {
    if let Some(r) = &mut *self._rec.lock().unwrap() { let _ = r.kill(); }
    self.input.lock().unwrap().take();
    if let Some(c) = &mut *self.child.lock().unwrap() {
        for _ in 0..50 { if matches!(c.try_wait(), Ok(Some(_))) { return } std::thread::sleep(std::time::Duration::from_millis(50)) }
        let _ = c.kill(); let _ = c.wait();
    }
} }

fn sh(c: &str) -> Command { let mut k = Command::new("/bin/sh"); k.args(["-c", &format!("exec {c}")]); k.env_clear().envs(std::env::vars().filter(|(k, _)| !["KEY", "TOKEN", "SECRET"].iter().any(|w| k.to_uppercase().contains(w)))); k }

/// Listens with the first of `engines` that can start. If it stops, the next one takes over, fed from the same sound;
/// when none is left, `gone` is called. So a failing engine never takes the rest of noground down with it.
pub fn listen(hub: Arc<Hub>, os: Arc<dyn Platform>, engines: &[String], from: Source, gone: Box<dyn Fn() + Send>) -> Result<Ears, String> {
    let mut cmds = vec![];
    let mut why = String::new();
    for n in engines { match engine_command(n) { Ok(c) => cmds.push((n.clone(), c)), Err(e) => if why.is_empty() { why = e } } }
    if cmds.is_empty() { return Err(if why.is_empty() { "no speech engine".into() } else { why }) }
    let (input, child) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
    // Every engine's lines come through one channel, tagged with which start they came from. `None` means that start's
    // output ended.
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Option<String>)>();
    let read = { let tx = tx.clone(); move |n: usize, out: std::process::ChildStdout| { let tx = tx.clone(); std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) { if tx.send((n, Some(l))).is_err() { return } }
        let _ = tx.send((n, None));
    }); } };
    let spawn = |c: &str| sh(c).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(|e| format!("could not start the speech engine: {e}"));
    // The engine that gets the sound from now on; the one before it is stopped.
    let adopt = { let (input, child) = (input.clone(), child.clone()); move |mut k: Child| {
        *input.lock().unwrap() = k.stdin.take();
        if let Some(mut old) = child.lock().unwrap().replace(k) { let _ = old.kill(); let _ = old.wait(); }
    } };
    let begin = { let (read, adopt) = (read.clone(), adopt.clone()); move |k: Result<Child, String>, n: usize| -> Result<(), String> { let mut k = k?; read(n, k.stdout.take().unwrap()); adopt(k); Ok(()) } };
    // Codex needs a while to connect (15 s or more), so when a local engine comes after it, the local one listens
    // first and Codex takes over the moment it is ready. If Codex never connects, the local engine simply goes on.
    let upgrade = cmds.len() > 1 && cmds[0].0 == "codex";
    let mut at = if upgrade { 1 } else { 0 };
    begin(spawn(&cmds[at].1), at)?;
    let mut waiting = if upgrade { spawn(&cmds[0].1).ok().map(|mut k| { read(0, k.stdout.take().unwrap()); k }) } else { None };
    let mut rec = None;
    match from {
        Source::Pushed => {}
        Source::Program(p) => {
            let mut r = sh(&p).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("could not start the recorder: {e}"))?;
            let (mut a, i) = (r.stdout.take().unwrap(), input.clone());
            // A write can fail while one engine hands over to the next, so failures are not the end.
            std::thread::spawn(move || { let mut b = [0u8; 960]; while a.read_exact(&mut b).is_ok() { if let Some(w) = &mut *i.lock().unwrap() { let _ = w.write_all(&b); } } });
            rec = Some(r);
        }
        Source::File(p) => { // tests: a recording stands in for the microphone, at real speed, once the engine is ready
            let (d, i, h) = (std::fs::read(&p).map_err(|e| format!("{p}: {e}"))?, input.clone(), hub.clone());
            std::thread::spawn(move || {
                while !h.ears_ready.load(SeqCst) { std::thread::sleep(Duration::from_millis(50)) }
                std::thread::sleep(Duration::from_secs(2));
                let t = std::time::Instant::now();
                for (n, b) in d.get(44..).unwrap_or(&[]).chunks(960).enumerate() {
                    std::thread::sleep(Duration::from_millis(n as u64 * 30).saturating_sub(t.elapsed()));
                    if let Some(w) = &mut *i.lock().unwrap() { let _ = w.write_all(b); }
                }
                let quiet = [0u8; 960]; // the room stays silent after the recording ends
                loop { std::thread::sleep(Duration::from_millis(30)); if let Some(w) = &mut *i.lock().unwrap() { let _ = w.write_all(&quiet); } }
            });
        }
    }
    std::thread::spawn(move || {
        let mut m = Meaning::default();
        let (mut upgraded, mut retries) = (!upgrade, 0);
        for (n, line) in rx {
            let Some(l) = line else {
                if n == 0 && !upgraded { // Codex gave up before it was ready; the local engine goes on
                    if let Some(mut k) = waiting.take() { let _ = k.wait(); }
                    upgraded = true; eprintln!("Codex voice could not connect; staying with {}", cmds[at].0); continue
                }
                if n != at { continue }
                // Codex dropped the call after taking over: the local engine listens again, and Codex reconnects behind it.
                if upgrade && at == 0 && retries < 3 {
                    retries += 1;
                    eprintln!("Codex voice dropped; listening with {} while it reconnects", cmds[1].0);
                    at = 1;
                    if let Err(e) = begin(spawn(&cmds[1].1), 1) { eprintln!("{e}"); break }
                    waiting = spawn(&cmds[0].1).ok().map(|mut k| { read(0, k.stdout.take().unwrap()); k });
                    upgraded = waiting.is_none();
                    continue
                }
                let next = (at + 1..cmds.len()).find(|&i| i != 0 || !upgrade);
                let Some(next) = next else { break };
                eprintln!("the {} speech engine stopped; listening with {} instead", cmds[at].0, cmds[next].0);
                os.show(json!({"caption": format!("Voice switched to {}.", cmds[next].0)}));
                at = next;
                if let Err(e) = begin(spawn(&cmds[at].1), at) { eprintln!("{e}"); break }
                continue
            };
            let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
            if n == 0 && !upgraded {
                if v.get("ready").is_some() { // Codex is ready: it gets the sound from now on, and the local engine is stopped
                    if let Some(k) = waiting.take() { let old = at; at = 0; upgraded = true; adopt(k); eprintln!("listening with codex (was {})", cmds[old].0); }
                }
                continue
            }
            if n != at { continue }
            {
                if v.get("ready").is_some() { hub.ears_ready.store(true, SeqCst); eprintln!("listening with {}", v["ready"].as_str().unwrap_or("?")); os.show(json!({"caption": "Listening. Just talk. Say \u{201C}quit noground\u{201D} to close it."})); continue }
                // Our own voice comes back through the microphone. While speaking, only "stop" gets through, unless we said it ourselves.
                if hub.now() < hub.deaf_until.load(SeqCst) && (v["stop"].is_null() || hub.said_stop.load(SeqCst)) { continue }
                if v["final"].as_str().is_some_and(is_quit) {
                    eprintln!("heard: quit"); hub.stop("heard quit");
                    extern "C" { fn raise(n: i32) -> i32; }
                    unsafe { raise(2) }; // ends the run the same way Ctrl-C does
                    return;
                }
                let ev = m.of(&v, hub.asking.load(SeqCst));
                for e in ev {
                    match &e {
                        Event::Stop => { eprintln!("heard: stop"); os.show(json!({"hush": true})); hub.stop("heard stop"); continue }
                        Event::Draft(_) => {}
                        Event::Commit | Event::Steer(_) | Event::Yes(_) | Event::No(_) | Event::Resume => { let t = v["final"].as_str().unwrap_or(""); eprintln!("heard: {t}"); os.show(json!({"caption": format!("\u{201C}{t}\u{201D}"), "hush": true})) }
                        _ => {}
                    }
                    hub.send(e);
                }
            }
        }
        eprintln!("the speech engine stopped");
        gone();
    });
    Ok(Ears { child, input, _rec: Mutex::new(rec) })
}

/// The speech engines to try, best first, when the user asked for `want` (empty: no choice made).
/// Then Codex, whenever this build has it and Codex is signed in with ChatGPT; checking that runs `codex login status`.
pub fn pick(want: &str, local: &str) -> Vec<String> {
    // Claude Code's own dictation comes first when Claude Code is installed: it is ready in a few seconds, on the same
    // login noground's model uses. If it cannot listen, the local engine takes over.
    if want.is_empty() && cfg!(feature = "claude-voice") && crate::hear_claude::installed() { return vec!["claude".into(), local.into()] }
    let built_in = cfg!(feature = "codex-voice");
    let ok = built_in && (want.is_empty() || want == "codex") && crate::hear_codex::codex_signed_in();
    crate::hear_codex::engines(want, built_in, ok, local)
}

/// Where noground keeps the speech engine: outside the app, so updates to the app do not remove it.
pub fn home() -> std::path::PathBuf {
    let h = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
    if cfg!(target_os = "macos") { h.join("Library/Application Support/noground") } else { h.join(".local/share/noground") }
}

/// The command for a built-in engine, if it is installed. Anything that is not a plain name is run as given.
pub fn engine_command(name: &str) -> Result<String, String> {
    if name.contains(' ') || name.contains('/') { return Ok(name.into()) }
    if name == "codex" {
        // Built into noground; it runs as a child so its failures stay its own.
        if !cfg!(feature = "codex-voice") { return Err("this build of noground has no codex voice".into()) }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        return Ok(format!("'{}' hear-codex", exe.display().to_string().replace('\'', "'\\''")))
    }
    if name == "claude" {
        // Claude Code's own dictation, on the user's Claude login.
        if !cfg!(feature = "claude-voice") { return Err("this build of noground has no claude voice".into()) }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        return Ok(format!("'{}' hear-claude", exe.display().to_string().replace('\'', "'\\''")))
    }
    let exe = std::env::current_exe().unwrap_or_default();
    // A copy of the source next to the program wins, for people working on it.
    let places = exe.ancestors().filter(|d| d.join("ears/ears.py").exists()).map(|d| d.to_path_buf()).chain([home()]);
    for root in places { let py = root.join("ears/.venv/bin/python"); if py.exists() { return Ok(format!("'{}' '{}' --engine {name}", py.display(), root.join("ears/ears.py").display())) } }
    Err(format!("the {name} speech engine is not set up yet; run: noground setup-voice"))
}

/// Installs the speech engine into `home()`. The script and the engine are built into the program.
pub fn setup() -> Result<(), String> {
    let d = home().join("ears");
    let w = |n: &str, t: &str| std::fs::write(d.join(n), t).map_err(|e| format!("{}: {e}", d.join(n).display()));
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    w("ears.py", include_str!("../ears/ears.py"))?; w("setup.sh", include_str!("../ears/setup.sh"))?;
    println!("Setting up speech recognition in {}. It needs uv, and downloads a few hundred MB to a few GB.", d.display());
    let path = format!("{}:{}/.local/bin:/opt/homebrew/bin:/usr/local/bin", std::env::var("PATH").unwrap_or_default(), std::env::var("HOME").unwrap_or_default());
    match Command::new("bash").arg(d.join("setup.sh")).env("PATH", path).status() { Ok(s) if s.success() => { println!("Done. Start noground with --listen and talk."); Ok(()) } _ => Err("that did not work. Is uv installed? https://docs.astral.sh/uv/".into()) }
}
