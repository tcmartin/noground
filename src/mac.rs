//! macOS: a thin bridge to mac/host.swift, which owns capture, input, accessibility, the overlay and speech.

use crate::{actuator::Raw, engine::{Hub, Platform}, safety::Target, sched::Event, vision::Pt};
use serde_json::Value;
use std::{ffi::{c_char, CStr, CString}, sync::{Arc, OnceLock}};

extern "C" {
    fn ng_start(record: *const c_char, steer: bool, frame: extern "C" fn(*const u8, i32, i32, i32, *const f64, i32, i32), user: extern "C" fn(i32), text: extern "C" fn(*const c_char));
    fn ng_loop();
    fn ng_quit();
    fn ng_scale() -> f64;
    fn ng_mouse(kind: i32, x: f64, y: f64, button: i32, clicks: i32);
    fn ng_scroll(x: f64, y: f64, dy: i32, dx: i32);
    fn ng_key(name: *const c_char, down: bool, flags: i32);
    fn ng_text(s: *const c_char);
    fn ng_front(name: *const c_char) -> bool;
    fn ng_probe(x: f64, y: f64, focus: bool, out: *mut c_char, len: i32);
    fn ng_pointer(x: *mut f64, y: *mut f64);
    fn ng_show(json: *const c_char);
    fn ng_fake_user(kind: i32);
    fn ng_hands_free();
    fn ng_camera(frame: extern "C" fn(*const u8, i32, i32, i32));
    fn ng_microphone(pcm: extern "C" fn(*const u8, i32));
    fn ng_read(p: *const u8, w: i32, h: i32, out: *mut c_char, len: i32);
}
static MIC: OnceLock<Arc<std::sync::Mutex<Option<std::process::ChildStdin>>>> = OnceLock::new();
extern "C" fn pcm(p: *const u8, n: i32) {
    // SAFETY: the host passes `n` bytes that stay valid for this call.
    let b = unsafe { std::slice::from_raw_parts(p, n as usize) };
    if let Some(m) = MIC.get() { if let Some(w) = &mut *m.lock().unwrap() { let _ = std::io::Write::write_all(w, b); } }
}
static HUB: OnceLock<Arc<Hub>> = OnceLock::new();
fn c(s: &str) -> CString { CString::new(s.replace('\0', "")).unwrap() }

/// Points added around each password field before it is blacked out, in case it moved since it was measured.
const SECRET_PAD: f64 = 4.0;
/// A screen frame from the host. `secret` holds `n` password fields as x, y, width and height in screen points.
/// `hold` is set when a password field has focus but could not be measured, or the app did not answer in time.
extern "C" fn frame(p: *const u8, w: i32, h: i32, stride: i32, secret: *const f64, n: i32, hold: i32) {
    let Some(hub) = HUB.get() else { return };
    let (w, h, stride) = (w as usize, h as usize, stride as usize);
    // SAFETY: the host passes `n` rectangles of four numbers that stay valid for this call.
    let pts = if n > 0 && !secret.is_null() { unsafe { std::slice::from_raw_parts(secret, n as usize * 4) } } else { &[] };
    // Numbers that make no sense are treated like a field that could not be measured.
    if hold != 0 || pts.iter().any(|v| !v.is_finite()) {
        let password = hold != 2;
        if hub.hold_screen(password) {
            let say = if password { "Paused: a password field is on screen" } else { "Paused: the app in front is not answering, so password fields cannot be checked" };
            unsafe { ng_show(c(&serde_json::json!({ "caption": say }).to_string()).as_ptr()) }
        }
        return
    }
    let scale = unsafe { ng_scale() };
    let rects: Vec<_> = pts.chunks_exact(4).filter_map(|r| crate::vision::points_to_pixels([r[0], r[1], r[2], r[3]], scale, SECRET_PAD, w, h)).collect();
    // SAFETY: the host keeps the buffer locked for the length of this call and it holds `h` rows of `stride` bytes.
    let src = unsafe { std::slice::from_raw_parts(p, stride * h) };
    let px = if stride == w * 4 { src.to_vec() } else { src.chunks_exact(stride).flat_map(|r| &r[..w * 4]).copied().collect() };
    hub.on_screen(w, h, px, &rects)
}
extern "C" fn camera(p: *const u8, w: i32, h: i32, stride: i32) {
    let (w, h, stride) = (w as usize, h as usize, stride as usize);
    // SAFETY: as for `frame`.
    let src = unsafe { std::slice::from_raw_parts(p, stride * h) };
    if let Some(hub) = HUB.get() { hub.on_camera(w, h, src.chunks_exact(stride).flat_map(|r| &r[..w * 4]).copied().collect()) }
}
/// 0 is the user's own mouse or keys; anything else stops, and says which way it came.
extern "C" fn user(kind: i32) {
    let Some(h) = HUB.get() else { return };
    match kind { 0 => h.user_input(), 1 => h.stop("Escape pressed twice"), 2 => h.stop("menu: Stop now"), 3 => h.stop("screen capture stopped"), 4 => h.stop("typed stop"), 5 => h.stop("menu: Quit"), 6 => h.stop("heard stop"), k => h.stop(&format!("host code {k}")) }
}
extern "C" fn text(s: *const c_char) {
    let (Some(h), s) = (HUB.get(), unsafe { CStr::from_ptr(s) }.to_string_lossy()) else { return };
    let (kind, rest) = s.split_once(' ').unwrap_or((&s, ""));
    match kind {
        "yes" => h.send(Event::Yes(rest.parse().unwrap_or(0))),
        "no" => h.send(Event::No(rest.parse().unwrap_or(0))),
        "resume" => h.send(Event::Resume),
        "spoke" => { let n = h.now(); h.deaf_until.store(n + 350, std::sync::atomic::Ordering::SeqCst) }
        "draft" => h.send(Event::Draft(rest.into())),
        "commit" => h.send(Event::Commit),
        "steer" => h.send(Event::Steer(rest.into())),
        "task" => h.send(Event::Task(rest.into())),
        _ => {}
    }
}

pub struct Mac;
impl Mac {
    pub fn start(hub: Arc<Hub>, record: Option<&str>) -> Arc<Mac> { let _ = HUB.set(hub); unsafe { ng_start(c(record.unwrap_or("")).as_ptr(), true, frame, user, text) }; Arc::new(Mac) }
    /// Shows the camera to the model. macOS asks for permission the first time.
    pub fn camera() { unsafe { ng_camera(camera) } }
    /// Sends 16 kHz mono sound from the microphone to a speech engine.
    pub fn microphone(to: Arc<std::sync::Mutex<Option<std::process::ChildStdin>>>) { let _ = MIC.set(to); unsafe { ng_microphone(pcm) } }
    /// Starts listening without a key held down.
    pub fn hands_free() { unsafe { ng_hands_free() } }
    /// For tests: "2500:0,4000:2" moves the mouse as the user after 2.5 s and presses Escape twice after 4 s.
    pub fn pretend_user(plan: String) { std::thread::spawn(move || { let t = std::time::Instant::now(); for (at, k) in plan.split(',').filter_map(|s| s.split_once(':')) {
        std::thread::sleep(std::time::Duration::from_millis(at.parse().unwrap_or(0)).saturating_sub(t.elapsed())); unsafe { ng_fake_user(k.parse().unwrap_or(0)) } } }); }
    /// Runs the window system's loop. Must be called on the main thread; returns after `quit`.
    pub fn main_loop() { unsafe { ng_loop() } }
    pub fn quit() { unsafe { ng_quit() } }
}
impl Platform for Mac {
    fn scale(&self) -> f64 { unsafe { ng_scale() } }
    fn post(&self, e: &Raw) { unsafe { match e {
        Raw::Move(p, drag) => ng_mouse(if *drag { 3 } else { 0 }, p.x, p.y, 0, 0),
        Raw::Down(p, b, n) => ng_mouse(1, p.x, p.y, *b as i32, *n as i32),
        Raw::Up(p, b, n) => ng_mouse(2, p.x, p.y, *b as i32, *n as i32),
        Raw::Scroll(p, dy, dx) => ng_scroll(p.x, p.y, *dy, *dx),
        Raw::Key { chord: k, down } => ng_key(c(&k.key).as_ptr(), *down, k.cmd as i32 | (k.ctrl as i32) << 1 | (k.alt as i32) << 2 | (k.shift as i32) << 3 | (k.fun as i32) << 4),
        Raw::Text(t) => ng_text(c(t).as_ptr()),
        Raw::Front(n) => if !ng_front(c(n).as_ptr()) { eprintln!("could not bring {n} to the front") },
        Raw::Sleep(_) => {}
    } } }
    fn probe(&self, at: Option<Pt>) -> Target {
        let mut b = vec![0u8; 8192];
        let p = at.unwrap_or(Pt { x: 0.0, y: 0.0 });
        unsafe { ng_probe(p.x, p.y, at.is_none(), b.as_mut_ptr() as *mut c_char, b.len() as i32) };
        let v: Value = CStr::from_bytes_until_nul(&b).ok().and_then(|s| serde_json::from_slice(s.to_bytes()).ok()).unwrap_or_default();
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        Target { app: s("app"), role: s("role"), secure_field: v["secure"] == true, silent: v["silent"] != false, default_button: s("default"), labels: v["labels"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(Into::into)).collect()).unwrap_or_default() }
    }
    fn pointer(&self) -> Option<Pt> { let (mut x, mut y) = (0.0, 0.0); unsafe { ng_pointer(&mut x, &mut y) }; Some(Pt { x, y }) }
    fn can_read(&self) -> bool { true }
    fn read(&self, f: &crate::vision::Frame) -> Option<Vec<crate::text::Word>> {
        let mut b = vec![0u8; 1 << 20];
        unsafe { ng_read(f.px.as_ptr(), f.w as i32, f.h as i32, b.as_mut_ptr() as *mut c_char, b.len() as i32) };
        let v: Value = serde_json::from_slice(CStr::from_bytes_until_nul(&b).ok()?.to_bytes()).ok()?;
        Some(v.as_array()?.iter().filter_map(|w| Some(crate::text::Word { s: w[0].as_str()?.into(), x: w[1].as_f64()?, y: w[2].as_f64()?, w: w[3].as_f64()?, h: w[4].as_f64()?, line: w[5].as_u64()? as u32 })).collect())
    }
    fn show(&self, v: Value) { unsafe { ng_show(c(&v.to_string()).as_ptr()) } }
}
