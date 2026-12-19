//! Linux with X11, including virtual screens (Xvfb). Capture through shared memory, input through XTest.

use crate::{actuator::Raw, engine::{Hub, Platform}, grammar::Chord, safety::Target, vision::Pt};
use serde_json::Value;
use std::{collections::HashMap, io::Write, sync::{Arc, Mutex}, time::{Duration, Instant}};
use x11rb::{connection::Connection, protocol::{shm::ConnectionExt as _, xinput::{self, ConnectionExt as _}, xproto::*, xtest::ConnectionExt as _, Event as XEvent}, rust_connection::RustConnection, wrapper::ConnectionExt as _};

type R<T> = Result<T, Box<dyn std::error::Error>>;
pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;
pub struct X11 { c: RustConnection, root: Window, keys: Mutex<Keys>, last: Arc<Mutex<(Pt, Instant)>>, out: Option<Mutex<std::fs::File>>, emit: Option<Emit> }
struct Keys { map: HashMap<u32, (u8, bool)>, spare: Vec<u8>, next: usize, per: u8 }

const SHIFT: u32 = 0xffe1;
fn named(k: &str) -> Option<u32> {
    Some(match k { "enter" => 0xff0d, "tab" => 0xff09, "esc" => 0xff1b, "space" => 0x20, "backspace" => 0xff08, "delete" => 0xffff, "up" => 0xff52, "down" => 0xff54, "left" => 0xff51, "right" => 0xff53,
        "home" => 0xff50, "end" => 0xff57, "pgup" => 0xff55, "pgdn" => 0xff56, "plus" => 0x2b, "star" => 0x2a,
        k if k.len() > 1 && k.starts_with('f') => 0xffbd + k[1..].parse::<u32>().ok()?, k => k.chars().next()? as u32 })
}
fn sym(c: char) -> u32 { let u = c as u32; if (0x20..0x7f).contains(&u) || (0xa0..0x100).contains(&u) { u } else { 0x0100_0000 | u } }

impl X11 {
    pub fn start(hub: Arc<Hub>, show: Option<&str>) -> Result<Arc<X11>, String> { Self::start_with(hub, show, None) }
    /// `emit` gets everything there is to show, instead of the terminal: for a program that drives noground (see relay.rs).
    pub fn start_with(hub: Arc<Hub>, show: Option<&str>, emit: Option<Emit>) -> Result<Arc<X11>, String> { Self::open(hub, show, emit).map_err(|e| format!("could not use this X11 display: {e}")) }
    fn open(hub: Arc<Hub>, show: Option<&str>, emit: Option<Emit>) -> R<Arc<X11>> {
        let (c, n) = x11rb::connect(None)?;
        let (root, w, h) = { let s = &c.setup().roots[n]; (s.root, s.width_in_pixels, s.height_in_pixels) };
        let (lo, hi) = (c.setup().min_keycode, c.setup().max_keycode);
        let m = c.get_keyboard_mapping(lo, hi - lo + 1)?.reply()?;
        let per = m.keysyms_per_keycode as usize;
        let mut k = Keys { map: HashMap::new(), spare: vec![], next: 0, per: per as u8 };
        for (i, s) in m.keysyms.chunks(per).enumerate() {
            let code = lo + i as u8;
            if s.iter().all(|x| *x == 0) { k.spare.push(code); continue }
            k.map.entry(s[0]).or_insert((code, false));
            if per > 1 { k.map.entry(s[1]).or_insert((code, true)); }
        }
        let last = Arc::new(Mutex::new((Pt { x: -1.0, y: -1.0 }, Instant::now())));
        let (h2, l2) = (hub.clone(), last.clone());
        std::thread::spawn(move || if let Err(e) = capture(h2, l2, w, h) { eprintln!("capture stopped: {e}") });
        std::thread::spawn(move || if let Err(e) = watch(hub) { eprintln!("cannot see your keyboard, so Escape twice will not work: {e}") });
        let out = show.map(std::fs::File::create).transpose()?.map(Mutex::new);
        Ok(Arc::new(X11 { c, root, keys: Mutex::new(k), last, out, emit }))
    }
    fn fake(&self, kind: u8, detail: u8, x: f64, y: f64) -> R<()> { self.c.xtest_fake_input(kind, detail, 0, self.root, x as i16, y as i16, 0)?; self.c.flush()?; Ok(()) }
    /// The key for a symbol. Characters the keyboard lacks are put on an unused key first.
    fn key(&self, s: u32) -> R<(u8, bool)> {
        let mut k = self.keys.lock().unwrap();
        if let Some(v) = k.map.get(&s) { return Ok(*v) }
        if k.spare.is_empty() { return Err("no free key for this character".into()) }
        let code = k.spare[k.next % k.spare.len()]; k.next += 1;
        k.map.retain(|_, v| v.0 != code);
        self.c.change_keyboard_mapping(1, code, k.per, &vec![s; k.per as usize])?; self.c.sync()?;
        std::thread::sleep(Duration::from_millis(12)); // programs need a moment to notice the new key
        k.map.insert(s, (code, false));
        Ok((code, false))
    }
    fn press(&self, s: u32, down: bool) -> R<()> {
        let (code, shift) = self.key(s)?; let (sh, _) = self.key(SHIFT)?;
        if down { if shift { self.fake(KEY_PRESS_EVENT, sh, 0.0, 0.0)? } self.fake(KEY_PRESS_EVENT, code, 0.0, 0.0) } else { self.fake(KEY_RELEASE_EVENT, code, 0.0, 0.0)?; if shift { self.fake(KEY_RELEASE_EVENT, sh, 0.0, 0.0)? } Ok(()) }
    }
    fn chord(&self, k: &Chord, down: bool) -> R<()> {
        let mut mods: Vec<u32> = [(k.cmd, 0xffeb), (k.ctrl, 0xffe3), (k.alt, 0xffe9), (k.shift, SHIFT)].into_iter().filter(|m| m.0).map(|m| m.1).collect();
        let s = named(&k.key).ok_or("unknown key")?;
        if down { for m in mods { self.press(m, true)? } self.press(s, true) } else { self.press(s, false)?; mods.reverse(); for m in mods { self.press(m, false)? } Ok(()) }
    }
    fn do_post(&self, e: &Raw) -> R<()> {
        let mv = |p: &Pt| -> R<()> { *self.last.lock().unwrap() = (*p, Instant::now()); self.fake(MOTION_NOTIFY_EVENT, 0, p.x, p.y) };
        let b = |b: u8| if b == 0 { 1 } else { 3 };
        match e {
            Raw::Move(p, _) => mv(p),
            Raw::Down(p, n, _) => { mv(p)?; self.fake(BUTTON_PRESS_EVENT, b(*n), 0.0, 0.0) }
            Raw::Up(p, n, _) => { mv(p)?; self.fake(BUTTON_RELEASE_EVENT, b(*n), 0.0, 0.0) }
            Raw::Scroll(_, dy, dx) => { for n in [(*dy < 0, 4), (*dy > 0, 5), (*dx < 0, 6), (*dx > 0, 7)].into_iter().filter(|n| n.0).map(|n| n.1) { self.fake(BUTTON_PRESS_EVENT, n, 0.0, 0.0)?; self.fake(BUTTON_RELEASE_EVENT, n, 0.0, 0.0)? } Ok(()) }
            Raw::Key { chord, down } => self.chord(chord, *down),
            Raw::Text(t) => { for ch in t.chars() { self.press(sym(ch), true)?; self.press(sym(ch), false)?; std::thread::sleep(Duration::from_millis(1)) } Ok(()) }
            Raw::Front(n) => { std::process::Command::new("wmctrl").args(["-a", n]).status().map_err(|e| format!("wmctrl: {e}"))?; Ok(()) }
            Raw::Sleep(_) => Ok(()),
        }
    }
    fn class(&self, mut w: Window) -> R<String> {
        loop { // the class is on the program's top window, which may be a few levels up
            let p = self.c.get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?.reply()?;
            if let Some(s) = p.value.split(|b| *b == 0).filter(|s| !s.is_empty()).nth(1) { return Ok(String::from_utf8_lossy(s).into()) }
            let t = self.c.query_tree(w)?.reply()?;
            if t.parent == 0 || t.parent == self.root { return Ok(String::new()) }
            w = t.parent;
        }
    }
    fn under(&self, at: Option<Pt>) -> R<String> {
        let Some(p) = at else { return self.class(self.c.get_input_focus()?.reply()?.focus) };
        let mut w = self.root;
        loop { let t = self.c.translate_coordinates(self.root, w, p.x as i16, p.y as i16)?.reply()?; if t.child == 0 || t.child == w { break } w = t.child }
        if w == self.root { return Ok("desktop".into()) }
        self.class(w)
    }
}
impl Platform for X11 {
    fn scale(&self) -> f64 { 1.0 }
    fn post(&self, e: &Raw) { if let Err(x) = self.do_post(e) { eprintln!("input failed: {x}") } }
    fn probe(&self, at: Option<Pt>) -> Target { Target { app: self.under(at).unwrap_or_default(), ..Default::default() } }
    fn pointer(&self) -> Option<Pt> { self.c.query_pointer(self.root).ok()?.reply().ok().map(|p| Pt { x: p.root_x as f64, y: p.root_y as f64 }) }
    fn show(&self, v: Value) {
        if let Some(e) = &self.emit { return e(v) }
        for k in ["caption", "ask", "done", "label"] { if let (Some(t), true) = (v[k].as_str(), k != "label" || v["confirm"].is_u64()) { println!("{}", if k == "label" { format!("OK to {t}? Type: yes {0}  or  no {0}", v["confirm"]) } else { t.into() }) } }
        if let Some(t) = v["speak"].as_str() { let c = std::env::var("NOGROUND_VOICE_COMMAND").unwrap_or("spd-say --wait --pipe-mode".into()); let t = t.to_string();
            std::thread::spawn(move || { if let Ok(mut p) = std::process::Command::new("/bin/sh").args(["-c", &c]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() { let _ = p.stdin.take().map(|mut i| i.write_all(t.as_bytes())); let _ = p.wait(); } }); }
        if let Some(f) = &self.out { let _ = writeln!(f.lock().unwrap(), "{}", serde_json::json!({"t": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64), "v": v})); }
    }
}

/// Reads the screen up to 120 times a second and passes it on only when something changed.
fn capture(hub: Arc<Hub>, last: Arc<Mutex<(Pt, Instant)>>, w: u16, h: u16) -> R<()> {
    let (c, n) = x11rb::connect(None)?;
    let root = c.setup().roots[n].root;
    let len = w as usize * h as usize * 4;
    extern "C" { fn shmget(k: i32, n: usize, f: i32) -> i32; fn shmat(i: i32, a: *const u8, f: i32) -> *const u8; fn shmctl(i: i32, c: i32, b: *mut u8) -> i32; }
    // SAFETY: standard System V shared memory; marked for removal at once so it disappears with the process.
    let (id, mem) = unsafe { let id = shmget(0, len, 0o1600); if id < 0 { return Err("no shared memory".into()) } (id, shmat(id, std::ptr::null(), 0)) };
    if mem as isize == -1 { return Err("no shared memory".into()) }
    let seg = c.generate_id()?;
    c.shm_attach(seg, id as u32, false)?.check()?;
    unsafe { shmctl(id, 0, std::ptr::null_mut()) };
    let (mut prev, mut seen) = (Vec::new(), None::<Pt>);
    loop {
        let t = Instant::now();
        c.shm_get_image(root, 0, 0, w, h, !0, ImageFormat::Z_PIXMAP.into(), seg, 0)?.reply()?;
        let now = unsafe { std::slice::from_raw_parts(mem, len) };
        if now != prev.as_slice() { prev = now.to_vec(); hub.on_frame(w as usize, h as usize, prev.clone()) }
        // If the pointer is not where we last put it, and it keeps moving, the user moved it.
        let p = c.query_pointer(root)?.reply()?; let p = Pt { x: p.root_x as f64, y: p.root_y as f64 };
        let (ours, at) = *last.lock().unwrap();
        if at.elapsed() > Duration::from_millis(80) && seen.is_some_and(|s| (s.x - p.x).hypot(s.y - p.y) > 12.0) && (ours.x - p.x).hypot(ours.y - p.y) > 12.0 { hub.user_input() }
        seen = Some(p);
        std::thread::sleep(Duration::from_micros(8300).saturating_sub(t.elapsed()));
    }
}

/// Watches real keyboards and mice, not our own XTest devices. Escape twice stops everything.
fn watch(hub: Arc<Hub>) -> R<()> {
    let (c, n) = x11rb::connect(None)?;
    let root = c.setup().roots[n].root;
    c.xinput_xi_query_version(2, 2)?.reply()?;
    let ours: Vec<u16> = c.xinput_xi_query_device(xinput::Device::ALL)?.reply()?.infos.iter().filter(|d| String::from_utf8_lossy(&d.name).contains("XTEST")).map(|d| d.deviceid).collect();
    let mask = xinput::XIEventMask::RAW_KEY_PRESS | xinput::XIEventMask::RAW_BUTTON_PRESS;
    c.xinput_xi_select_events(root, &[xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask: vec![mask] }])?.check()?;
    let mut esc = None::<Instant>;
    loop {
        let (src, key) = match c.wait_for_event()? { XEvent::XinputRawKeyPress(e) => (e.sourceid, Some(e.detail)), XEvent::XinputRawButtonPress(e) => (e.sourceid, None), _ => continue };
        if ours.contains(&src) { continue }
        if key == Some(9) { if esc.is_some_and(|t| t.elapsed() < Duration::from_millis(400)) { hub.stop(); esc = None; continue } esc = Some(Instant::now()) }
        hub.user_input();
    }
}
