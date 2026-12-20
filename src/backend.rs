//! Warm, streaming connections to the models. Each one takes a picture and a line of status and streams text back.

use crate::keyguard;
use base64::Engine;
use serde_json::{json, Value};
use std::{io::{BufRead, BufReader, Read, Write}, process::{Child, ChildStdin, Command, Stdio}, sync::{atomic::{AtomicBool, AtomicU64, Ordering::SeqCst}, Arc, Mutex}, time::Duration};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage { pub input: u64, pub cached: u64, pub output: u64 }

#[derive(Clone, Debug, PartialEq)]
pub enum Out { Delta(String), End { normal: bool, usage: Usage }, Dead(String) }

pub type Sink = Box<dyn Fn(Out) + Send + Sync>;

pub trait Session: Send {
    fn send(&mut self, jpeg: Option<&[u8]>, text: &str);
    fn interrupt(&mut self);
}

#[derive(Clone, Debug)]
pub enum Kind { Claude { model: String, effort: String }, Codex { model: String, effort: String, ssh: Option<String>, tier: Option<String> }, Local { url: String, model: String }, Script(Vec<String>),
    /// The program that started noground talks to the model (see relay.rs).
    Relay(Arc<crate::relay::Relay>) }

impl Kind {
    /// What to tell the user when the program behind this model is not there.
    pub fn missing(&self) -> &'static str {
        match self { Kind::Relay(_) => "The program that started noground stopped answering", Kind::Codex { ssh: Some(_), .. } => "Could not start ssh. Check that it is installed", Kind::Codex { .. } => "Codex was not found. Install it from openai.com/codex and run codex login", _ => "Claude Code was not found. Install it from claude.com/claude-code and sign in" }
    }
}

pub fn open(kind: &Kind, system: &str, sink: Sink) -> Result<Box<dyn Session>, String> {
    Ok(match kind {
        Kind::Claude { model, effort } => Box::new(claude(model, effort, system, sink)?),
        Kind::Codex { model, effort, ssh, tier } => Box::new(codex(model, effort, ssh.as_deref(), tier.as_deref(), system, sink)?),
        Kind::Local { url, model } => Box::new(Local::new(url, model, system, sink)?),
        Kind::Script(r) => Box::new(Script { replies: r.clone().into(), sink }),
        Kind::Relay(r) => r.open(system, sink),
    })
}

fn b64(j: &[u8]) -> String { base64::engine::general_purpose::STANDARD.encode(j) }

/// Stops the child when the session is dropped, so no model process outlives a run. The child runs in a process
/// group of its own, made for it, because `codex` installed with npm is a Node launcher that does not pass a quit on
/// to the real program it starts: killing only the launcher left that program running. The whole group is asked to
/// quit, then killed if anything in it is still there after 1.5 s.
struct Proc(Child);
impl Drop for Proc { fn drop(&mut self) {
    extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
    let g = -(self.0.id() as i32);
    unsafe { kill(g, 15) };
    for _ in 0..30 { let _ = self.0.try_wait(); if unsafe { kill(g, 0) } != 0 { return } std::thread::sleep(std::time::Duration::from_millis(50)) }
    unsafe { kill(g, 9) };
    let _ = self.0.kill(); let _ = self.0.wait();
} }

/// Where a command-line tool is installed. An app opened from the Finder does not get the terminal's PATH, so the usual places are checked too.
pub fn installed(name: &str, home: &str, path: &str) -> String {
    let mut dirs: Vec<std::path::PathBuf> = vec![format!("{home}/.local/bin").into()];
    dirs.extend(std::env::split_paths(path));
    dirs.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into(), format!("{home}/.npm-global/bin").into(), format!("{home}/.bun/bin").into(), format!("{home}/.volta/bin").into()]);
    let mut nvm: Vec<_> = std::fs::read_dir(format!("{home}/.nvm/versions/node")).into_iter().flatten().flatten().map(|d| d.path()).collect();
    nvm.sort_by_key(|d| d.file_name().map(|n| n.to_string_lossy().trim_start_matches('v').split('.').map(|x| x.parse().unwrap_or(0)).collect::<Vec<u32>>()));
    dirs.extend(nvm.into_iter().rev().map(|d| d.join("bin")));
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file()).map_or(name.into(), |p| p.to_string_lossy().into())
}
fn tool(name: &str) -> Command { let v = |k| std::env::var(k).unwrap_or_default(); Command::new(installed(name, &v("HOME"), &v("PATH"))) }

/// `noground guard COMMAND...`: runs COMMAND with this process's input and output, in this process's group, and
/// ends with it. If noground goes away without stopping it (a crash, a force quit), the whole group is ended, so no
/// model or speech process is left running on its own. Model tools do not reliably quit when their input closes.
pub fn guard(cmd: &[String]) -> i32 {
    extern "C" { fn kill(pid: i32, sig: i32) -> i32; fn signal(sig: i32, h: usize) -> usize; }
    let Some((prog, args)) = cmd.split_first() else { return 2 };
    let parent = std::os::unix::process::parent_id();
    let mut c = match Command::new(prog).args(args).spawn() { Ok(c) => c, Err(e) => { eprintln!("could not start {prog}: {e}"); return 1 } };
    loop {
        if let Ok(Some(s)) = c.try_wait() { return s.code().unwrap_or(1) }
        if std::os::unix::process::parent_id() != parent {
            unsafe { signal(15, 1); kill(0, 15) }; // the guard ignores its own quit so it can still make sure
            for _ in 0..30 { if let Ok(Some(_)) = c.try_wait() { break } std::thread::sleep(std::time::Duration::from_millis(50)) }
            unsafe { kill(0, 9) };
            return 1
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// The same command, started through `noground guard` in a process group of its own.
pub fn guarded(c: &Command) -> Command {
    let mut g = std::env::current_exe().map(Command::new).unwrap_or_else(|_| Command::new(c.get_program()));
    if g.get_program() != c.get_program() { g.arg("guard").arg(c.get_program()); }
    g.args(c.get_args());
    // Only what the command was given explicitly: every caller starts from an empty environment, so no key can slip in.
    g.env_clear();
    for (k, v) in c.get_envs() { match v { Some(v) => { g.env(k, v); } None => { g.env_remove(k); } } }
    if let Some(d) = c.get_current_dir() { g.current_dir(d); }
    std::os::unix::process::CommandExt::process_group(&mut g, 0);
    g
}

fn spawn(mut c: Command) -> Result<(Proc, ChildStdin, impl Iterator<Item = Value>), String> {
    c.env_clear().envs(keyguard::child_env(std::env::vars())).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Installed with npm, the tool is a script that needs the node next to it.
    if let Some(d) = std::path::Path::new(c.get_program()).parent().filter(|d| d.is_absolute()).map(|d| d.to_path_buf()) { c.env("PATH", format!("{}:{}", d.display(), std::env::var("PATH").unwrap_or_default())); }
    let program = c.get_program().to_owned();
    let mut c = guarded(&c);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut p = c.spawn().map_err(|e| format!("could not start {program:?}: {e}"))?;
    let (i, o) = (p.stdin.take().unwrap(), p.stdout.take().unwrap());
    Ok((Proc(p), i, BufReader::new(o).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok())))
}
fn put(w: &Mutex<ChildStdin>, v: &Value) { let mut w = w.lock().unwrap(); let _ = writeln!(w, "{v}"); let _ = w.flush(); }

// ---- Claude Code ----
struct Claude { _p: Proc, w: Mutex<ChildStdin>, n: u64 }

fn claude(model: &str, effort: &str, system: &str, sink: Sink) -> Result<Claude, String> {
    let mut c = tool("claude");
    c.args(["-p", "--model", model, "--input-format", "stream-json", "--output-format", "stream-json", "--include-partial-messages", "--verbose", "--tools", "", "--strict-mcp-config", "--setting-sources", "", "--no-session-persistence", "--system-prompt", system]);
    if !effort.is_empty() { c.args(["--effort", effort]); }
    c.current_dir(std::env::temp_dir());
    let (p, w, lines) = spawn(c)?;
    std::thread::spawn(move || {
        for v in lines { if let Some(o) = claude_event(&v) { let dead = matches!(o, Out::Dead(_)); sink(o); if dead { return } } }
        sink(Out::Dead("Claude Code exited".into()));
    });
    Ok(Claude { _p: p, w: Mutex::new(w), n: 0 })
}
pub fn claude_event(v: &Value) -> Option<Out> {
    match v["type"].as_str()? {
        "system" if v["subtype"] == "init" => keyguard::claude_ok(v).err().map(Out::Dead),
        "stream_event" => v["event"]["delta"]["text"].as_str().map(|t| Out::Delta(t.into())),
        "result" => {
            let u = &v["usage"];
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            if v["is_error"] == true && v["subtype"] == "success" { return Some(Out::Dead(v["result"].as_str().unwrap_or("model error").chars().take(200).collect())) }
            Some(Out::End { normal: v["subtype"] == "success" && v["stop_reason"] != "max_tokens", usage: Usage { input: n("input_tokens") + n("cache_creation_input_tokens"), cached: n("cache_read_input_tokens"), output: n("output_tokens") } })
        }
        _ => None,
    }
}
impl Session for Claude {
    fn send(&mut self, jpeg: Option<&[u8]>, text: &str) {
        let mut c = vec![];
        if let Some(j) = jpeg { c.push(json!({"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":b64(j)}})) }
        c.push(json!({"type":"text","text":text}));
        put(&self.w, &json!({"type":"user","message":{"role":"user","content":c}}));
    }
    fn interrupt(&mut self) { self.n += 1; put(&self.w, &json!({"type":"control_request","request_id":format!("i{}", self.n),"request":{"subtype":"interrupt"}})) }
}

// ---- Codex ----
/// Codex is a coding agent: by default it adds about 27,600 tokens of tools, skills and plug-ins to every session. None are of use here,
/// and a model that can run commands is not wanted. Names an older or newer Codex does not know are ignored by it.
const CODEX_OFF: [&str; 18] = ["apps", "plugins", "remote_plugin", "browser_use", "browser_use_external", "computer_use", "image_generation", "goals", "hooks", "multi_agent", "shell_tool", "unified_exec", "view_image", "tool_suggest", "skill_search", "sleep_tool", "code_mode_host", "workspace_dependencies"];
fn codex_args() -> Vec<String> {
    let mut v: Vec<String> = CODEX_OFF.iter().map(|f| format!("features.{f}=false")).collect();
    v.extend(["web_search=\"disabled\"", "skills.include_instructions=false", "include_apps_instructions=false", "include_permissions_instructions=false", "include_environment_context=false", "include_collaboration_mode_instructions=false", "tools.update_plan.enabled=false", "tools.experimental_request_user_input.enabled=false"].map(String::from));
    v
}
/// The user's own tool servers are switched off by name for this one thread.
pub fn codex_no_servers(config: &Value) -> Value {
    Value::Object(config["config"]["mcp_servers"].as_object().into_iter().flatten().map(|(k, _)| (format!("mcp_servers.{k}.enabled"), json!(false))).collect())
}
struct Codex { _p: Proc, w: Arc<Mutex<ChildStdin>>, thread: Arc<(Mutex<CodexState>, std::sync::Condvar)>, n: u64, effort: String }
/// Codex folds a message that arrives during a reply into that reply, so messages are handed over one at a time.
#[derive(Default)] pub struct CodexState { pub thread: Option<String>, turn: Option<String>, failed: bool, interrupt: bool, busy: bool, queue: std::collections::VecDeque<Value> }
impl CodexState {
    /// A new message: returns it if it can go now, else keeps it for later.
    pub fn offer(&mut self, m: Value) -> Option<Value> { if self.busy { self.queue.push_back(m); None } else { self.busy = true; Some(m) } }
    fn cut(&self) -> Value { json!({"id":9,"method":"turn/interrupt","params":{"threadId":self.thread,"turnId":self.turn}}) }
    /// The reply has begun. Returns the interruption that was asked for before it had a name.
    pub fn started(&mut self, turn: &str) -> Option<Value> { self.turn = Some(turn.into()); std::mem::take(&mut self.interrupt).then(|| self.cut()) }
    /// The reply is over. Returns the next message to send.
    pub fn ended(&mut self) -> Option<Value> { self.turn = None; self.interrupt = false; let m = self.queue.pop_front(); self.busy = m.is_some(); m }
    /// Stop the current reply. With no reply under way there is nothing to stop, and the next one must not suffer for it.
    pub fn stop(&mut self) -> Option<Value> { if self.turn.is_some() { Some(self.cut()) } else { self.interrupt = self.busy; None } }
}

fn codex(model: &str, effort: &str, ssh: Option<&str>, tier: Option<&str>, system: &str, sink: Sink) -> Result<Codex, String> {
    let mut c;
    if let Some(h) = ssh {
        c = Command::new("ssh");
        // The far side also starts from an empty environment, so a key set over there cannot leak in.
        c.args(["-T", "-o", "BatchMode=yes", h, "mkdir -p /tmp/noground && cd /tmp/noground && exec env -i HOME=\"$HOME\" USER=\"$USER\" PATH=\"$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin\" codex app-server"]);
        c.arg(codex_args().iter().map(|a| format!("-c '{a}'")).collect::<Vec<_>>().join(" "));
    } else { c = tool("codex"); c.arg("app-server").args(codex_args().into_iter().flat_map(|a| ["-c".into(), a])).current_dir(std::env::temp_dir()); }
    let (p, w, lines) = spawn(c)?;
    let w = Arc::new(Mutex::new(w));
    let st = Arc::new((Mutex::new(CodexState::default()), std::sync::Condvar::new()));
    let mut start = json!({"model":model,"ephemeral":true,"cwd":"/tmp","sandbox":"read-only","approvalPolicy":"never","baseInstructions":system});
    if let Some(t) = tier { start["serviceTier"] = json!(t) }
    put(&w, &json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"noground","version":env!("CARGO_PKG_VERSION")}}}));
    let (w2, st2) = (w.clone(), st.clone());
    std::thread::spawn(move || {
        let mut usage = Usage::default();
        let fail = |m: String| { let mut s = st2.0.lock().unwrap(); s.failed = true; st2.1.notify_all(); drop(s); sink(Out::Dead(m)) };
        for v in lines {
            if v["id"].is_u64() && v.get("error").is_some() { return fail(v["error"]["message"].as_str().unwrap_or("Codex error").into()) }
            match v["id"].as_u64() {
                Some(1) => { put(&w2, &json!({"method":"initialized","params":{}})); put(&w2, &json!({"id":2,"method":"account/read","params":{}})) }
                Some(2) => { if let Err(e) = keyguard::codex_ok(&v["result"]) { return fail(e) } put(&w2, &json!({"id":4,"method":"config/read","params":{}})) }
                Some(4) => { start["config"] = codex_no_servers(&v["result"]); put(&w2, &json!({"id":3,"method":"thread/start","params":start})) }
                Some(3) => { st2.0.lock().unwrap().thread = v["result"]["thread"]["id"].as_str().map(Into::into); st2.1.notify_all() }
                _ => {}
            }
            let q = &v["params"];
            match v["method"].as_str().unwrap_or("") {
                "turn/started" => {
                    let cut = st2.0.lock().unwrap().started(q["turn"]["id"].as_str().unwrap_or(""));
                    if let Some(c) = cut { put(&w2, &c) }
                }
                "item/agentMessage/delta" => if let Some(t) = q["delta"].as_str() { sink(Out::Delta(t.into())) },
                "thread/tokenUsage/updated" => { let u = &q["tokenUsage"]["last"]; let n = |k: &str| u[k].as_u64().unwrap_or(0); usage = Usage { input: n("inputTokens").saturating_sub(n("cachedInputTokens")), cached: n("cachedInputTokens"), output: n("outputTokens") } }
                "error" if q["willRetry"] != true => return fail(q["error"]["message"].as_str().unwrap_or("Codex error").into()),
                "turn/completed" => {
                    let next = st2.0.lock().unwrap().ended();
                    sink(Out::End { normal: q["turn"]["status"] == "completed", usage: std::mem::take(&mut usage) });
                    if let Some(m) = next { put(&w2, &m) }
                }
                _ => {}
            }
        }
        fail("Codex exited".into())
    });
    Ok(Codex { _p: p, w, thread: st, n: 100, effort: effort.into() })
}
impl Session for Codex {
    fn send(&mut self, jpeg: Option<&[u8]>, text: &str) {
        let g = self.thread.0.lock().unwrap();
        let (mut g, _) = self.thread.1.wait_timeout_while(g, Duration::from_secs(15), |s| s.thread.is_none() && !s.failed).unwrap();
        let Some(t) = g.thread.clone() else { return }; // the reader already reported why
        let mut input = vec![];
        if let Some(j) = jpeg { input.push(json!({"type":"image","url":format!("data:image/jpeg;base64,{}", b64(j))})) }
        input.push(json!({"type":"text","text":text}));
        self.n += 1;
        let m = json!({"id":self.n,"method":"turn/start","params":{"threadId":t,"effort":self.effort,"input":input}});
        if let Some(m) = g.offer(m) { put(&self.w, &m) }
    }
    fn interrupt(&mut self) { let cut = self.thread.0.lock().unwrap().stop(); if let Some(c) = cut { put(&self.w, &c) } }
}

// ---- A model on the user's own computer (llama.cpp and compatible servers) ----
struct Local { host: String, port: u16, path: String, model: String, system: String, sink: Arc<Sink>, turn: Arc<AtomicU64>, stop: Arc<AtomicBool> }
impl Local {
    fn new(url: &str, model: &str, system: &str, sink: Sink) -> Result<Self, String> {
        let r = url.strip_prefix("http://").ok_or("a local model address must start with http://")?;
        let (hp, path) = r.split_once('/').map_or((r, String::new()), |(a, b)| (a, format!("/{}", b.trim_end_matches('/'))));
        let (host, port) = hp.rsplit_once(':').and_then(|(h, p)| Some((h, p.parse().ok()?))).unwrap_or((hp, 80));
        if !keyguard::local_host_ok(host) { return Err(format!("{host} is not one of your own computers; refusing to send your screen there")) }
        Ok(Local { host: host.into(), port, path, model: model.into(), system: system.into(), sink: Arc::new(sink), turn: Arc::default(), stop: Arc::default() })
    }
}
impl Session for Local {
    /// Every turn stands alone: instructions, one picture, one status. The history never grows.
    fn send(&mut self, jpeg: Option<&[u8]>, text: &str) {
        let mut c = vec![];
        if let Some(j) = jpeg { c.push(json!({"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{}", b64(j))}})) }
        c.push(json!({"type":"text","text":text}));
        let body = json!({"model":self.model,"stream":true,"temperature":0,"max_tokens":600,"cache_prompt":true,"speculative.n_max":0,"speculative.n_min":0,"grammar":include_str!("actions.gbnf"),"stream_options":{"include_usage":true},"chat_template_kwargs":{"enable_thinking":false},
            "messages":[{"role":"system","content":self.system},{"role":"user","content":c}]}).to_string();
        let req = format!("POST {}/chat/completions HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", self.path, self.host, self.port, body.len());
        let (sink, addr) = (self.sink.clone(), (self.host.clone(), self.port));
        self.stop = Arc::default();
        let stop = self.stop.clone();
        self.turn.fetch_add(1, SeqCst);
        std::thread::spawn(move || {
            let go = || -> Result<(bool, Usage), String> {
                let mut s = std::net::TcpStream::connect(addr).map_err(|e| e.to_string())?;
                s.write_all(req.as_bytes()).and_then(|_| s.write_all(body.as_bytes())).map_err(|e| e.to_string())?;
                let mut r = BufReader::new(s.take(u64::MAX));
                let mut first = String::new(); r.read_line(&mut first).map_err(|e| e.to_string())?;
                if !first.contains(" 200") { return Err(format!("local model answered {}", first.trim())) }
                let (mut normal, mut u) = (false, Usage::default());
                for l in r.lines().map_while(Result::ok) {
                    if stop.load(SeqCst) { return Ok((false, u)) }
                    let Some(v) = l.strip_prefix("data: ").and_then(|d| serde_json::from_str::<Value>(d).ok()) else { continue };
                    if let Some(t) = v["choices"][0]["delta"]["content"].as_str() { if !t.is_empty() { sink(Out::Delta(t.into())) } }
                    if v["choices"][0]["finish_reason"] == "stop" { normal = true }
                    if let Some(n) = v["usage"]["prompt_tokens"].as_u64() { let c = v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0); u = Usage { input: n - c.min(n), cached: c, output: v["usage"]["completion_tokens"].as_u64().unwrap_or(0) } }
                }
                Ok((normal, u))
            };
            match go() { Ok((normal, usage)) => sink(Out::End { normal, usage }), Err(e) => sink(Out::Dead(e)) }
        });
    }
    fn interrupt(&mut self) { self.stop.store(true, SeqCst) }
}

// ---- Canned replies, for tests that must cost nothing ----
struct Script { replies: std::collections::VecDeque<String>, sink: Sink }
impl Session for Script {
    fn send(&mut self, _: Option<&[u8]>, text: &str) {
        let r = if text.contains("Warm-up.") { "w\n".into() } else { self.replies.pop_front().unwrap_or("done\n".into()) };
        for c in r.as_bytes().chunks(5) { (self.sink)(Out::Delta(String::from_utf8_lossy(c).into())) }
        (self.sink)(Out::End { normal: true, usage: Usage::default() });
    }
    fn interrupt(&mut self) {}
}
