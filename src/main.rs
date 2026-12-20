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
  --apps A,B        only these apps may be used
  --listen          keep running and take instructions by voice, hands-free
  --ears NAME       speech engine: claude (Claude Code's own dictation on your Claude login, nothing to install),
                    codex (OpenAI transcription through your Codex ChatGPT login, nothing to install),
                    parakeet, whisper, nemotron (Linux), apple (Mac), or any command that follows ears/ears.py
                    (default: claude if Claude Code is installed; else codex if Codex is signed in with ChatGPT,
                    with parakeet listening until Codex connects if setup-voice was run; else parakeet;
                    else apple on a Mac)
  --camera default  also show the model your camera; or a command that writes raw 640x360 BGRA frames
  --always-full     send the full picture every time, even if little changed
  --speak           say replies and questions out loud
  --voice COMMAND   speak with this command instead of the system voice; it gets the text on its input
  --no-ahead        do not teach the model to plan steps it cannot see yet (Mac)
  --no-video        do not show the model recent motion
  --ask             wait for your yes before risky actions such as Send, Delete or Buy (off by default)
  --strict          like --ask, and also ask before anything that cannot be identified
  --max-turns N     stop after this many looks at the screen (default 200)
  --hold MS         how long a click or key is held (default 6)
  --record FILE     Mac: save a video with the overlay. Linux: save overlay events, for adding to a video
  --log FILE        save every decision as JSON lines
  --script FILE     replay canned replies instead of using a model (blank line between replies)

While it runs: move the mouse to take over, say or type \"go on\" to hand back,
Escape twice to stop. Say or type \"quit\" to close noground. On a Mac, hold right Option to talk, tap it twice for hands-free,
or press Ctrl+Option+Space to type.";

fn main() {
    let mut serving = false;
    let mut a = std::env::args().skip(1).filter(|x| !x.starts_with("-psn")).collect::<Vec<_>>().into_iter();
    match a.next().as_deref() {
        Some("run") => {}
        Some("serve") => serving = true,
        Some("proxy") => { if let Err(e) = noground::proxy::serve(&a.next().unwrap_or("127.0.0.1:8788".into())) { eprintln!("{e}"); std::process::exit(1) } return }
        Some("guard") => std::process::exit(noground::backend::guard(&a.collect::<Vec<_>>())), // keeps a model or speech tool from outliving noground
        Some("hear-codex") => std::process::exit(hear_codex()), // the codex speech engine, started by noground itself
        Some("hear-claude") => std::process::exit(hear_claude()), // the claude speech engine, started by noground itself
        Some("claude-heard") => std::process::exit(noground::hear_claude::hook(&a.next().unwrap_or_default())), // its hook, run by Claude Code
        Some("setup-voice") => { if let Err(e) = noground::ears::setup() { eprintln!("{e}"); std::process::exit(1) } return }
        Some("--version" | "-V" | "version") => { println!("noground {}", env!("CARGO_PKG_VERSION")); return }
        // Opened from the Finder: wait for something to do, spoken or typed.
        None if cfg!(target_os = "macos") && std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/")) && !std::io::IsTerminal::is_terminal(&std::io::stdout()) => {
            // Use whichever of Claude Code and Codex is installed. If neither is, the setup window offers to install Claude Code.
            let (home, path) = (std::env::var("HOME").unwrap_or_default(), std::env::var("PATH").unwrap_or_default());
            let has = |t: &str| noground::backend::installed(t, &home, &path).contains('/');
            let mut v = vec!["--listen".to_string(), "--type".into()];
            // Keep a record of each session, so a slow or odd run can be looked at afterwards. The last 20 are kept.
            let logs = format!("{home}/Library/Logs/noground");
            if std::fs::create_dir_all(&logs).is_ok() {
                let mut old: Vec<_> = std::fs::read_dir(&logs).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect()).unwrap_or_default();
                old.sort();
                for p in old.iter().rev().skip(19) { let _ = std::fs::remove_file(p); }
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                v.extend(["--log".into(), format!("{logs}/{t}.jsonl")]);
            }
            if !has("claude") { if has("codex") { v.extend(["--backend".into(), "codex".into()]) } else { std::env::set_var("NOGROUND_NO_MODEL", "1") } }
            a = v.into_iter()
        }
        _ => { println!("{HELP}"); return }
    }
    let (mut task, mut f) = (String::new(), std::collections::HashMap::new());
    while let Some(x) = a.next() {
        match x.strip_prefix("--") { Some(k @ ("strict" | "ask" | "no-video" | "no-ahead" | "speak" | "always-full" | "type" | "listen")) => { f.insert(k.to_string(), String::new()); } Some(k) => { f.insert(k.into(), a.next().unwrap_or_default()); } None => task = x }
    }
    let g = |k: &str, d: &str| f.get(k).cloned().unwrap_or(d.into());
    let relay = serving.then(|| noground::relay::Relay::new(Box::new(std::io::stdout())));
    let kind = if let Some(r) = &relay { Kind::Relay(r.clone()) } else if let Some(p) = f.get("script") { Kind::Script(std::fs::read_to_string(p).expect("script file").split("\n\n").map(|s| format!("{}\n", s.trim_end())).collect()) } else { match g("backend", "claude").as_str() {
        "claude" => Kind::Claude { model: g("model", "claude-sonnet-5-5"), effort: g("effort", "low") },
        "codex" => Kind::Codex { model: g("model", "gpt-6.1-terra"), effort: g("effort", "low"), ssh: f.get("ssh").cloned(), tier: f.get("tier").cloned() },
        "local" => Kind::Local { url: g("url", "http://127.0.0.1:8080/v1"), model: g("model", "qwen4-35b-a3b-vision") },
        o => { eprintln!("unknown backend {o}"); std::process::exit(2) }
    } };
    let mut opts = Opts { cfg: Cfg { rotate: !matches!(kind, Kind::Local { .. } | Kind::Script(_)), gap_max: if f.contains_key("camera") { 700 } else { 8000 }, stateless: matches!(kind, Kind::Local { .. }), ..Cfg::default() }, kind, policy: Policy { apps: g("apps", "").split(',').filter(|s| !s.is_empty()).map(|s| s.trim().into()).collect(), strict: f.contains_key("strict"), ask: f.contains_key("ask") || f.contains_key("strict") },
        max_turns: g("max-turns", if f.contains_key("listen") { "2000" } else { "200" }).parse().unwrap_or(200), hold_ms: g("hold", "6").parse().unwrap_or(6), video: !f.contains_key("no-video"), ahead: !f.contains_key("no-ahead"), speak: f.contains_key("speak"), compact: !f.contains_key("always-full"), log: f.get("log").and_then(|p| std::fs::File::create(p).ok()), once: !f.contains_key("listen") };
    let (hub, rx) = Hub::new();
    let rec = f.get("record").cloned();
    on_interrupt(hub.tx.clone());
    if let Some(r) = relay { opts.once = false; return serve(hub, rx, opts, r, rec) }
    let listen = f.contains_key("listen");
    if task.is_empty() && !listen { eprintln!("say what to do, or use --listen and speak"); std::process::exit(2) }
    let ears = if listen { Some(g("ears", "")) } else { None };
    if let Some(v) = f.get("voice") { std::env::set_var("NOGROUND_VOICE_COMMAND", v) }
    if let Some(c) = f.get("camera") { noground::camera::start(hub.clone(), c) }
    if f.contains_key("type") { std::env::set_var("NOGROUND_OPEN_TYPING", "1") }
    run(hub, rx, opts, task, rec, ears);
}

#[cfg(target_os = "macos")]
fn run(hub: std::sync::Arc<Hub>, rx: std::sync::mpsc::Receiver<In>, opts: Opts, task: String, rec: Option<String>, ears: Option<String>) {
    use noground::mac::Mac;
    let os = Mac::start(hub.clone(), rec.as_deref());
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        while hub.latest().is_none() { if t.elapsed().as_secs() > 600 && std::env::var_os("NOGROUND_SETTING_UP").is_none() { eprintln!("no picture of the screen; check the Screen Recording permission"); std::process::exit(3) } std::thread::sleep(std::time::Duration::from_millis(20)) }
        hub.send(Event::Prepare);
        if !task.is_empty() { hub.send(Event::Task(task)) }
        let _ears = ears.and_then(|want| {
            if want == "apple" { Mac::hands_free(); return None }
            let file = std::env::var("NOGROUND_VOICE_FILE").ok();
            let from = file.map_or(noground::ears::Source::Pushed, noground::ears::Source::File);
            let live = matches!(from, noground::ears::Source::Pushed);
            // When every engine has stopped, Apple's recognizer takes over.
            match noground::ears::listen(hub.clone(), os.clone(), &noground::ears::pick(&want, "parakeet"), from, Box::new(Mac::hands_free)) {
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
        let from = std::env::var("NOGROUND_VOICE_FILE").map_or(noground::ears::Source::Program("pw-record --rate 16000 --channels 1 --format s16 -".into()), noground::ears::Source::File);
        noground::ears::listen(hub.clone(), os.clone(), &noground::ears::pick(&want, "parakeet"), from, Box::new(|| eprintln!("no voice; type instructions instead"))).map_err(|m| eprintln!("{m}; type instructions instead")).ok()
    });
    // Lines typed into the terminal steer the model while it works.
    let h = hub.clone();
    std::thread::spawn(move || for l in std::io::stdin().lines().map_while(Result::ok) { match l.trim() { "" => {} "stop" => h.stop("typed stop"), q if noground::ears::is_quit(q) => { h.stop("typed quit"); extern "C" { fn raise(n: i32) -> i32; } unsafe { raise(2) }; return } "go on" => h.send(Event::Resume), o => match o.split_once(' ') { Some(("yes", n)) => h.send(Event::Yes(n.parse().unwrap_or(0))), Some(("no", n)) => h.send(Event::No(n.parse().unwrap_or(0))), _ => h.send(Event::Steer(o.into())) } } });
    println!("{:#?}", Engine::new(hub, rx, os, opts).run());
}

#[cfg(feature = "codex-voice")] fn hear_codex() -> i32 { noground::hear_codex::hear() }
#[cfg(feature = "claude-voice")] fn hear_claude() -> i32 { noground::hear_claude::hear() }
#[cfg(not(feature = "claude-voice"))] fn hear_claude() -> i32 { eprintln!("this build of noground has no claude voice"); 1 }
#[cfg(not(feature = "codex-voice"))] fn hear_codex() -> i32 { eprintln!("this build of noground has no codex voice"); 1 }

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

/// Ctrl-C ends the run in an orderly way, so the log and the video are complete.
fn on_interrupt(tx: std::sync::mpsc::Sender<In>) {
    static HIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn hit(_: i32) { HIT.store(true, std::sync::atomic::Ordering::SeqCst) }
    extern "C" { fn signal(n: i32, f: extern "C" fn(i32)) -> usize; }
    unsafe { signal(2, hit); signal(15, hit); }
    std::thread::spawn(move || loop { std::thread::sleep(std::time::Duration::from_millis(50)); if HIT.load(std::sync::atomic::Ordering::SeqCst) { let _ = tx.send(In::Quit); return } });
}
