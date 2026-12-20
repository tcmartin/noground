//! Voice through any speech engine: a separate program hears sound on its input and writes JSON lines. ears/ears.py is one such
//! program. This side decides what the words mean: an answer, a command, or an instruction for the model.

use crate::{engine::{Hub, Platform}, sched::Event};
use serde_json::{json, Value};
use std::{io::{BufRead, BufReader, Read, Write}, process::{Child, ChildStdin, Command, Stdio}, sync::{atomic::Ordering::SeqCst, Arc, Mutex}, time::Duration};

/// Turns what was heard into events. Pure, so every rule here is tested.
#[derive(Default)]
pub struct Meaning { draft: Option<String> }

/// Phrases that close noground altogether, said on their own.
pub const QUIT: &[&str] = &["quit", "quit noground", "close noground", "exit noground"];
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

pub struct Ears { child: Mutex<Child>, pub input: Arc<Mutex<Option<ChildStdin>>>, _rec: Mutex<Option<Child>> }
impl Drop for Ears { fn drop(&mut self) { let _ = self.child.lock().unwrap().kill(); if let Some(r) = &mut *self._rec.lock().unwrap() { let _ = r.kill(); } } }

fn sh(c: &str) -> Command { let mut k = Command::new("/bin/sh"); k.args(["-c", &format!("exec {c}")]); k.env_clear().envs(std::env::vars().filter(|(k, _)| !["KEY", "TOKEN", "SECRET"].iter().any(|w| k.to_uppercase().contains(w)))); k }

pub fn listen(hub: Arc<Hub>, os: Arc<dyn Platform>, engine: &str, from: Source) -> Result<Ears, String> {
    let mut c = sh(engine).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(|e| format!("could not start the speech engine: {e}"))?;
    let (input, out) = (Arc::new(Mutex::new(c.stdin.take())), c.stdout.take().unwrap());
    let mut rec = None;
    match from {
        Source::Pushed => {}
        Source::Program(p) => {
            let mut r = sh(&p).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("could not start the recorder: {e}"))?;
            let (mut a, i) = (r.stdout.take().unwrap(), input.clone());
            std::thread::spawn(move || { let mut b = [0u8; 960]; while a.read_exact(&mut b).is_ok() { if let Some(w) = &mut *i.lock().unwrap() { if w.write_all(&b).is_err() { return } } } });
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
                    if let Some(w) = &mut *i.lock().unwrap() { if w.write_all(b).is_err() { return } }
                }
                let quiet = [0u8; 960]; // the room stays silent after the recording ends
                loop { std::thread::sleep(Duration::from_millis(30)); if let Some(w) = &mut *i.lock().unwrap() { if w.write_all(&quiet).is_err() { return } } }
            });
        }
    }
    std::thread::spawn(move || {
        let mut m = Meaning::default();
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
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
        eprintln!("the speech engine stopped");
    });
    Ok(Ears { child: Mutex::new(c), input, _rec: Mutex::new(rec) })
}

/// Where noground keeps the speech engine: outside the app, so updates to the app do not remove it.
pub fn home() -> std::path::PathBuf {
    let h = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
    if cfg!(target_os = "macos") { h.join("Library/Application Support/noground") } else { h.join(".local/share/noground") }
}

/// The command for a built-in engine, if it is installed. Anything that is not a plain name is run as given.
pub fn engine_command(name: &str) -> Result<String, String> {
    if name.contains(' ') || name.contains('/') { return Ok(name.into()) }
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
