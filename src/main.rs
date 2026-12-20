use noground::{backend::Kind, engine::*, safety::Policy, sched::{Cfg, Event}};

const HELP: &str = "noground: a frontier model using your computer in real time

noground run [options] \"what to do\"
noground setup-voice      install the better speech engine on this computer
noground serve [options]  Linux: take tasks and model replies as JSON lines on stdin (used by the SDKs)
noground proxy [ADDRESS]  answer OpenAI and Anthropic API requests with Claude Code or Codex, on this computer only
                          (default 127.0.0.1:8788), for testing the SDKs without paying for API calls

  --backend claude | codex | local      which model service (default claude)
  --model NAME      --effort low|medium|high
  --ssh HOST        run Codex on another of your computers
  --tier NAME       Codex service tier, for example priority
  --url URL         address of a local model, for example http://127.0.0.1:8080/v1
  --apps A,B        only these apps may be used without asking
  --listen          keep running and take instructions by voice, hands-free
  --ears NAME       speech engine: parakeet, whisper, nemotron (Linux), apple (Mac), or any command that follows ears/ears.py
                    (default: parakeet if ears/setup.sh was run, else apple on a Mac)
  --camera default  also show the model your camera; or a command that writes raw 640x360 BGRA frames
  --always-full     send the full picture every time, even if little changed
  --speak           say replies and questions out loud
  --voice COMMAND   speak with this command instead of the system voice; it gets the text on its input
  --no-ahead        do not teach the model to plan steps it cannot see yet (Mac)
  --no-video        do not show the model recent motion
  --strict          ask before anything that cannot be identified
  --max-turns N     stop after this many looks at the screen (default 200)
  --hold MS         how long a click or key is held (default 6)
  --record FILE     Mac: save a video with the overlay. Linux: save overlay events, for adding to a video
  --log FILE        save every decision as JSON lines
  --inbox FILE      create a new owner-only file for appended terminal commands (run only)
  --script FILE     replay canned replies instead of using a model (blank line between replies)

While it runs: move the mouse to take over, say or type \"go on\" to hand back,
Escape twice to stop. On a Mac, hold right Option to talk, tap it twice for hands-free,
or press Ctrl+Option+Space to type.";

fn main() {
    let mut serving = false;
    let mut a = std::env::args().skip(1).filter(|x| !x.starts_with("-psn")).collect::<Vec<_>>().into_iter();
    match a.next().as_deref() {
        Some("run") => {}
        Some("serve") => serving = true,
        Some("proxy") => { if let Err(e) = noground::proxy::serve(&a.next().unwrap_or("127.0.0.1:8788".into())) { eprintln!("{e}"); std::process::exit(1) } return }
        Some("setup-voice") => { if let Err(e) = noground::ears::setup() { eprintln!("{e}"); std::process::exit(1) } return }
        Some("--version" | "-V" | "version") => { println!("noground {}", env!("CARGO_PKG_VERSION")); return }
        // Opened from the Finder: wait for something to do, spoken or typed.
        None if cfg!(target_os = "macos") && std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/")) && !std::io::IsTerminal::is_terminal(&std::io::stdout()) => a = vec!["--listen".to_string(), "--strict".into(), "--type".into()].into_iter(),
        _ => { println!("{HELP}"); return }
    }
    let (mut task, mut f) = (String::new(), std::collections::HashMap::new());
    while let Some(x) = a.next() {
        match x.strip_prefix("--") { Some(k @ ("strict" | "no-video" | "no-ahead" | "speak" | "always-full" | "type" | "listen")) => { f.insert(k.to_string(), String::new()); } Some(k) => { f.insert(k.into(), a.next().unwrap_or_default()); } None => task = x }
    }
    let g = |k: &str, d: &str| f.get(k).cloned().unwrap_or(d.into());
    let relay = serving.then(|| noground::relay::Relay::new(Box::new(std::io::stdout())));
    let kind = if let Some(r) = &relay { Kind::Relay(r.clone()) } else if let Some(p) = f.get("script") { Kind::Script(std::fs::read_to_string(p).expect("script file").split("\n\n").map(|s| format!("{}\n", s.trim_end())).collect()) } else { match g("backend", "claude").as_str() {
        "claude" => Kind::Claude { model: g("model", "claude-sonnet-5-5"), effort: g("effort", "low") },
        "codex" => Kind::Codex { model: g("model", "gpt-6.1-terra"), effort: g("effort", "low"), ssh: f.get("ssh").cloned(), tier: f.get("tier").cloned() },
        "local" => Kind::Local { url: g("url", "http://127.0.0.1:8080/v1"), model: g("model", "qwen4-35b-a3b-vision") },
        o => { eprintln!("unknown backend {o}"); std::process::exit(2) }
    } };
    let mut opts = Opts { cfg: Cfg { rotate: !matches!(kind, Kind::Local { .. } | Kind::Script(_)), gap_max: if f.contains_key("camera") { 700 } else { 8000 }, stateless: matches!(kind, Kind::Local { .. }), ..Cfg::default() }, kind, policy: Policy { apps: g("apps", "").split(',').filter(|s| !s.is_empty()).map(|s| s.trim().into()).collect(), strict: f.contains_key("strict") },
        max_turns: g("max-turns", if f.contains_key("listen") { "2000" } else { "200" }).parse().unwrap_or(200), hold_ms: g("hold", "6").parse().unwrap_or(6), video: !f.contains_key("no-video"), ahead: !f.contains_key("no-ahead"), speak: f.contains_key("speak"), compact: !f.contains_key("always-full"), log: f.get("log").and_then(|p| std::fs::File::create(p).ok()), once: !f.contains_key("listen") };
    let (hub, rx) = Hub::new();
    let rec = f.get("record").cloned();
    on_interrupt(hub.tx.clone());
    if let Some(r) = relay {
        if f.contains_key("inbox") { eprintln!("--inbox is only available with run"); std::process::exit(2) }
        opts.once = false;
        return serve(hub, rx, opts, r, rec)
    }
    let listen = f.contains_key("listen");
    if task.is_empty() && !listen { eprintln!("say what to do, or use --listen and speak"); std::process::exit(2) }
    let approval_file = f.get("inbox").map(|p| {
        create_inbox(std::path::Path::new(p)).unwrap_or_else(|e| {
            eprintln!("cannot create a new private inbox at {p}: {e}");
            std::process::exit(2)
        })
    });
    let ears = if listen { Some(g("ears", "")) } else { None };
    if let Some(v) = f.get("voice") { std::env::set_var("NOGROUND_VOICE_COMMAND", v) }
    if let Some(c) = f.get("camera") { noground::camera::start(hub.clone(), c) }
    if f.contains_key("type") { std::env::set_var("NOGROUND_OPEN_TYPING", "1") }
    // Lines typed into the terminal, or added to the inbox, steer the model and answer its yes/no questions.
    let h = hub.clone();
    std::thread::spawn(move || for l in std::io::stdin().lines().map_while(Result::ok) { command(&h, &l) });
    if let Some(file) = approval_file { inbox(hub.clone(), file) }
    run(hub, rx, opts, task, rec, ears);
}

#[cfg(target_os = "macos")]
fn run(hub: std::sync::Arc<Hub>, rx: std::sync::mpsc::Receiver<In>, opts: Opts, task: String, rec: Option<String>, ears: Option<String>) {
    use noground::mac::Mac;
    let os = Mac::start(hub.clone(), rec.as_deref());
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        while hub.latest().is_none() { if t.elapsed().as_secs() > 600 { eprintln!("no picture of the screen; check the Screen Recording permission"); std::process::exit(3) } std::thread::sleep(std::time::Duration::from_millis(20)) }
        hub.send(Event::Prepare);
        if !task.is_empty() { hub.send(Event::Task(task)) }
        let _ears = ears.and_then(|want| {
            let pick = if want.is_empty() { "parakeet" } else { &want };
            if pick == "apple" { Mac::hands_free(); return None }
            let file = std::env::var("NOGROUND_VOICE_FILE").ok();
            let from = file.map_or(noground::ears::Source::Pushed, noground::ears::Source::File);
            let live = matches!(from, noground::ears::Source::Pushed);
            match noground::ears::engine_command(pick).and_then(|c| noground::ears::listen(hub.clone(), os.clone(), &c, from)) {
                Ok(e) => { if live { Mac::microphone(e.input.clone()) } Some(e) }
                Err(m) => { eprintln!("{m}; using Apple's recognizer"); Mac::hands_free(); None }
            }
        });
        if let Ok(p) = std::env::var("NOGROUND_PRETEND_USER") { Mac::pretend_user(p) }
        let s = Engine::new(hub, rx, os, opts).run();
        println!("{s:#?}");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        Mac::quit();
    });
    Mac::main_loop();
}
#[cfg(target_os = "linux")]
fn run(hub: std::sync::Arc<Hub>, rx: std::sync::mpsc::Receiver<In>, opts: Opts, task: String, show: Option<String>, ears: Option<String>) {
    let os = noground::x11::X11::start(hub.clone(), show.as_deref()).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(3) });
    let t = std::time::Instant::now();
    while hub.latest().is_none() { if t.elapsed().as_secs() > 5 { eprintln!("no picture of the screen"); std::process::exit(3) } std::thread::sleep(std::time::Duration::from_millis(10)) }
    hub.send(Event::Prepare);
    if !task.is_empty() { hub.send(Event::Task(task)) }
    let _ears = ears.and_then(|want| {
        let pick = if want.is_empty() { "parakeet" } else { &want };
        let from = std::env::var("NOGROUND_VOICE_FILE").map_or(noground::ears::Source::Program("pw-record --rate 16000 --channels 1 --format s16 -".into()), noground::ears::Source::File);
        noground::ears::engine_command(pick).and_then(|c| noground::ears::listen(hub.clone(), os.clone(), &c, from)).map_err(|m| eprintln!("{m}; type instructions instead")).ok()
    });
    println!("{:#?}", Engine::new(hub, rx, os, opts).run());
}

/// Driven by another program over stdin and stdout, one JSON object per line (see relay.rs for the model's part).
/// In:  {"op":"task","text":..} {"op":"steer","text":..} {"op":"stop"} {"op":"resume"} {"op":"yes","id":N} {"op":"no","id":N} {"op":"quit"}
/// Out: {"ev":"ready","screen":[w,h],"version":..} {"ev":"show","v":{..}} {"ev":"exit","stats":{..}}, and the model lines.
#[cfg(target_os = "linux")]
fn serve(hub: std::sync::Arc<Hub>, rx: std::sync::mpsc::Receiver<In>, opts: Opts, relay: std::sync::Arc<noground::relay::Relay>, show: Option<String>) {
    use serde_json::json;
    let r = relay.clone();
    let os = noground::x11::X11::start_with(hub.clone(), show.as_deref(), Some(std::sync::Arc::new(move |v| r.emit(&json!({"ev": "show", "v": v}))))).unwrap_or_else(|e| { relay.emit(&json!({"ev": "exit", "error": e})); std::process::exit(3) });
    let t = std::time::Instant::now();
    while hub.latest().is_none() { if t.elapsed().as_secs() > 10 { relay.emit(&json!({"ev": "exit", "error": "no picture of the screen"})); std::process::exit(3) } std::thread::sleep(std::time::Duration::from_millis(10)) }
    let f = hub.latest().unwrap();
    relay.emit(&json!({"ev": "ready", "screen": [f.w, f.h], "version": env!("CARGO_PKG_VERSION")}));
    hub.send(Event::Prepare);
    let (h, r) = (hub.clone(), relay.clone());
    std::thread::spawn(move || {
        for l in std::io::stdin().lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&l) else { continue };
            if r.deliver(&v) { continue }
            let text = v["text"].as_str().unwrap_or_default().to_string();
            let id = v["id"].as_u64().unwrap_or(0) as u32;
            match v["op"].as_str().unwrap_or("") { "task" => h.send(Event::Task(text)), "steer" => h.send(Event::Steer(text)), "stop" => h.stop("relay: stop"), "resume" => h.send(Event::Resume), "yes" => h.send(Event::Yes(id)), "no" => h.send(Event::No(id)), "quit" => break, _ => {} }
        }
        let _ = h.tx.send(In::Quit);
    });
    let s = Engine::new(hub, rx, os, opts).run();
    relay.emit(&json!({"ev": "exit", "stats": {"turns": s.turns, "input": s.usage.input, "cached": s.usage.cached, "output": s.usage.output, "model_actions": s.model, "batch_actions": s.batch, "reflex_actions": s.reflex, "clicks": s.clicks, "first_token_ms": s.first_token_ms, "finished": s.finished}}));
}
#[cfg(not(target_os = "linux"))]
fn serve(_: std::sync::Arc<Hub>, _: std::sync::mpsc::Receiver<In>, _: Opts, _: std::sync::Arc<noground::relay::Relay>, _: Option<String>) { eprintln!("noground serve runs on Linux (X11), for example inside a sandbox"); std::process::exit(2) }

fn command(h: &Hub, l: &str) {
    match l.trim() { "" => {} "stop" => h.stop("typed stop"), "go on" => h.send(Event::Resume), o => match o.split_once(' ') {
        Some(("yes", n)) => h.send(Event::Yes(n.trim().parse().unwrap_or(0))), Some(("no", n)) => h.send(Event::No(n.trim().parse().unwrap_or(0))), _ => h.send(Event::Steer(o.into())) } }
}

/// Create atomically: no prior file or symlink is trusted or truncated.
fn create_inbox(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true)
        .mode(0o600).open(path)?;
    check_inbox(&file)?;
    Ok(file)
}

fn check_inbox(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    extern "C" { fn geteuid() -> u32; }
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != unsafe { geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,
            "inbox must be an owner-only regular file"));
    }
    Ok(())
}

/// Tail the created descriptor, never a new file substituted at its path.
fn inbox(h: std::sync::Arc<Hub>, file: std::fs::File) {
    use std::io::BufRead;
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(file);
        let mut pending = Vec::new();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if let Err(e) = check_inbox(reader.get_ref()) {
                eprintln!("inbox disabled: {e}");
                return;
            }
            loop {
                match reader.read_until(b'\n', &mut pending) {
                    Ok(0) => break,
                    Ok(_) if pending.last() == Some(&b'\n') => {
                        if let Err(e) = check_inbox(reader.get_ref()) {
                            eprintln!("inbox disabled: {e}");
                            return;
                        }
                        if let Ok(line) = std::str::from_utf8(&pending) { command(&h, line) }
                        pending.clear();
                    }
                    Ok(_) => break,
                    Err(e) => { eprintln!("inbox disabled: {e}"); return }
                }
            }
        }
    });
}

#[cfg(test)]
mod inbox_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn inbox_creation_is_private_and_never_reuses_an_existing_file() {
        let path = std::env::temp_dir().join(format!("noground-inbox-{}-{:?}",
            std::process::id(), std::thread::current().id()));
        let file = create_inbox(&path).unwrap();
        assert_eq!(file.metadata().unwrap().mode() & 0o077, 0);
        assert_eq!(create_inbox(&path).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        file.set_permissions(std::fs::Permissions::from_mode(0o660)).unwrap();
        assert_eq!(check_inbox(&file).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        std::fs::remove_file(path).unwrap();
    }
}

/// Ctrl-C ends the run in an orderly way, so the log and the video are complete.
fn on_interrupt(tx: std::sync::mpsc::Sender<In>) {
    static HIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn hit(_: i32) { HIT.store(true, std::sync::atomic::Ordering::SeqCst) }
    extern "C" { fn signal(n: i32, f: extern "C" fn(i32)) -> usize; }
    unsafe { signal(2, hit); signal(15, hit); }
    std::thread::spawn(move || loop { std::thread::sleep(std::time::Duration::from_millis(50)); if HIT.load(std::sync::atomic::Ordering::SeqCst) { let _ = tx.send(In::Quit); return } });
}
