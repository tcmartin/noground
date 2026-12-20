//! A local stand-in for the OpenAI and Anthropic chat APIs, answered by Claude Code or Codex on the user's own login.
//!
//! It exists so the SDKs can be tested end to end, through exactly the request format a product sends, without paying
//! for API calls. It listens on this computer only, and the model processes it starts get no API keys (see keyguard.rs).
//!
//! The APIs are stateless: every request carries the whole chat. Claude Code and Codex keep a conversation instead.
//! So the proxy keeps one warm conversation per chat, found by a fingerprint of the history it has already seen,
//! and sends only the newest message. A chat that grows one turn at a time therefore costs what it costs in noground.

use crate::backend::{self, Kind, Out, Session, Usage};
use base64::Engine;
use serde_json::{json, Value};
use std::{collections::hash_map::DefaultHasher, hash::{Hash, Hasher}, io::{BufRead, BufReader, Read, Write}, net::{TcpListener, TcpStream}, sync::{mpsc::{channel, Receiver, RecvTimeoutError}, Arc, Mutex}, time::{Duration, Instant}};

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum Role { User, Assistant }

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Turn { pub role: Role, pub text: String, pub image: Option<Vec<u8>> }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format { OpenAI, Anthropic }

#[derive(Clone, Debug, PartialEq)]
pub struct Chat { pub format: Format, pub model: String, pub effort: String, pub system: String, pub turns: Vec<Turn>, pub stream: bool }

fn unb64(s: &str) -> Option<Vec<u8>> { base64::engine::general_purpose::STANDARD.decode(s.trim()).ok() }

/// Text and the first picture of one message, in either API's shape.
fn content(c: &Value) -> (String, Option<Vec<u8>>) {
    if let Some(s) = c.as_str() { return (s.into(), None) }
    let (mut text, mut image) = (vec![], None);
    for p in c.as_array().into_iter().flatten() {
        match p["type"].as_str().unwrap_or("") {
            "text" | "input_text" => text.push(p["text"].as_str().unwrap_or_default().to_string()),
            "image_url" => if image.is_none() { image = p["image_url"]["url"].as_str().or(p["image_url"].as_str()).and_then(|u| u.split_once("base64,")).and_then(|(_, d)| unb64(d)) },
            "image" => if image.is_none() && p["source"]["type"] == "base64" { image = p["source"]["data"].as_str().and_then(unb64) },
            _ => {}
        }
    }
    (text.join("\n"), image)
}

pub fn parse(format: Format, v: &Value) -> Result<Chat, String> {
    let mut system = vec![];
    if format == Format::Anthropic { let (t, _) = content(&v["system"]); if !t.is_empty() { system.push(t) } }
    let mut turns = vec![];
    for m in v["messages"].as_array().ok_or("messages is missing")? {
        let (text, image) = content(&m["content"]);
        match m["role"].as_str().unwrap_or("") {
            "system" | "developer" => system.push(text),
            "user" => turns.push(Turn { role: Role::User, text, image }),
            "assistant" => turns.push(Turn { role: Role::Assistant, text, image: None }),
            r => return Err(format!("unsupported role {r}")),
        }
    }
    if turns.last().is_none_or(|t| t.role != Role::User) { return Err("the last message must be from the user".into()) }
    let effort = v["reasoning_effort"].as_str().or(v["reasoning"]["effort"].as_str()).unwrap_or("low").to_string();
    Ok(Chat { format, model: v["model"].as_str().unwrap_or("claude-sonnet-5-5").into(), effort, system: system.join("\n\n"), turns, stream: v["stream"].as_bool().unwrap_or(false) })
}

/// Names a chat history: the instructions, the model and every turn, pictures included.
pub fn fingerprint(model: &str, effort: &str, system: &str, turns: &[Turn]) -> u64 {
    let mut h = DefaultHasher::new();
    (model, effort, system).hash(&mut h);
    turns.hash(&mut h);
    h.finish()
}

fn kind(model: &str, effort: &str) -> Kind {
    if model.starts_with("claude") { Kind::Claude { model: model.into(), effort: effort.into() } } else { Kind::Codex { model: model.into(), effort: effort.into(), ssh: None, tier: None } }
}

/// What a chat that arrives with history the proxy never saw is told, since that history cannot be put into a new conversation as real turns.
pub fn preface(turns: &[Turn]) -> String {
    let mut s = String::from("Earlier in this conversation (pictures not repeated):\n");
    for t in turns { s += &format!("{}: {}\n", if t.role == Role::User { "User" } else { "You" }, t.text.trim_end()) }
    s
}

/// A warm conversation. `asked` names the history up to the message it last answered, and `said` is its whole answer.
struct Conv { asked: u64, said: String, s: Box<dyn Session>, rx: Receiver<Out>, used: Instant }

/// Whether the answer a client sends back is the one the conversation gave. A reply that was stopped comes back cut short,
/// at wherever the client stopped reading, and an empty one may come back as a placeholder (Anthropic's API refuses
/// empty assistant messages, so the SDK writes "(stopped)").
pub fn same_answer(recorded: &str, sent: &str) -> bool { recorded == sent || recorded.starts_with(sent) || sent == "(stopped)" && !recorded.starts_with("(stopped)") }

#[derive(Default)]
pub struct Pool { convs: Mutex<Vec<Conv>>, pub opened: std::sync::atomic::AtomicU64 }

/// The parts of a reply, as they come.
pub enum Piece { Text(String), End { normal: bool, usage: Usage }, Failed(String) }

impl Pool {
    /// Closes conversations nobody has used for 15 minutes.
    pub fn sweep(&self) { self.convs.lock().unwrap().retain(|x| x.used.elapsed() < Duration::from_secs(900)) }
    /// Answers one chat. `out` gets the reply as it streams; it returns false once nobody is reading, and the reply is then stopped.
    pub fn answer(&self, c: &Chat, open: &dyn Fn(&Kind, &str, backend::Sink) -> Result<Box<dyn Session>, String>, out: &mut dyn FnMut(Piece) -> bool) {
        let n = c.turns.len();
        // The chat so far must be: what this conversation was asked, then its answer (perhaps cut short), then one new message.
        let found = (n >= 3 && c.turns[n - 2].role == Role::Assistant).then(|| {
            let asked = fingerprint(&c.model, &c.effort, &c.system, &c.turns[..n - 2]);
            let sent = &c.turns[n - 2].text;
            let mut g = self.convs.lock().unwrap();
            g.retain(|x| x.used.elapsed() < Duration::from_secs(900));
            g.iter().position(|x| x.asked == asked && same_answer(&x.said, sent)).map(|i| g.swap_remove(i))
        }).flatten();
        let (mut conv, fresh) = match found {
            Some(x) => (x, false),
            None => {
                let (tx, rx) = channel();
                let tx = Mutex::new(tx);
                match open(&kind(&c.model, &c.effort), &c.system, Box::new(move |o| { let _ = tx.lock().unwrap().send(o); })) {
                    Ok(s) => { self.opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst); (Conv { asked: 0, said: String::new(), s, rx, used: Instant::now() }, true) }
                    Err(e) => { out(Piece::Failed(e)); return }
                }
            }
        };
        let last = &c.turns[n - 1];
        let text = if fresh && n > 1 { format!("{}\n{}", preface(&c.turns[..n - 1]), last.text) } else { last.text.clone() };
        conv.s.send(last.image.as_deref(), &text);
        let (mut said, mut reading) = (String::new(), true);
        loop {
            match conv.rx.recv_timeout(Duration::from_secs(600)) {
                Ok(Out::Delta(t)) => { said += &t; if reading && !out(Piece::Text(t)) { reading = false; conv.s.interrupt() } }
                Ok(Out::End { normal, usage }) => {
                    if reading { out(Piece::End { normal, usage }); }
                    conv.asked = fingerprint(&c.model, &c.effort, &c.system, &c.turns); conv.said = said; conv.used = Instant::now();
                    let mut g = self.convs.lock().unwrap(); g.push(conv); if g.len() > 8 { g.sort_by_key(|x| std::cmp::Reverse(x.used)); g.truncate(8) }
                    return
                }
                Ok(Out::Dead(e)) => { if reading { out(Piece::Failed(e)); } return }
                Err(RecvTimeoutError::Timeout) => { if reading { out(Piece::Failed("no reply for ten minutes".into())); } return }
                Err(RecvTimeoutError::Disconnected) => { if reading { out(Piece::Failed("the model process ended".into())); } return }
            }
        }
    }
}

// ---- The wire formats ----

pub fn sse_openai(model: &str, p: &Piece) -> String {
    let chunk = |delta: Value, finish: Value, usage: Value| { let mut v = json!({"id": "chatcmpl-noground", "object": "chat.completion.chunk", "model": model, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}); if !usage.is_null() { v["usage"] = usage } format!("data: {v}\n\n") };
    match p {
        Piece::Text(t) => chunk(json!({"content": t}), Value::Null, Value::Null),
        Piece::End { normal, usage } => chunk(json!({}), json!(if *normal { "stop" } else { "length" }), json!({"prompt_tokens": usage.input + usage.cached, "completion_tokens": usage.output, "total_tokens": usage.input + usage.cached + usage.output, "prompt_tokens_details": {"cached_tokens": usage.cached}})) + "data: [DONE]\n\n",
        Piece::Failed(e) => format!("data: {}\n\n", json!({"error": {"message": e, "type": "server_error"}})),
    }
}

pub fn sse_anthropic(model: &str, first: bool, p: &Piece) -> String {
    let ev = |name: &str, v: Value| format!("event: {name}\ndata: {v}\n\n");
    let mut s = String::new();
    if first {
        s += &ev("message_start", json!({"type": "message_start", "message": {"id": "msg_noground", "type": "message", "role": "assistant", "model": model, "content": [], "stop_reason": null, "usage": {"input_tokens": 0, "output_tokens": 0}}}));
        s += &ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}));
    }
    match p {
        Piece::Text(t) => s += &ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}})),
        Piece::End { normal, usage } => {
            s += &ev("content_block_stop", json!({"type": "content_block_stop", "index": 0}));
            s += &ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": if *normal { "end_turn" } else { "max_tokens" }}, "usage": {"input_tokens": usage.input, "cache_read_input_tokens": usage.cached, "cache_creation_input_tokens": 0, "output_tokens": usage.output}}));
            s += &ev("message_stop", json!({"type": "message_stop"}));
        }
        Piece::Failed(e) => s += &ev("error", json!({"type": "error", "error": {"type": "api_error", "message": e}})),
    }
    s
}

/// The whole reply as one JSON body, for a request that did not ask to stream.
pub fn whole(c: &Chat, text: &str, end: Option<(bool, &Usage)>) -> Value {
    let (normal, u) = end.map_or((true, Usage::default()), |(n, u)| (n, u.clone()));
    match c.format {
        Format::OpenAI => json!({"id": "chatcmpl-noground", "object": "chat.completion", "model": c.model, "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": if normal { "stop" } else { "length" }}],
            "usage": {"prompt_tokens": u.input + u.cached, "completion_tokens": u.output, "total_tokens": u.input + u.cached + u.output, "prompt_tokens_details": {"cached_tokens": u.cached}}}),
        Format::Anthropic => json!({"id": "msg_noground", "type": "message", "role": "assistant", "model": c.model, "content": [{"type": "text", "text": text}], "stop_reason": if normal { "end_turn" } else { "max_tokens" },
            "usage": {"input_tokens": u.input, "cache_read_input_tokens": u.cached, "cache_creation_input_tokens": 0, "output_tokens": u.output}}),
    }
}

// ---- HTTP ----

fn respond(w: &mut TcpStream, code: u16, body: &Value) {
    let b = body.to_string();
    let _ = write!(w, "HTTP/1.1 {code} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", if code == 200 { "OK" } else { "Error" }, b.len());
}
fn chunk(w: &mut TcpStream, s: &str) -> bool { write!(w, "{:x}\r\n{s}\r\n", s.len()).and_then(|_| w.flush()).is_ok() }

fn handle(mut w: TcpStream, pool: &Pool) -> std::io::Result<()> {
    let mut r = BufReader::new(w.try_clone()?);
    let mut line = String::new(); r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let mut len = 0usize;
    loop { let mut h = String::new(); r.read_line(&mut h)?; let h = h.trim_end(); if h.is_empty() { break } if let Some((k, v)) = h.split_once(':') { if k.eq_ignore_ascii_case("content-length") { len = v.trim().parse().unwrap_or(0) } } }
    let mut body = vec![0; len]; r.read_exact(&mut body)?;
    let path = path.split('?').next().unwrap_or("").trim_end_matches('/');
    let format = match (method.as_str(), path) {
        ("GET", "/v1/models") => { respond(&mut w, 200, &json!({"object": "list", "data": [{"id": "claude-sonnet-5-5", "object": "model"}, {"id": "gpt-6.1-terra", "object": "model"}]})); return Ok(()) }
        ("POST", "/v1/chat/completions") => Format::OpenAI,
        ("POST", "/v1/messages") => Format::Anthropic,
        _ => { respond(&mut w, 404, &json!({"error": {"message": format!("no route for {method} {path}")}})); return Ok(()) }
    };
    let chat = match serde_json::from_slice(&body).map_err(|e| e.to_string()).and_then(|v| parse(format, &v)) { Ok(c) => c, Err(e) => { respond(&mut w, 400, &json!({"error": {"message": e, "type": "invalid_request_error"}})); return Ok(()) } };
    if chat.stream {
        write!(w, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")?;
        let mut first = true;
        pool.answer(&chat, &backend::open, &mut |p| { let s = match chat.format { Format::OpenAI => sse_openai(&chat.model, &p), Format::Anthropic => sse_anthropic(&chat.model, std::mem::take(&mut first), &p) }; chunk(&mut w, &s) });
        let _ = chunk(&mut w, "");
    } else {
        let (mut text, mut end, mut failed) = (String::new(), None, None);
        pool.answer(&chat, &backend::open, &mut |p| { match p { Piece::Text(t) => text += &t, Piece::End { normal, usage } => end = Some((normal, usage)), Piece::Failed(e) => failed = Some(e) } true });
        match failed { Some(e) => respond(&mut w, 502, &json!({"error": {"message": e, "type": "server_error"}})), None => respond(&mut w, 200, &whole(&chat, &text, end.as_ref().map(|(n, u)| (*n, u)))) }
    }
    Ok(())
}

/// Serves until the process ends. Only addresses on this computer are allowed.
pub fn serve(addr: &str) -> Result<(), String> {
    let host = addr.rsplit_once(':').map_or(addr, |(h, _)| h).trim_matches(['[', ']']);
    if !(host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())) { return Err(format!("{addr}: the proxy only listens on this computer (127.0.0.1)")) }
    let l = TcpListener::bind(addr).map_err(|e| format!("{addr}: {e}"))?;
    eprintln!("noground proxy on http://{addr}/v1 (OpenAI: /v1/chat/completions, Anthropic: /v1/messages). Models named claude-* use Claude Code; others use Codex.");
    let pool = Arc::new(Pool::default());
    // Idle conversations are closed after 15 minutes even when no request comes, so their model processes do not pile up.
    { let p = pool.clone(); std::thread::spawn(move || loop { std::thread::sleep(Duration::from_secs(60)); p.sweep() }); }
    for s in l.incoming().flatten() { let p = pool.clone(); std::thread::spawn(move || { let _ = handle(s, &p); }); }
    Ok(())
}
