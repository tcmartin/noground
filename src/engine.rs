//! Runs the scheduler for real: feeds it screen changes, model text and user input, and carries out its decisions.

use crate::{actuator::{self, Gate, Raw}, backend::{self, Kind, Out, Session, Usage}, grammar::{Action, P}, safety::{self, Policy, Target}, sched::{Act, Cfg, Effect, Event, State, Verdict}, vision::*};
use serde_json::{json, Value};
use std::{collections::HashMap, io::Write, sync::{atomic::Ordering::SeqCst, mpsc::{channel, Receiver, RecvTimeoutError, Sender}, Arc, Condvar, Mutex}, time::{Duration, Instant}};

/// What an operating system has to provide. Points are in screen points, not pixels.
pub trait Platform: Send + Sync {
    fn scale(&self) -> f64;
    fn post(&self, e: &Raw);
    /// What is under a point, or what has keyboard focus when there is no point.
    fn probe(&self, at: Option<Pt>) -> Target;
    fn pointer(&self) -> Option<Pt>;
    fn show(&self, what: Value);
    /// Reads the words on a picture of the screen. None where that is not available.
    fn read(&self, _f: &Frame) -> Option<Vec<crate::text::Word>> { None }
    fn can_read(&self) -> bool { false }
}

/// Milliseconds of camera pictures kept, and how far back the pictures shown to the model may reach.
const CAMERA_KEEP: u64 = 2500;

pub enum In { Ev(Event), Frame, Backend(usize, u64, Out), Found(u32, Result<Option<Pt>, String>), Quit }

/// The way in for everything that happens outside: new frames, the user, the models.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
pub struct Hub { pub ears_ready: AtomicBool, pub asking: AtomicU32, pub deaf_until: AtomicU64, pub said_stop: AtomicBool, pub stop_why: Mutex<Option<String>>, camera: Mutex<std::collections::VecDeque<Frame>>, pub tx: Sender<In>, pub gate: Gate, frame: Mutex<(Option<Frame>, u64)>, wake: Condvar, t0: Instant, pub frames: std::sync::atomic::AtomicU64, paused: AtomicU64, told: AtomicU64 }
impl Hub {
    pub fn new() -> (Arc<Hub>, Receiver<In>) { let (tx, rx) = channel(); (Arc::new(Hub { ears_ready: Default::default(), asking: Default::default(), deaf_until: Default::default(), said_stop: Default::default(), stop_why: Default::default(), camera: Default::default(), tx, gate: Gate::default(), frame: Mutex::new((None, 0)), wake: Condvar::new(), t0: Instant::now(), frames: Default::default(), paused: Default::default(), told: Default::default() }), rx) }
    pub fn now(&self) -> u64 { self.t0.elapsed().as_millis() as u64 }
    pub fn on_frame(&self, w: usize, h: usize, px: Vec<u8>) {
        let f = Frame { w, h, t: self.now(), px: Arc::new(px) };
        self.frames.fetch_add(1, SeqCst);
        let mut s = self.frame.lock().unwrap(); s.0 = Some(f); s.1 += 1; drop(s);
        self.wake.notify_all();
        let _ = self.tx.send(In::Frame);
    }
    /// A screen frame with password fields on it, at `secret` in pixels. They are filled black here, before the frame
    /// is kept, so no picture, motion strip or text reading made from it can show them.
    pub fn on_screen(&self, w: usize, h: usize, mut px: Vec<u8>, secret: &[Rect]) {
        self.paused.store(0, SeqCst); self.told.store(0, SeqCst);
        black_out(&mut px, w, secret);
        self.on_frame(w, h, px)
    }
    /// A screen frame that cannot be shown safely, because a password field may be on it and could not be measured.
    /// Nothing is kept, so the model goes on seeing the last safe frame. True when the user should be told: at once
    /// when a password field is known to have focus, after half a second when the app is only slow to answer (a
    /// moment's delay is common and not worth a caption), and again every three seconds while the pause lasts.
    pub fn hold_screen(&self, password: bool) -> bool {
        let now = self.now() + 1;
        let since = match self.paused.compare_exchange(0, now, SeqCst, SeqCst) { Ok(_) => now, Err(t) => t };
        let told = self.told.load(SeqCst);
        let tell = (password || now >= since + 500) && (told == 0 || now >= told + 3000);
        if tell { self.told.store(now, SeqCst) }
        tell
    }
    /// A new picture from the camera. Keeps the last two and a half seconds of them, at up to 15 a second.
    pub fn on_camera(&self, w: usize, h: usize, px: Vec<u8>) {
        let f = Frame { w, h, t: self.now(), px: Arc::new(px) };
        let mut c = self.camera.lock().unwrap();
        if c.back().is_some_and(|b| f.t < b.t + 60) { return }
        let t = f.t; c.push_back(f); while c.front().is_some_and(|a| a.t + CAMERA_KEEP < t) { c.pop_front(); }
    }
    pub fn latest(&self) -> Option<Frame> { self.frame.lock().unwrap().0.clone() }
    /// Called on the thread that sees the user's own input, so it takes effect before the scheduler even hears about it.
    pub fn user_input(&self) { self.gate.epoch.store(0, SeqCst); let _ = self.tx.send(In::Ev(Event::UserInput)); }
    /// `why` goes into the run log, so a run that stops on its own says what stopped it.
    pub fn stop(&self, why: &str) { *self.stop_why.lock().unwrap() = Some(why.into()); self.gate.halt.store(true, SeqCst); let _ = self.tx.send(In::Ev(Event::Stop)); }
    pub fn send(&self, e: Event) { let _ = self.tx.send(In::Ev(e)); }
    fn next_frame(&self, seen: u64, wait: Duration) -> Option<(Frame, u64)> {
        let g = self.frame.lock().unwrap();
        let (g, _) = self.wake.wait_timeout_while(g, wait, |s| s.1 == seen).unwrap();
        (g.1 != seen).then(|| (g.0.clone().unwrap(), g.1))
    }
}

pub struct Opts { pub kind: Kind, pub policy: Policy, pub cfg: Cfg, pub max_turns: u32, pub hold_ms: u64, pub log: Option<std::fs::File>, pub once: bool, pub video: bool, pub ahead: bool, pub speak: bool, pub compact: bool }

#[derive(Clone, Debug, Default)]
pub struct Stats { pub turns: u32, pub usage: Usage, pub model: i32, pub batch: i32, pub reflex: u32, pub clicks: u32, pub first_token_ms: Vec<u64>, pub finished: Option<String> }

struct Slot { s: Option<Box<dyn Session>>, gen: u64, warm: u8 }
struct Rules { stop: Arc<std::sync::atomic::AtomicBool>, list: Arc<Mutex<Vec<Armed>>>, busy: Arc<(Mutex<bool>, Condvar)>, took: Arc<AtomicBool> }
struct Armed { id: u32, once: bool, trig: Trigger, due: Option<Instant> }
struct Reflex { stop: Arc<std::sync::atomic::AtomicBool>, busy: Arc<(Mutex<bool>, Condvar)> }

pub struct Engine {
    hub: Arc<Hub>, rx: Receiver<In>, os: Arc<dyn Platform>, o: Opts, state: State, slots: Arc<Mutex<[Slot; 2]>>, act_tx: Sender<(Act, Vec<Raw>)>,
    map: Map, guard: Option<Guard>, look: Option<Pt>, last: Option<Pt>, signalled: Option<Frame>, checks: Vec<Act>, until: Option<(P, Frame, Map)>,
    reflex: Option<Reflex>, rules: Option<Rules>, rule_at: HashMap<u32, (Vec<Pt>, Rect)>, sizes: HashMap<u32, u32>, sent: Instant, first: bool, pub stats: Stats, system: String, recent: std::collections::VecDeque<Instant>, opening: bool, thumbs: std::collections::VecDeque<Thumb>, moved: HashMap<u32, Pt>, done_at: u64, waiting: Option<Act>, before: Option<Frame>, small: u32, due: u64, held: Vec<(Act, u64)>, seen_at: Option<u64>, deaths: u32, watch: crate::watch::Watch, eye: crate::watch::Burst, eye_t: u64, span: Option<(f64, f64)>, watched: u64, news_at: Option<Pt>, page: Option<Vec<crate::text::Word>>, pattern_says: Vec<String>, stirred: u64, tries: u32, acted_since: bool, typed: bool, entered: bool, talked: Option<usize>,
}

/// Small local models get a shorter set of instructions, and points in thousandths.
/// Measured on Qwen 4: aim within 1 pixel in thousandths, off by about 160 when asked for pixels.
pub fn prompt(kind: &Kind) -> String {
    let rules = if matches!(kind, Kind::Local { .. }) { include_str!("prompt_local.txt") } else { include_str!("prompt.txt") };
    if cfg!(target_os = "macos") { return rules.into() }
    rules.split_inclusive('\n').filter(|line| !line.starts_with("front App Name")).collect()
}

/// The instructions for this run. Unless the user asked to be asked (`--ask`), the model is told to make the
/// obvious choices itself instead of stopping to ask: a question nobody answers leaves the task sitting still.
pub fn prompt_for(kind: &Kind, ask: bool) -> String {
    let p = prompt(kind);
    if ask { return p }
    p.replace("If it asks for a decision, a permission or a password, use ask.",
              "If it asks for a decision or a permission and the right choice for the task is clear, make it yourself and go on: for example, decline a permission the task does not need. Use ask only for a password, or when you truly cannot tell what the user wants.")
     .replace("- Before anything that sends a message, posts, deletes, pays, or cannot be undone, use ask and wait, unless the user's task told you to do exactly that. The program also stops some of these on its own and asks the user.\n",
              "- The user wants the task finished without being stopped to confirm. Do what the task asks, including sending, posting or deleting what it names. Use ask only when the task is unclear about something that cannot be undone.\n")
     .replace("ask text  ask the user. Do this before sending, deleting or paying.", "ask text  ask the user, only when you cannot go on without them.")
}

impl Engine {
    pub fn new(hub: Arc<Hub>, rx: Receiver<In>, os: Arc<dyn Platform>, o: Opts) -> Self {
        let (act_tx, act_rx) = channel::<(Act, Vec<Raw>)>();
        let (h, p) = (hub.clone(), os.clone());
        std::thread::spawn(move || for (a, ev) in act_rx {
            let ok = actuator::run(&ev, a.epoch, &h.gate, &mut |e| p.post(e), &mut |n| if n > 0 { std::thread::sleep(Duration::from_millis(n)) });
            let _ = ok; // a void action reports back too, so the scheduler knows nothing is held
            h.send(Event::Done(a.id));
        });
        let state = State::new(o.cfg.clone());
        let mut system = prompt_for(&o.kind, o.policy.ask);
        if o.ahead && os.can_read() && !matches!(o.kind, Kind::Local { .. }) { system += include_str!("prompt_names.txt") }
        let slot = || Slot { s: None, gen: 0, warm: 0 };
        Engine { hub, rx, os, o, state, slots: Arc::new(Mutex::new([slot(), slot()])), act_tx, map: Map::layout(100, 100, Pt { x: 0.0, y: 0.0 }), guard: None, look: None, last: None, signalled: None, checks: vec![], until: None,
            reflex: None, rules: None, rule_at: HashMap::new(), sizes: HashMap::new(), sent: Instant::now(), first: false, stats: Stats::default(), system, recent: Default::default(), opening: true, thumbs: Default::default(), moved: HashMap::new(), done_at: 0, waiting: None, before: None, small: 99, due: 0, held: vec![], seen_at: None, deaths: 0, watch: crate::watch::Watch::screen(), eye: Default::default(), eye_t: 0, span: None, watched: 0, news_at: None, page: None, pattern_says: vec![], stirred: 0, tries: 0, acted_since: false, typed: false, entered: false, talked: None }
    }

    fn log(&mut self, v: Value) { let t = self.hub.now(); if let Some(f) = &mut self.o.log { let _ = writeln!(f, "{}", json!({"t": t, "e": v})); } }

    pub fn run(mut self) -> Stats {
        loop {
            match self.rx.recv_timeout(Duration::from_millis(if self.held.is_empty() { 5 } else { 1 })) {
                Ok(In::Found(id, r)) => self.on_found(id, r),
                Ok(In::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(In::Ev(e)) => {
                    if matches!(e, Event::Done(_)) { self.done_at = self.hub.now() }
                    let reflex = matches!(e, Event::Reflex { .. }) || matches!((&e, &self.state.exec), (Event::Done(i), Some((a, _))) if a.reflex && a.id == *i);
                    let fired = if let Event::Fired { rule, .. } = e { Some(rule) } else { None };
                    let rule = fired.is_some() || matches!((&e, &self.state.exec), (Event::Done(i), Some((a, _))) if a.rule > 0 && a.id == *i);
                    self.feed(e);
                    if let (Some(id), Some(r)) = (fired, &self.rules) { r.took.store(matches!(&self.state.exec, Some((a, _)) if a.rule == id), SeqCst) }
                    self.run_checks();
                    if rule && !matches!(&self.state.exec, Some((a, _)) if a.rule > 0) { if let Some(r) = &self.rules { *r.busy.0.lock().unwrap() = false; r.busy.1.notify_all() } }
                    if reflex && self.state.exec.is_none() { if let Some(r) = &self.reflex { *r.busy.0.lock().unwrap() = false; r.busy.1.notify_all() } }
                }
                Ok(In::Frame) => self.on_frame(),
                Ok(In::Backend(i, gen, o)) => self.on_backend(i, gen, o),
                Err(RecvTimeoutError::Timeout) => self.feed(Event::Tick),
            }
            self.run_checks();
            self.run_timed();
            self.run_watch();
            if self.o.once && (self.stats.finished.is_some() || self.state.mode == crate::sched::Mode::Stop) { break }
        }
        self.end_reflex(); self.end_rules();
        self.log(json!({"summary": {"turns": self.stats.turns, "input": self.stats.usage.input, "cached": self.stats.usage.cached, "output": self.stats.usage.output, "model": self.stats.model, "batch": self.stats.batch, "reflex": self.stats.reflex, "clicks": self.stats.clicks, "first_token_ms": self.stats.first_token_ms, "finished": self.stats.finished}}));
        self.stats
    }

    fn feed(&mut self, e: Event) {
        if !matches!(e, Event::Tick | Event::Changed | Event::Delta(..)) { self.log(json!({"in": format!("{e:?}")})) }
        if matches!(e, Event::Stop) { let why = self.hub.stop_why.lock().unwrap().take(); if let Some(w) = why { self.log(json!({"stop_from": w})) } }
        let now = self.hub.now();
        for f in self.state.step(e, now) { self.carry_out(f) }
        self.hub.asking.store(if let crate::sched::Mode::Confirm(id) = self.state.mode { id } else { 0 }, SeqCst);
    }

    fn on_frame(&mut self) {
        let Some(f) = self.hub.latest() else { return };
        if let Some(g) = &mut self.guard { g.seen(&f) }
        if self.o.video && self.thumbs.back().is_none_or(|t| f.t >= t.t + 90) { self.thumbs.push_back(Thumb::of(&f)); if self.thumbs.len() > 16 { self.thumbs.pop_front(); } }
        if let Some((p, base, m)) = &self.until { if let Some(c) = m.to_screen(*p) { if !patch_same(base, &f, c, (24.0 * self.os.scale()) as usize) { self.until = None; self.feed(Event::Until) } } }
        if self.signalled.as_ref().is_none_or(|s| material_change(s, &f)) { self.signalled = Some(f); self.feed(Event::Changed) }
    }

    fn on_backend(&mut self, i: usize, gen: u64, o: Out) {
        let warm = { let mut s = self.slots.lock().unwrap(); if s[i].gen != gen { return } if let Out::End { .. } = o { if s[i].warm > 0 { s[i].warm -= 1; Some(s[i].warm) } else { None } } else { (s[i].warm > 0).then_some(9) } };
        match o {
            Out::Delta(t) => if warm.is_none() {
                if !self.first { self.first = true; let ms = self.sent.elapsed().as_millis() as u64; self.stats.first_token_ms.push(ms) }
                self.log(json!({"delta": t}));
                self.feed(Event::Delta(i, t.into_bytes()))
            },
            Out::End { normal, usage } => {
                self.deaths = 0;
                self.stats.usage.input += usage.input; self.stats.usage.cached += usage.cached; self.stats.usage.output += usage.output;
                self.log(json!({"usage": [usage.input, usage.cached, usage.output], "normal": normal}));
                match warm { None => self.feed(Event::End(i, normal)), Some(0) => { if self.opening { self.opening = false; self.os.show(json!({"ready": true})) } self.feed(Event::Warm(i)) }, _ => {} }
            }
            Out::Dead(e) => { self.deaths += 1; let e = if e.contains("could not start") { format!("{}, then open noground again. ({e})", self.o.kind.missing()) } else { e }; self.log(json!({"dead": e})); self.os.show(json!({"caption": format!("Model connection: {e}")})); eprintln!("model connection: {e}");
                if e.contains("limit") || e.contains("refusing") || e.contains("log") || e.contains("could not start") || self.deaths >= 4 { self.stats.finished = Some(format!("stopped: {e}")); self.feed(Event::Stop) } else { std::thread::sleep(Duration::from_millis(300)); self.feed(Event::Dead(i)) } }
        }
    }

    fn picture(&mut self) -> Option<Vec<u8>> {
        let f = self.hub.latest()?;
        let s = self.os.scale();
        let camera = self.camera_strip();
        let local = matches!(self.o.kind, Kind::Local { .. });
        let asked = self.look.take();
        // The eye goes where the model asked, else to what changed since it last looked, else to the last click.
        let (spots, share) = self.guard.as_ref().map_or((vec![], 1.0), |g| changed_spots(g.basis(), &f, (32.0 * s) as usize));
        // Something that moved changes two places: where it was, which is often where we just clicked, and where it is now.
        let away = |r: &&Rect| self.last.is_none_or(|p| p.x < r.x as f64 || p.y < r.y as f64 || p.x > (r.x + r.w) as f64 || p.y > (r.y + r.h) as f64);
        let news = self.news_at.take();
        self.watch.looked(&f);
        let area = news.and_then(|p| spots.iter().find(|r| p.x >= r.x as f64 && p.y >= r.y as f64 && p.x <= (r.x + r.w) as f64 && p.y <= (r.y + r.h) as f64)).or(spots.iter().find(away)).or(spots.first()).copied();
        let moved = area.map(|r| Pt { x: r.x as f64 + r.w as f64 / 2.0, y: r.y as f64 + r.h as f64 / 2.0 });
        let fits = |w: f64, h: f64| area.is_some_and(|r| r.w as f64 <= w && r.h as f64 <= h);
        let known = self.o.compact && !local && self.small < 6 && self.guard.is_some() && asked.is_none();
        if known && camera.is_empty() && !self.guard.as_ref().is_some_and(|g| material_change(g.basis(), &f)) {
            self.small += 1; self.log(json!({"picture": "none, unchanged"})); return None // the model still has the last picture, and its points still hold
        }
        let zoom = if s > 1.5 { 2 } else { 1 };
        let small = !camera.is_empty() && asked.is_none() || known && share < 0.04 && spots.len() <= 4 && fits(370.0 * zoom as f64, 280.0 * zoom as f64);
        let c = asked.or(moved.filter(|_| small || fits(GRID_W as f64 * 1.3, 380.0))).or(self.last).unwrap_or(Pt { x: f.w as f64 / 2.0, y: f.h as f64 / 2.0 });
        let mut m = if small { Map::compact(f.w, f.h, c, zoom) } else { Map::layout(f.w, f.h, c) };
        self.small = if small { self.small.saturating_add(1) } else { 0 };
        m.thousandths = local;
        let ptr = self.os.pointer().map(|p| Pt { x: p.x * s, y: p.y * s });
        let mut rgb = compose(&f, &m, ptr);
        let moving = self.o.video && strip(&self.thumbs, self.hub.now()).is_some_and(|s| add_strip(&mut rgb, &mut m, &s));
        let room = !camera.is_empty() && add_camera(&mut rgb, &mut m, &camera);
        self.log(json!({"video": moving, "picture": [m.w, m.h], "camera": room}));
        let j = jpeg(&rgb, m.w, m.h);
        if let Ok(d) = std::env::var("NOGROUND_DEBUG") { let _ = std::fs::write(format!("{d}/look-{}.jpg", self.stats.turns), &j); }
        self.os.show(json!({"eye": [m.src.x as f64 / s, m.src.y as f64 / s, m.src.w as f64 / s, m.src.h as f64 / s]}));
        self.guard = Some(Guard::new(f.clone(), s)); self.page = None;
        (self.map, self.signalled) = (m, Some(f));
        Some(j)
    }

    fn carry_out(&mut self, f: Effect) {
        if !matches!(f, Effect::Send { .. }) { self.log(json!({"out": format!("{f:?}")})) }
        match f {
            Effect::Epoch(e) => { self.hub.gate.epoch.store(e, SeqCst); self.checks.clear(); self.moved.clear(); self.waiting = None; self.held.clear(); self.due = 0; self.until = None }
            Effect::Halt(h) => { self.hub.gate.halt.store(h, SeqCst); if !h { self.hub.gate.epoch.store(self.state.epoch, SeqCst) } else { self.os.show(json!({"state": "stopped"})) } }
            Effect::Spawn(i, handoff) => self.spawn(i, handoff),
            Effect::Kill(i) => { let mut s = self.slots.lock().unwrap(); s[i].gen += 1; s[i].warm = 0; s[i].s = None }
            Effect::Interrupt(i) => if let Some(s) = &mut self.slots.lock().unwrap()[i].s { s.interrupt() },
            Effect::Send { slot, epoch, status } => {
                self.hub.gate.epoch.store(epoch, SeqCst);
                if self.stats.turns >= self.o.max_turns { self.stats.finished = Some("stopped: turn limit reached".into()); return self.feed(Event::Stop) }
                // Has the last thing Claude did changed anything at all? Keep saying so until something does.
                let idle = self.before.as_ref().zip(self.hub.latest()).is_some_and(|(b, f)| !material_change(b, &f));
                let waited = self.hub.now().saturating_sub(self.stirred) as f64 / 1000.0;
                let dead = idle && waited >= 1.0; // a busy computer can take a while to show what we did
                if !idle { (self.before, self.tries) = (None, 0) } else if dead && self.acted_since { self.tries += 1 }
                self.acted_since = false;
                // A conversation's first look is always the full picture: it has seen nothing yet, not even the practice picture.
                if self.talked.replace(slot) != Some(slot) { self.small = 99 }
                let j = self.picture();
                self.stats.turns += 1;
                let status = format!("{status}{}{}\n{}", match (dead, self.tries) { (true, 2..) => format!("\n{} tries in a row changed nothing on the screen. Do not repeat it. Look closer, or try another way{}", self.tries, if self.entered { ". In a browser, Return may not submit; click the button instead" } else { "" }), (true, _) => format!("\nNothing on the screen has changed in the {waited:.1} s since your last action. {}", if self.typed { "Your text did not arrive: check where the keyboard focus is" } else if self.entered { "In a browser, Return may not submit; click the button instead" } else { "It may not have registered: try it once more" }), _ => String::new() }, if j.is_some() { "" } else if self.stirred > 0 && self.hub.now() < self.stirred + 1000 { "\nNothing has changed on the screen yet, but your last action was less than a second ago." } else { "\nThe screen looks the same as in your last picture." }, self.clock());
                self.log(json!({"send": status, "jpeg": j.as_ref().map(|j| j.len())}));
                (self.sent, self.first) = (Instant::now(), false);
                if let Some(s) = &mut self.slots.lock().unwrap()[slot].s { s.send(j.as_deref(), &status) }
                self.hud();
            }
            Effect::Check(a) => { if !a.reflex { *self.sizes.entry(self.stats.turns).or_default() += 1 } self.checks.push(a) }
            Effect::Inject(a) => self.inject(a),
            Effect::AskConfirm(id, l) => { self.say(&format!("OK to {l}?")); self.os.show(json!({"confirm": id, "label": l})) }
            Effect::Look(p) => self.look = self.map.to_screen(p),
            Effect::WatchUntil(p, _) => if let Some(f) = self.hub.latest() { self.until = Some((p, f, self.map.clone())) },
            Effect::Arm { epoch, action } => self.arm(epoch, action),
            Effect::Disarm => self.end_reflex(),
            Effect::Rule(a) => self.add_rule(a),
            Effect::DropRules => self.end_rules(),
            Effect::Ask(t) => { self.os.show(json!({"ask": t})); self.say(&t) }
            Effect::Finished(t) => { self.say(&t); self.os.show(json!({"done": t})); self.stats.finished = Some(t) }
            // Not "done": the task ended because the model kept going round in circles.
            Effect::Stuck(t) => { self.say(&format!("I'm stuck: {t}")); self.os.show(json!({"stuck": t})); self.stats.finished = Some(format!("stuck: {t}")) }
            Effect::Show(a) => {
                let s = self.os.scale();
                let xy = |m: &Map, p: P| m.to_screen(p).map(|q| [q.x / s, q.y / s]);
                match a {
                    Action::Say(t) => { self.os.show(json!({"caption": t})); self.say(&t) }
                    Action::Mark(p, t) => self.os.show(json!({"mark": xy(&self.map, p), "text": t})),
                    Action::Box(a, b, t) => self.os.show(json!({"box": [xy(&self.map, a), xy(&self.map, b)], "text": t})),
                    _ => {}
                }
            }
        }
    }

    /// Says it out loud. The microphone will hear this too, so listening is limited until it is over.
    fn say(&mut self, t: &str) {
        if !self.o.speak || t.trim().is_empty() { return }
        self.hub.said_stop.store(t.to_lowercase().contains("stop"), SeqCst);
        // About 14 letters a second. The system voice reports when it is really done and shortens this.
        self.hub.deaf_until.store(self.hub.now() + 900 + t.chars().count() as u64 * 85, SeqCst);
        self.os.show(json!({"speak": t}));
    }

    fn spawn(&mut self, i: usize, handoff: String) {
        let gen = { let mut s = self.slots.lock().unwrap(); s[i].gen += 1; s[i].warm = 2; s[i].s = None; s[i].gen };
        if self.talked == Some(i) { self.talked = None } // a new conversation in the same place
        // The practice turns stay in the conversation and are read again on every later turn, so their picture is a small one.
        // It still warms the way pictures go; the first real turn brings the full picture.
        let j = self.hub.latest().map(|f| { let t = Thumb::of(&f); jpeg(&t.px, t.w, t.h) });
        let (hub, slots, kind, sys) = (self.hub.clone(), self.slots.clone(), self.o.kind.clone(), self.system.clone());
        std::thread::spawn(move || {
            let tx = Mutex::new(hub.tx.clone());
            match backend::open(&kind, &sys, Box::new(move |o| { let _ = tx.lock().unwrap().send(In::Backend(i, gen, o)); })) {
                Ok(mut s) => {
                    // Two practice turns: the first picture in a new session is slow, so it happens before it matters.
                    for _ in 0..2 { s.send(j.as_deref(), &format!("{handoff}\nWarm-up. Nothing to do yet. Reply with the single line: w")) }
                    let mut g = slots.lock().unwrap(); if g[i].gen == gen { g[i].s = Some(s) }
                }
                Err(e) => { let _ = hub.tx.send(In::Backend(i, gen, Out::Dead(e))); }
            }
        });
    }

    /// Looks at each waiting action: is its target unchanged, and is it safe?
    fn run_checks(&mut self) {
        for a in std::mem::take(&mut self.checks) {
            let Some(mut f) = self.hub.latest() else { self.checks.push(a); continue };
            f.t = self.hub.now(); // the newest frame is the screen right now: frames arrive only when something changes
            let s = self.os.scale();
            if let Action::Pause(_) | Action::At(_) = a.action {
                let now = self.hub.now();
                let at = match a.action {
                    Action::Pause(n) => self.due.max(if self.due + 400 < now { now } else { 0 }) + n as u64, // counts from the last timed line, so beats do not drift
                    Action::At(t) => { let want = t as i64 * 100; let is = wall_ms() as i64 % 60000; let d = (want - is).rem_euclid(60000); now + if d > 45000 { 0 } else { d as u64 } } // late lines run at once, so a late reply catches up
                    _ => now,
                };
                self.due = at; self.held.push((a, at)); continue
            }
            if let Action::Name(l) | Action::See(l) = &a.action { self.seek(a.id, l.clone()); self.waiting = Some(a); continue }
            if !a.reflex && a.action.points().iter().any(|p| self.map.to_screen(*p).is_none()) { self.feed(Event::Checked { act: a.id, fresh: true, verdict: Verdict::Refuse("that point is outside the picture".into()) }); continue }
            let mut at = if a.rule > 0 { self.rule_at.get(&a.rule).and_then(|r| r.0.first().copied()) } else if a.reflex { a.action.point().map(|p| Pt { x: p.x as f64 * s, y: p.y as f64 * s }) } else { a.action.point().and_then(|p| self.map.to_screen(p)) };
            let mut fresh = match (&mut self.guard, at) { (Some(g), Some(p)) if !a.free => g.check(&f, p), _ => Fresh::Yes };
            if fresh == Fresh::Wait { self.checks.push(a); continue }
            // The target changed. If the same thing is now somewhere else, go to it. Safety is checked at the new place.
            if fresh == Fresh::Stale && matches!(a.action, Action::Click(..) | Action::Double(_) | Action::Right(_)) {
                if let (Some(g), Some(p)) = (&self.guard, at) { if let Some(q) = follow(g.basis(), &f, p, s) {
                    self.log(json!({"followed": [p.x as i32, p.y as i32, q.x as i32, q.y as i32]}));
                    self.moved.insert(a.id, q); at = Some(q); fresh = Fresh::Yes;
                } }
            }
            let mut t = self.os.probe(at.map(|p| Pt { x: p.x / s, y: p.y / s }));
            if let Some(p) = at { if t.labels.iter().all(|l| l.trim().is_empty()) && matches!(a.action, Action::Click(..) | Action::Double(_) | Action::Right(_) | Action::Drag(_)) { let l = self.read_at(&a, p, &f); self.log(json!({"unnamed": [p.x as i32, p.y as i32], "silent": t.silent, "reads": l})); t.labels.extend(l) } }
            let verdict = safety::decide(&a.action, &t, &self.o.policy);
            self.feed(Event::Checked { act: a.id, fresh: fresh == Fresh::Yes, verdict });
        }
    }

    /// The app has no name for what is under this point, so read the words there off the screen.
    fn read_at(&mut self, a: &Act, p: Pt, f: &Frame) -> Vec<String> {
        if !self.os.can_read() { return vec![] }
        if a.reflex && a.rule == 0 { return self.pattern_says.clone() } // a reflex always clicks the same picture, which was read when it was set up
        let s = self.os.scale();
        // One reading of the whole picture serves every click in the reply. Where the screen has changed since, only that spot is read again.
        if a.rule == 0 && self.guard.as_ref().is_some_and(|g| patch_same(g.basis(), f, p, (24.0 * s) as usize)) {
            if self.page.is_none() { self.page = self.guard.as_ref().and_then(|g| self.os.read(g.basis())) }
            return self.page.as_ref().and_then(|w| crate::text::words_at(w, p.x, p.y, s)).into_iter().collect();
        }
        self.read_spot(f, p)
    }
    fn read_spot(&self, f: &Frame, p: Pt) -> Vec<String> {
        let s = self.os.scale(); let (hw, hh) = (170.0 * s, 45.0 * s);
        let (x, y) = ((p.x - hw).max(0.0) as usize, (p.y - hh).max(0.0) as usize);
        let r = Rect { x, y, w: ((p.x + hw) as usize).min(f.w) - x, h: ((p.y + hh) as usize).min(f.h) - y };
        self.os.read(&cut(f, r)).and_then(|w| crate::text::words_at(&w, p.x - x as f64, p.y - y as f64, s)).into_iter().collect()
    }

    /// Ten times a second: has anything new happened on the screen or in front of the camera?
    fn run_watch(&mut self) {
        let now = self.hub.now();
        if now < self.watched + 100 { return }
        self.watched = now;
        if let Some(p) = self.hub.latest().and_then(|f| self.watch.step(&f, now)) { self.news_at = Some(p); self.log(json!({"news": [p.x as i32, p.y as i32]})); self.feed(Event::News);
            // Large, not where we last clicked, and not soon after something we did that could have caused it.
            let (w, h) = self.watch.size; let f = self.hub.latest().map_or((1, 1), |f| (f.w, f.h));
            let ours = self.last.is_some_and(|l| (l.x - p.x).abs() < w / 2.0 && (l.y - p.y).abs() < h / 2.0);
            if w * h > 0.025 * (f.0 * f.1) as f64 && w > 0.08 * f.0 as f64 && h > 0.06 * f.1 as f64 && !ours && now > self.stirred + 400 && self.waiting.is_none() { self.log(json!({"surprise": [p.x as i32, p.y as i32, w as i32, h as i32]})); self.feed(Event::Surprise { late: now > self.stirred + 2500 }) }
        }
        // Every new camera picture, in order: the camera watcher needs each one to tell when a movement stops.
        let new: Vec<Frame> = self.hub.camera.lock().unwrap().iter().filter(|f| f.t > self.eye_t).cloned().collect();
        for f in new {
            self.eye_t = f.t;
            if let Some((a, b)) = self.eye.step(&f, f.t) { self.span = Some((a, b)); self.log(json!({"gesture": [a, b]})); self.feed(Event::News) }
        }
    }
    fn camera_strip(&mut self) -> Vec<Frame> { let c = self.hub.camera.lock().unwrap(); self.eye.strip(&c, self.span.take(), CAMERA_KEEP) }
    /// Lets timed lines go when their moment comes.
    fn run_timed(&mut self) {
        let now = self.hub.now();
        while let Some(i) = self.held.iter().position(|h| h.1 <= now) { let (a, _) = self.held.remove(i); self.feed(Event::Checked { act: a.id, fresh: true, verdict: Verdict::Allow }) }
    }
    /// The time, as the user's clock shows it, and how long since the last look.
    fn clock(&mut self) -> String {
        let (h, m, s) = local_time(); let now = self.hub.now();
        let since = self.seen_at.replace(now).map(|t| format!(", {:.1} s since your last look", (now - t) as f64 / 1000.0)).unwrap_or_default();
        format!("time {h:02}:{m:02}:{s:04.1}{since}")
    }

    /// Watches for something with these words on it, in the background, for up to four seconds.
    fn seek(&mut self, id: u32, label: String) {
        let (hub, os, epoch, from, before, scale) = (self.hub.clone(), self.os.clone(), self.state.epoch, self.done_at, self.before.clone(), self.os.scale());
        let last = self.last;
        std::thread::spawn(move || {
            use crate::text::{locate, Found};
            let (t0, mut many) = (hub.now(), 0);
            let (end, live) = (t0 + 4000, || hub.gate.epoch.load(SeqCst) == epoch && !hub.gate.halt.load(SeqCst));
            let tell = |x: f64, y: f64| { let _ = hub.tx.send(In::Found(id, Ok(Some(Pt { x, y })))); };
            // What comes next is nearly always near the last click, and a small area reads several times faster than the screen.
            let near = |f: &Frame| last.map(|p: Pt| { let (hw, hh) = (380.0 * scale, 300.0 * scale); let (x, y) = ((p.x - hw).max(0.0) as usize, (p.y - hh).max(0.0) as usize); Rect { x, y, w: ((p.x + hw) as usize).min(f.w) - x, h: ((p.y + hh) as usize).min(f.h) - y } });
            let (mut read, mut whole_at) = (None::<Frame>, t0 + if last.is_some() { 450 } else { 0 });
            while hub.now() < end && live() {
                let Some(f) = hub.latest() else { continue };
                if let Some(r) = near(&f) {
                    let c = cut(&f, r);
                    // Right after our own click the old picture is still up, so wait for the first change near it, but not forever.
                    let old = match (&read, &before) { (Some(x), _) => changed_area(x, &c, 0).is_none(), (None, Some(b)) if from > 0 && hub.now() < from + 250 => changed_area(&cut(b, r), &c, 0).is_none_or(|d| d.w < 60 && d.h < 60), _ => false };
                    if !old {
                        let w = os.read(&c);
                        if w.is_some() { read = Some(c) }
                        match w.map(|w| locate(&w, &label)) { Some(Found::One(x, y)) => return tell(x + r.x as f64, y + r.y as f64), Some(Found::Many(n)) => many = n, Some(Found::None) => many = 0, None => {} }
                    }
                }
                if hub.now() >= whole_at {
                    if let Some(w) = os.read(&f) { match locate(&w, &label) { Found::One(x, y) => return tell(x, y), Found::Many(n) => { many = n; if hub.now() > t0 + 900 { break } } Found::None => many = 0 } }
                    whole_at = hub.now() + 400;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            let _ = hub.tx.send(In::Found(id, Err(if many > 0 { format!("{many} things say \"{label}\"; point at the right one") } else { format!("nothing on the screen says \"{label}\"") })));
        });
    }
    fn on_found(&mut self, id: u32, r: Result<Option<Pt>, String>) {
        let Some(a) = self.waiting.take_if(|a| a.id == id) else { return };
        let verdict = match r {
            Err(why) => Verdict::Refuse(why),
            Ok(p) => {
                let (s, Action::Name(l)) = (self.os.scale(), &a.action) else { self.feed(Event::Checked { act: id, fresh: true, verdict: Verdict::Allow }); return };
                let mut t = self.os.probe(p.map(|p| Pt { x: p.x / s, y: p.y / s }));
                t.labels.push(l.clone()); // the words themselves count, even where accessibility is silent
                if let Some(p) = p { self.log(json!({"named": [l, p.x as i32, p.y as i32]})); self.moved.insert(id, p); self.last = Some(p) }
                safety::decide(&Action::Click(P { x: 0, y: 0 }, 1), &t, &self.o.policy)
            }
        };
        self.feed(Event::Checked { act: id, fresh: true, verdict });
    }

    fn inject(&mut self, a: Act) {
        // Waiting lines do nothing to the screen, so they must not count as the last thing Claude did.
        let acts = !a.reflex && !matches!(a.action, Action::Move(_) | Action::Pause(_) | Action::At(_) | Action::See(_));
        if acts { self.before = self.hub.latest(); self.acted_since = true; self.typed = matches!(a.action, Action::Type(_)); self.entered = matches!(&a.action, Action::Keys(k) if k.last().is_some_and(|c| c.key == "enter" && !(c.cmd || c.ctrl || c.alt))) }
        // Plain typing explains small changes where it lands; everything else can open or close things.
        if (acts || a.reflex) && !matches!(&a.action, Action::Type(t) if !t.contains('\n')) { self.stirred = self.hub.now() }
        let s = self.os.scale();
        // A reflex reports screen points directly; the model's points go through the picture it was shown.
        let px: Vec<Pt> = if a.rule > 0 { self.rule_at.get(&a.rule).map(|r| r.0.clone()).unwrap_or_default() } else if a.reflex { a.action.points().iter().map(|p| Pt { x: p.x as f64 * s, y: p.y as f64 * s }).collect() } else if let Some(q) = self.moved.remove(&a.id) { vec![q] } else { a.action.points().iter().filter_map(|p| self.map.to_screen(*p)).collect() };
        let pts: Vec<Pt> = px.iter().map(|p| Pt { x: p.x / s, y: p.y / s }).collect();
        if !a.reflex { if let Some(p) = px.last() { self.last = Some(*p) } if let Some(g) = &mut self.guard { for p in &px { g.acted(*p, self.hub.now()) } } }
        let n = match a.action { Action::Click(_, n) => n as u32, Action::Double(_) => 2, Action::Right(_) | Action::Name(_) => 1, _ => 0 };
        self.stats.clicks += n;
        let label = if a.reflex { self.stats.reflex += 1; "REFLEX" } else if self.sizes.get(&self.stats.turns).is_some_and(|c| *c > 1) { if self.sizes[&self.stats.turns] == 2 { self.stats.model -= 1; self.stats.batch += 1 } self.stats.batch += 1; "BATCH" } else { self.stats.model += 1; "MODEL" };
        for _ in 0..n.max(1) { self.recent.push_back(Instant::now()) }
        if let Some(p) = pts.last() { self.os.show(json!({"tap": [p.x, p.y], "label": label})) }
        if let Some((_, r)) = self.rule_at.get(&a.rule) { self.os.show(json!({"fired": [r.x as f64 / s, r.y as f64 / s, r.w as f64 / s, r.h as f64 / s], "does": a.action.encode()})) }
        let _ = self.act_tx.send((a.clone(), actuator::plan(&a.action, &pts, self.o.hold_ms)));
        self.hud_as(label);
    }

    fn hud(&mut self) { self.hud_as("") }
    fn hud_as(&mut self, label: &str) {
        while self.recent.front().is_some_and(|t| t.elapsed() > Duration::from_secs(1)) { self.recent.pop_front(); }
        let u = &self.stats.usage;
        self.os.show(json!({"hud": {"label": label, "per_s": self.recent.len(), "actions": self.stats.model + self.stats.batch + self.stats.reflex as i32, "turns": self.stats.turns, "tokens": u.input + u.output, "react": self.stats.first_token_ms.last()}}));
    }

    /// Starts the local code for a `hit` line: look for the picture the model boxed in, on every new frame, until told to stop.
    fn arm(&mut self, epoch: u32, a: Action) {
        self.end_reflex();
        let Action::Hit { a, b, max, secs } = a else { return };
        let (Some(p), Some(q), Some(basis)) = (self.map.to_screen(a), self.map.to_screen(b), self.guard.as_ref().map(|g| g.basis().clone())) else { return self.feed(Event::ReflexOver { epoch, fired: 0 }) };
        let r = Rect { x: p.x as usize, y: p.y as usize, w: (q.x - p.x) as usize, h: (q.y - p.y) as usize };
        let Some(pat) = Pattern::new(&basis, r) else {
            self.log(json!({"reflex_refused": format!("{r:?}")}));
            return self.feed(Event::ReflexOver { epoch, fired: 0 }) };
        self.pattern_says = if self.os.can_read() { self.read_spot(&basis, Pt { x: r.x as f64 + r.w as f64 / 2.0, y: r.y as f64 + r.h as f64 / 2.0 }) } else { vec![] };
        self.log(json!({"pattern": [r.x, r.y, r.w, r.h]}));
        if let Ok(dir) = std::env::var("NOGROUND_DEBUG") { let m = Map::layout(basis.w, basis.h, p); let _ = std::fs::write(format!("{dir}/pattern.jpg"), jpeg(&compose(&basis, &m, None), m.w, m.h)); }
        self.os.show(json!({"reflex": true}));
        let stop: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        let busy: Arc<(Mutex<bool>, Condvar)> = Arc::default();
        self.reflex = Some(Reflex { stop: stop.clone(), busy: busy.clone() });
        let (hub, scale) = (self.hub.clone(), self.os.scale());
        std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(secs as u64);
            // How long this app takes to redraw after a click, learned as it goes. Until then the old picture is not clicked again.
            let mut redraw = 100.0f64;
            let (mut seen, mut fired, mut prev, mut before) = (u64::MAX, 0u32, None::<(Pt, Instant)>, None::<(Pt, u64)>);
            while fired < max as u32 && Instant::now() < end && !stop.load(SeqCst) {
                let Some((f, n)) = hub.next_frame(seen, Duration::from_millis(15)) else { if prev.is_some_and(|(_, t)| t.elapsed().as_secs_f64() * 1e3 > (redraw * 2.5).clamp(40.0, 260.0)) { prev = None; seen = u64::MAX } continue };
                seen = n;
                let Some(mut at) = pat.find(&f) else {
                    before = None;
                    if let Ok(dir) = std::env::var("NOGROUND_DEBUG") { let m = Map::layout(f.w, f.h, Pt { x: f.w as f64 / 2.0, y: f.h as f64 / 2.0 }); let _ = std::fs::write(format!("{dir}/lost-{}.jpg", f.t), jpeg(&compose(&f, &m, None), m.w, m.h)); }
                    continue
                };
                // Same place right after a click means the app has not redrawn yet.
                if let Some((p, t)) = prev {
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    if (p.x - at.x).hypot(p.y - at.y) >= 40.0 * scale { redraw = redraw * 0.7 + ms * 0.3 } else if ms < (redraw * 2.5).clamp(40.0, 260.0) { continue }
                }
                let raw = at;
                if let Some((p, t)) = before { let dt = (f.t.saturating_sub(t)) as f64; if dt > 0.0 && dt < 60.0 && (p.x - at.x).hypot(p.y - at.y) < 60.0 * scale { let k = 20.0 / dt; at = Pt { x: at.x + (at.x - p.x) * k, y: at.y + (at.y - p.y) * k } } }
                before = Some((raw, f.t));
                let pt = Pt { x: at.x / scale, y: at.y / scale };
                // The scheduler owns the decision to click; this only reports where the picture is.
                *busy.0.lock().unwrap() = true;
                if hub.tx.send(In::Ev(Event::Reflex { epoch, at: pack(pt) })).is_err() { return }
                let g = busy.0.lock().unwrap();
                let (g, to) = busy.1.wait_timeout_while(g, Duration::from_millis(400), |b| *b).unwrap();
                drop(g);
                if !to.timed_out() { fired += 1; prev = Some((raw, Instant::now())); }
            }
            if !stop.load(SeqCst) { hub.send(Event::ReflexOver { epoch, fired }) }
        });
    }
    /// Switches on one rule. All rules are watched by one thread, which reports what it sees; the scheduler decides whether to act.
    fn add_rule(&mut self, act: Act) {
        let Action::When { a, b, once, act: inner } = &act.action else { return };
        let bad = |why: &str| Event::RuleBad { rule: act.id, why: why.into() };
        let pts: Option<Vec<Pt>> = inner.points().iter().map(|p| self.map.to_screen(*p)).collect();
        let (Some(p), Some(q), Some(pts), Some(g)) = (self.map.to_screen(*a), self.map.to_screen(*b), pts, &self.guard) else { return self.feed(bad("a point is outside the picture")) };
        if q.x <= p.x || q.y <= p.y { return self.feed(bad("both corners must be in the same part of the picture")) }
        let r = Rect { x: p.x as usize, y: p.y as usize, w: (q.x - p.x) as usize, h: (q.y - p.y) as usize };
        let Some(trig) = Trigger::new(g.basis(), r, *once) else { return self.feed(bad("the box is too small")) };
        let s = self.os.scale();
        self.log(json!({"rule": act.id, "box": [r.x, r.y, r.w, r.h], "does": inner.encode()}));
        self.os.show(json!({"box": [[p.x / s, p.y / s], [q.x / s, q.y / s]], "text": inner.encode()}));
        self.rule_at.insert(act.id, (pts, r));
        let new = Armed { id: act.id, once: *once, trig, due: None };
        if let Some(rules) = &self.rules { rules.list.lock().unwrap().push(new); return }
        let rules = Rules { stop: Arc::default(), list: Arc::new(Mutex::new(vec![new])), busy: Arc::default(), took: Arc::default() };
        let (stop, list, busy, took, hub, epoch) = (rules.stop.clone(), rules.list.clone(), rules.busy.clone(), rules.took.clone(), self.hub.clone(), act.epoch);
        self.rules = Some(rules);
        std::thread::spawn(move || {
            let mut seen = u64::MAX;
            while !stop.load(SeqCst) {
                let frame = hub.next_frame(seen, Duration::from_millis(5));
                let now = Instant::now();
                let due: Vec<u32> = {
                    let mut l = list.lock().unwrap();
                    if let Some((f, n)) = &frame { seen = *n; for r in l.iter_mut() { if r.trig.step(f) { r.due = Some(now) } } }
                    // A repeated rule that could not run right away is too late to be useful. A one-time rule waits its turn.
                    for r in l.iter_mut() { if !r.once && r.due.is_some_and(|d| now - d > Duration::from_millis(150)) { r.due = None } }
                    l.iter().filter(|r| r.due.is_some()).map(|r| r.id).collect()
                };
                for id in due {
                    *busy.0.lock().unwrap() = true;
                    if stop.load(SeqCst) || hub.tx.send(In::Ev(Event::Fired { epoch, rule: id })).is_err() { return }
                    let g = busy.0.lock().unwrap();
                    drop(busy.1.wait_timeout_while(g, Duration::from_millis(400), |b| *b).unwrap());
                    if took.load(SeqCst) { let mut l = list.lock().unwrap(); l.retain(|r| !(r.once && r.id == id)); if let Some(r) = l.iter_mut().find(|r| r.id == id) { r.due = None } }
                }
            }
        });
    }
    fn end_rules(&mut self) { if let Some(r) = self.rules.take() { r.stop.store(true, SeqCst); *r.busy.0.lock().unwrap() = false; r.busy.1.notify_all(); } self.rule_at.clear() }
    fn end_reflex(&mut self) { if let Some(r) = self.reflex.take() { r.stop.store(true, SeqCst); *r.busy.0.lock().unwrap() = false; r.busy.1.notify_all(); self.os.show(json!({"reflex": false})) } }
}
fn wall_ms() -> u128 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()) }
fn local_time() -> (i32, i32, f64) {
    // C's struct tm starts with seconds, minutes, hours; the rest is only reserved space.
    extern "C" { fn localtime_r(t: *const i64, out: *mut [i32; 16]) -> *mut [i32; 16]; }
    let ms = wall_ms(); let (t, mut b) = ((ms / 1000) as i64, [0i32; 16]);
    unsafe { localtime_r(&t, &mut b) };
    (b[2], b[1], b[0] as f64 + (ms % 1000) as f64 / 1000.0)
}
fn pack(p: Pt) -> P { P { x: p.x.max(0.0) as u16, y: p.y.max(0.0) as u16 } }
