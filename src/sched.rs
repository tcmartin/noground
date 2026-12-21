//! The scheduler: one pure function, `State::step(event, now)`, that decides what happens next.
//! It never chooses an action. It runs, holds or drops the lines the model wrote.
//! No I/O, threads or clocks, so tests/checker.rs can explore every order of events on this exact code.

use crate::grammar::{Action, Line, Parser};
use std::collections::VecDeque;

pub type Ms = u64;
pub const QUIET: Ms = 35;        // once the screen reacts to our actions, it must be still this long before we look again
pub const QUIET_MAX: Ms = 300;   // ...but never wait longer than this, even if nothing reacted
pub const GAP_MIN: Ms = 500;     // shortest gap between turns when the model is only waiting
pub const GAP_MAX: Ms = 8000;
pub const MURMUR: Ms = 4000;     // look at ordinary movement no more often than this
pub const CALM: Ms = 5000;
pub const CHECK: Ms = 1200;     // after acting, look again by now even if nothing moved: the action may not have worked
pub const HANDBACK: Ms = 2000;   // after the user's own mouse or keys go quiet this long, the task carries on by itself
pub const POKE: Ms = 15000;      // look again after this long even if nothing changed, while rules or a reflex watch the screen
pub const POKE_IDLE: Ms = 3000;  // ...and after this long when nothing is watching it: a plain w must not leave the task sitting still
pub const DRAIN_MAX: Ms = 2000;  // an interrupted session must end its turn within this
pub const RULE_MAX: Ms = 60000;  // rules stop if the model has not looked for this long
pub const RULE_GAP: Ms = 2500;   // while rules are handling the screen, news is worth a look no more often than this
pub const RULES: usize = 8;
pub const SILENT_MAX: Ms = 20000; // a session that says nothing for this long is dead
pub const WARM_MAX: Ms = 60000;   // ...but a new session reads all its instructions first, which Codex can take over 20 s to do
pub const REFUSED_MAX: u8 = 3;    // this many turns in a row where every action was refused ends the task

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Mode { Idle, Run, Takeover, Confirm(u32), Ask, Stop }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum St { Cold, Warming, Ready, Busy, Drain }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Slot { pub st: St, pub epoch: u32, pub used: u32, pub since: Ms }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Act { pub id: u32, pub epoch: u32, pub action: Action, pub free: bool, pub reflex: bool, /// The rule that asked for this, or 0.
    pub rule: u32 }

/// Something the model said to do by itself when a part of the screen changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Rule { pub id: u32, pub once: bool, pub act: Action, pub fired: u32 }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Verdict { Allow, Confirm(String), Refuse(String) }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Event {
    Prepare,                                   // open a session before there is a task, so the first reply is fast
    Task(String), Steer(String),
    Draft(String), Commit,                     // words still being spoken: act on them now; more words in the same sentence are added as they come
    Resume, UserInput, Stop, Yes(u32), No(u32),
    Changed,                                   // something on the screen moved
    News,                                      // ...and it is something that does not always move
    Delta(usize, Vec<u8>), End(usize, bool), Dead(usize), Warm(usize),
    Checked { act: u32, fresh: bool, verdict: Verdict },
    Done(u32),                                 // the actuator finished (or aborted) this action
    Reflex { epoch: u32, at: crate::grammar::P }, ReflexOver { epoch: u32, fired: u32 },
    Fired { epoch: u32, rule: u32 }, RuleBad { rule: u32, why: String },
    /// Something large and new appeared away from what we last did. `late`: so long after it that we probably did not cause it.
    Surprise { late: bool },
    Until, Tick,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Effect {
    Send { slot: usize, epoch: u32, status: String }, Interrupt(usize), Spawn(usize, String), Kill(usize),
    Check(Act), Inject(Act), AskConfirm(u32, String), Show(Action),
    Arm { epoch: u32, action: Action }, Disarm, Rule(Act), DropRules, Look(crate::grammar::P), WatchUntil(crate::grammar::P, u16),
    Epoch(u32),                                // published to the actuator; anything older is void
    Halt(bool), Ask(String), Finished(String),
    /// The task ended without success: the model was going round in circles. Never shown as done.
    Stuck(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase { Checking, Confirming, Injecting }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Next { Settle, Change, At(Ms), Until(Ms), Now } // when the next look at the screen is due

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Memory { pub task: String, pub standing: Vec<String>, pub notes: Vec<String>, pub recent: VecDeque<String> }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cfg { pub warm_at: u32, pub retire_at: u32, pub rotate: bool,
    pub gap_max: Ms,                           // longest wait between looks while only watching
    /// The model keeps no history, so every turn carries the task and recent actions.
    pub stateless: bool }
impl Default for Cfg { fn default() -> Self { Cfg { warm_at: 30, retire_at: 40, rotate: true, gap_max: GAP_MAX, stateless: false } } }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct State {
    pub mode: Mode, pub epoch: u32, pub slots: [Slot; 2], pub active: usize, pub cfg: Cfg,
    pub queue: VecDeque<Act>, pub exec: Option<(Act, Phase)>, pub armed: Option<u32>, pub rules: Vec<Rule>, pub memory: Memory,
    drafted: Option<(String, bool)>,
    /// The user said more since the model last looked, so it may not finish yet.
    unseen: bool,
    parser: Parser, next_id: u32, free: bool, acted: bool, ended: bool, dirty: bool, news: bool, changed_at: Ms, acted_at: Ms, sent_at: Ms,
    next: Next, gap: Ms, got: u32, ran: u32, pending: Vec<String>, fresh_slot: bool, frame: u32, rules_from: u32, startled: Option<Ms>, doubted: u8,
    // Stuck loops. `wrote`: this turn's lines so far. `prev`: the last turn's lines, if that turn can count as a repeat.
    // `same`: how many turns in a row repeated the one before. `calm`: looks since the screen last changed (up to 3).
    // `wary`: the model was warned and nothing has changed since, so its lines wait until we know whether they repeat again.
    // `judged`: this turn's lines were already compared. `refused`: turns in a row where every action was refused.
    // `allowed`: one of the model's actions from this turn got through.
    wrote: Vec<Action>, prev: Vec<Action>, same: u8, calm: u8, wary: bool, judged: bool, refused: u8, allowed: bool,
    // When the user last touched their own mouse or keys during a task.
    user_at: Ms,
}

/// `new` is `old` with more words after it. The last word of `old` may have been cut short or heard differently.
pub fn extends(new: &str, old: &str) -> bool {
    let w = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>();
    let (n, o) = (w(new), w(old));
    if o.is_empty() || n.len() < o.len() { return false }
    let k = o.len() - 1;
    n[..k] == o[..k] && (n[k] == o[k] || n[k].starts_with(&o[k]))
}

impl State {
    pub fn new(cfg: Cfg) -> Self {
        let s = Slot { st: St::Cold, epoch: 0, used: 0, since: 0 };
        State { mode: Mode::Idle, epoch: 1, slots: [s.clone(), s], active: 0, cfg, queue: VecDeque::new(), exec: None, armed: None, rules: vec![], memory: Memory::default(),
            drafted: None, unseen: false, parser: Parser::default(), next_id: 0, free: false, acted: false, ended: true, dirty: false, news: false, changed_at: 0, acted_at: 0, sent_at: 0,
            next: Next::Now, gap: GAP_MIN, got: 0, ran: 0, pending: vec![], fresh_slot: true, frame: 0, rules_from: 0, startled: None, doubted: 0,
            wrote: vec![], prev: vec![], same: 0, calm: 0, wary: false, judged: false, refused: 0, allowed: false, user_at: 0 }
    }

    pub fn step(&mut self, ev: Event, now: Ms) -> Vec<Effect> {
        let mut out = vec![];
        self.on(ev, now, &mut out);
        self.pump(now, &mut out);
        out
    }

    /// Voids everything in flight. `why` is told to the model on its next turn.
    fn cancel(&mut self, why: Option<String>, now: Ms, out: &mut Vec<Effect>) {
        self.epoch += 1;
        out.push(Effect::Epoch(self.epoch));
        for i in 0..2 { if self.slots[i].st == St::Busy { self.slots[i].st = St::Drain; self.slots[i].since = now; out.push(Effect::Interrupt(i)) } }
        self.queue.clear();
        self.parser.reset();
        // Whatever interrupted the turn changed the situation, so earlier repeats no longer count.
        (self.wrote, self.prev, self.same, self.wary, self.judged) = (vec![], vec![], 0, false, true);
        if self.armed.take().is_some() { out.push(Effect::Disarm) }
        if self.drop_rules(out) && why.is_some() { self.pending.push("your rules were switched off; write them again if you still need them".into()) }
        // An injection already handed to the actuator stays in `exec` until it reports back: it may be releasing a button.
        // Nobody can say yet whether it went through, so the model must hear that it may have, or it would do it twice.
        let told = why.is_some();
        self.pending.extend(why);
        match &self.exec {
            Some((a, Phase::Injecting)) => if a.rule == 0 && !a.reflex && told {
                let s = a.action.encode(); self.acted = true;
                self.pending.push(format!("\"{s}\" had already started and may have gone through. Check the picture before you do it again"));
                self.memory.recent.push_back(format!("{s} (may have gone through)"));
            },
            _ => self.exec = None,
        }
        self.ended = true;
        // Give what was just done a moment to show, or the next picture is of the past.
        self.next = if self.acted { Next::Settle } else { Next::Now };
        self.gap = GAP_MIN;
    }

    fn on(&mut self, ev: Event, now: Ms, out: &mut Vec<Effect>) {
        use Event::*;
        match ev {
            Prepare => if self.slots[self.active].st == St::Cold { self.spawn(self.active, now, out) },
            Draft(t) => match self.drafted.take() {
                // The same sentence with more words: the model hears them on its next look, and nothing it is doing stops.
                Some((old, task)) if extends(&t, &old) && matches!(self.mode, Mode::Run | Mode::Ask | Mode::Confirm(_)) => {
                    if task { self.memory.task = t.clone(); self.pending.retain(|p| !p.starts_with("TASK: ")); self.pending.push(format!("TASK: {t}")) }
                    else {
                        for s in self.memory.standing.iter_mut() { if *s == old { *s = t.clone() } }
                        self.pending.retain(|p| *p != format!("USER: {old}")); self.pending.push(format!("USER: {t}"));
                    }
                    self.unseen = true;
                    self.drafted = Some((t, task));
                }
                // The speech service changed earlier words of the task: the model goes on with the new words, and hears
                // what already ran, since it may have run while the user was still talking.
                Some((_, true)) if matches!(self.mode, Mode::Run | Mode::Ask | Mode::Confirm(_)) => {
                    self.memory.task = t.clone();
                    self.pending.retain(|p| !p.starts_with("TASK: "));
                    self.pending.push(format!("TASK: {t}"));
                    self.cancel(Some("the user's words changed; TASK is what they said".into()), now, out);
                    self.mode = Mode::Run;
                    self.unseen = true;
                    self.drafted = Some((t, true));
                }
                // A new sentence: start from these words.
                prev => {
                    let task = match prev {
                        Some((old, task)) => { self.memory.standing.retain(|s| *s != old); self.pending.retain(|p| *p != format!("USER: {old}")); task }
                        None => matches!(self.mode, Mode::Idle | Mode::Stop),
                    };
                    self.on(if task { Task(t.clone()) } else { Steer(t.clone()) }, now, out);
                    self.drafted = Some((t, task));
                }
            },
            Commit => self.drafted = None,
            Task(t) => {
                if self.mode != Mode::Idle { self.cancel(None, now, out) }
                self.memory = Memory { task: t.clone(), ..Default::default() };
                self.pending = vec![format!("TASK: {t}")];
                self.fresh_slot = false; // the task line itself is the whole context
                self.doubted = 0;
                self.refused = 0;
                (self.mode, self.next, self.ended, self.got, self.ran) = (Mode::Run, Next::Now, true, 0, 0);
                out.push(Effect::Halt(false));
            }
            Steer(t) if matches!(self.mode, Mode::Idle | Mode::Stop) => self.on(Task(t), now, out),
            Steer(t) => if { self.refused = 0; matches!(self.mode, Mode::Run | Mode::Ask | Mode::Confirm(_) | Mode::Takeover) } {
                self.memory.standing.push(t.clone());
                self.cancel(Some(format!("USER: {t}")), now, out);
                self.mode = Mode::Run;
            },
            // The user's own mouse or keys: step aside at once, and carry on by ourselves once they have been still for HANDBACK.
            UserInput => if matches!(self.mode, Mode::Run | Mode::Ask | Mode::Confirm(_)) {
                self.cancel(Some("the user took the mouse or keyboard, then handed it back".into()), now, out);
                self.drafted = None;
                self.mode = Mode::Takeover;
                self.user_at = now;
            } else if self.mode == Mode::Takeover { self.user_at = now },
            Resume => if self.mode == Mode::Takeover { self.mode = Mode::Run; self.next = Next::Now },
            Stop => { self.drafted = None; self.cancel(None, now, out); self.mode = Mode::Stop; self.pending.clear(); out.push(Effect::Halt(true)) }
            Yes(id) => if self.mode == Mode::Confirm(id) {
                if let Some((a, p @ Phase::Confirming)) = &mut self.exec { if a.id == id && a.epoch == self.epoch { *p = Phase::Injecting; let a = a.clone(); self.got_through(&a); out.push(Effect::Inject(a)) } }
                self.mode = Mode::Run;
            },
            No(id) => if self.mode == Mode::Confirm(id) { self.cancel(Some("the user said no to your last action".into()), now, out); self.mode = Mode::Run },
            Changed => { self.dirty = true; self.changed_at = now; self.stirred() }
            News => { self.news = true; self.dirty = true; self.stirred() }
            // Rules, a reflex and `free` all mean that large changes are expected.
            Surprise { late } => if { self.stirred(); self.mode == Mode::Run && !self.free && self.rules.is_empty() && self.armed.is_none() } {
                let lines = self.exec.is_some() || !self.queue.is_empty();
                let thinking = self.slots[self.active].st == St::Busy && self.slots[self.active].epoch == self.epoch;
                if lines { self.cancel(Some(format!("did {}/{}: something new appeared on the screen, so the rest of your lines did not run. Deal with it first if it is in the way, then carry on from where you stopped", self.ran, self.got)), now, out) }
                // Thinking is interrupted at most once in five seconds, so a restless screen cannot stop all work.
                else if late && thinking && self.startled.is_none_or(|t| now >= t + CALM) { self.startled = Some(now); self.cancel(Some("something new appeared on the screen while you were thinking; this is the picture now".into()), now, out) }
                else if late && self.ended && matches!(self.next, Next::At(t) | Next::Until(t) if t > now + 700) { self.pending.push("something new appeared on the screen, so your wait ended early".into()); self.next = Next::Now }
            },
            Warm(i) => if self.slots[i].st == St::Warming { self.slots[i].st = St::Ready; self.slots[i].since = now },
            Delta(i, b) => {
                self.slots[i].since = now;
                if self.slots[i].st == St::Busy && self.slots[i].epoch == self.epoch {
                    let lines = self.parser.feed(&b);
                    self.take(i, lines, now, out);
                }
            }
            End(i, normal) => match self.slots[i].st {
                St::Busy => {
                    self.slots[i].st = St::Ready;
                    if self.slots[i].epoch == self.epoch {
                        let tail = self.parser.finish(normal);
                        self.ended = true;
                        if !normal { self.pending.push("your reply was cut off; its last unfinished line did not run".into()) }
                        self.take(i, tail.into_iter().collect(), now, out);
                        self.judge(now, out);
                        if self.got == 0 { self.next = Next::Change }
                    }
                }
                St::Drain => self.slots[i].st = St::Ready,
                _ => {}
            },
            Dead(i) => self.lost(i, now, out),
            Checked { act, fresh, verdict } => {
                let Some((a, Phase::Checking)) = &self.exec else { return };
                if a.id != act || a.epoch != self.epoch { return }
                let a = a.clone();
                if !fresh && !a.free { let s = format!("did {}/{} stale: the screen changed under \"{}\"", self.ran, self.got, a.action.encode()); return self.cancel(Some(s), now, out) }
                match verdict {
                    Verdict::Allow => { self.got_through(&a); out.push(Effect::Inject(a.clone())); self.exec = Some((a, Phase::Injecting)) }
                    Verdict::Confirm(l) => { self.mode = Mode::Confirm(a.id); out.push(Effect::AskConfirm(a.id, l)); self.exec = Some((a, Phase::Confirming)) }
                    Verdict::Refuse(w) => {
                        self.cancel(Some(format!("refused \"{}\": {w}", a.action.encode())), now, out);
                        // A refusal ends the turn, so a turn with a refusal and nothing allowed had every action refused.
                        if a.rule == 0 && !a.reflex && !self.allowed {
                            self.refused += 1;
                            if self.refused >= REFUSED_MAX { self.stuck("every action was refused", now, out) }
                        }
                    }
                }
            }
            Done(id) => if matches!(&self.exec, Some((a, Phase::Injecting)) if a.id == id) {
                let (a, _) = self.exec.take().unwrap();
                if a.epoch == self.epoch && !a.reflex { self.ran += 1; self.acted = true; self.gap = GAP_MIN; self.log(&a.action) }
                if a.rule == 0 { self.acted_at = now }
                if a.epoch == self.epoch { if let Some(i) = self.rules.iter().position(|r| r.id == a.rule && r.once) {
                    self.rules.remove(i);
                    self.pending.push(format!("rule done: {}", a.action.encode()));
                    self.next = Next::Now;
                } }
            },
            Reflex { epoch, at } => if self.mode == Mode::Run && self.armed == Some(epoch) && epoch == self.epoch && self.exec.is_none() && self.queue.is_empty() {
                let a = self.act(Action::Click(at, 1), true);
                out.push(Effect::Check(a.clone()));
                self.exec = Some((a, Phase::Checking));
            },
            // A rule may act only between the model's own lines, and only if it is still switched on.
            Fired { epoch, rule } => if self.mode == Mode::Run && epoch == self.epoch && self.exec.is_none() && self.queue.is_empty() {
                if let Some(r) = self.rules.iter_mut().find(|r| r.id == rule) {
                    r.fired += 1;
                    let action = r.act.clone();
                    let mut a = self.act(action, true); a.rule = rule;
                    out.push(Effect::Check(a.clone()));
                    self.exec = Some((a, Phase::Checking));
                }
            },
            RuleBad { rule, why } => if let Some(i) = self.rules.iter().position(|r| r.id == rule) { self.rules.remove(i); self.pending.push(format!("a rule could not be used: {why}")); self.next = Next::Now },
            ReflexOver { epoch, fired } => if self.armed == Some(epoch) { self.armed = None; self.pending.push(format!("reflex over: fired {fired}")); self.next = Next::Now },
            Until => if matches!(self.next, Next::Until(_)) { self.next = Next::Now },
            Tick => { if self.mode == Mode::Takeover && now.saturating_sub(self.user_at) >= HANDBACK { self.mode = Mode::Run; self.next = Next::Now }
              if now.saturating_sub(self.sent_at) > RULE_MAX && self.drop_rules(out) { self.pending.push("your rules stopped: too long since your last look".into()); self.next = Next::Now }
              for i in 0..2 {
                let s = &self.slots[i];
                let age = now.saturating_sub(s.since);
                if (s.st == St::Drain && age > DRAIN_MAX) || (s.st == St::Busy && age > SILENT_MAX) || (s.st == St::Warming && age > WARM_MAX) { out.push(Effect::Kill(i)); self.lost(i, now, out) }
            } },
        }
    }

    fn drop_rules(&mut self, out: &mut Vec<Effect>) -> bool { let any = !self.rules.is_empty(); if any { self.rules.clear(); out.push(Effect::DropRules) } any }

    fn lost(&mut self, i: usize, now: Ms, out: &mut Vec<Effect>) {
        let live = self.slots[i].st == St::Busy && self.slots[i].epoch == self.epoch;
        self.slots[i] = Slot { st: St::Cold, epoch: 0, used: 0, since: now };
        if live { self.cancel(Some("the connection dropped mid-reply".into()), now, out) }
        if i == self.active { self.fresh_slot = true; if self.slots[1 - i].st == St::Ready { self.active = 1 - i } }
    }

    fn act(&mut self, action: Action, reflex: bool) -> Act {
        self.next_id += 1;
        Act { id: self.next_id, epoch: self.epoch, action, free: self.free || reflex, reflex, rule: 0 }
    }

    fn take(&mut self, slot: usize, lines: Vec<Line>, now: Ms, out: &mut Vec<Effect>) {
        for l in lines {
            match l {
                Line::Bad(s) => return self.cancel(Some(format!("did {}/{} bad \"{s}\"", self.ran, self.got + 1)), now, out),
                Line::Prose => {}
                Line::Act(a) => {
                    // A line that differs from last time is a new attempt, so it runs as usual.
                    if self.wary && self.prev.get(self.wrote.len()) != Some(&a) { self.wary = false }
                    self.wrote.push(a.clone());
                    if a == Action::Free { self.free = true; continue }
                    let y = a.yields();
                    self.got += 1;
                    let a = self.act(a, false);
                    self.queue.push_back(a);
                    if y { // nothing after a yield counts
                        self.parser.reset();
                        self.ended = true;
                        if self.slots[slot].st == St::Busy { self.slots[slot].st = St::Drain; self.slots[slot].since = now; out.push(Effect::Interrupt(slot)) }
                        return self.judge(now, out);
                    }
                }
            }
        }
    }

    /// The screen moved: repeats from before this are not stuck.
    fn stirred(&mut self) { self.calm = 0; self.wary = false }

    fn got_through(&mut self, a: &Act) { if a.rule == 0 && !a.reflex { (self.allowed, self.refused) = (true, 0) } }

    /// The model has written all of this turn's lines. Compares them with the last turn's.
    fn judge(&mut self, now: Ms, out: &mut Vec<Effect>) {
        if std::mem::replace(&mut self.judged, true) { return }
        let wrote = std::mem::take(&mut self.wrote);
        // Only turns that touch the computer count. Waiting, watching, rules and reflexes are allowed to repeat.
        let counts = wrote.iter().any(|a| a.is_input()) && !wrote.iter().any(|a| matches!(a, Action::When { .. } | Action::Hit { .. })) && self.rules.is_empty() && self.armed.is_none();
        let again = counts && wrote == self.prev;
        self.same = if again { self.same.saturating_add(1).min(3) } else { 0 };
        // Still wary means: warned after two turns that changed nothing, nothing has changed since, and every line came back the same.
        if std::mem::replace(&mut self.wary, false) && again { return self.stuck("the same actions changed nothing three times", now, out) }
        self.prev = if counts { wrote } else { vec![] };
    }

    /// Ends the task without claiming success. Nothing that was waiting runs.
    fn stuck(&mut self, why: &str, now: Ms, out: &mut Vec<Effect>) {
        self.cancel(None, now, out);
        self.mode = Mode::Idle;
        self.pending.clear();
        out.push(Effect::Stuck(why.into()));
    }

    fn log(&mut self, a: &Action) { self.memory.recent.push_back(a.encode()); if self.memory.recent.len() > 10 { self.memory.recent.pop_front(); } }

    /// Starts whatever can start now: the next action, a new turn, or a standby session.
    fn pump(&mut self, now: Ms, out: &mut Vec<Effect>) {
        while self.mode == Mode::Run && self.exec.is_none() && !self.wary {
            let Some(a) = self.queue.pop_front() else { break };
            debug_assert_eq!(a.epoch, self.epoch);
            if a.action.is_input() { out.push(Effect::Check(a.clone())); self.exec = Some((a, Phase::Checking)); break }
            self.ran += 1;
            match a.action.clone() {
                Action::Look(p) => { out.push(Effect::Look(p)); self.next = Next::Now }
                Action::Wait(None) => { self.next = Next::Change; if !self.acted { self.gap = (self.gap * 2).min(self.cfg.gap_max) } }
                Action::Wait(Some(n)) => self.next = Next::At(now + n as Ms),
                Action::Until(p, n) => { out.push(Effect::WatchUntil(p, n)); self.next = Next::Until(now + n as Ms) }
                Action::Ask(t) => { self.memory.recent.push_back(format!("ask {t}")); self.mode = Mode::Ask; out.push(Effect::Ask(t)) }
                // The user said more after this turn was sent: the model must read it before it can be done.
                Action::Done(_) if self.unseen => { self.ran -= 1; self.got -= 1; self.next = Next::Now; self.pending.push("the user said more since your last look (see TASK). Do that too before you write done".into()) }
                // "Done" in the same reply as the last action is a guess: the result has not been seen yet. Look once before believing it.
                Action::Done(_) if self.acted && self.doubted < 2 => { self.doubted += 1; self.ran -= 1; self.got -= 1; self.next = Next::Settle; self.pending.push("you wrote done before seeing the result. If this picture shows that everything asked for worked, write done again. If not, fix it".into()) }
                Action::Done(t) => { self.mode = Mode::Idle; self.queue.clear(); self.drop_rules(out); if self.armed.take().is_some() { out.push(Effect::Disarm) } out.push(Effect::Finished(t)) }
                Action::Off => { self.drop_rules(out); if self.armed.take().is_some() { out.push(Effect::Disarm) } }
                // The first rule in a reply replaces the rules from earlier replies, so tuning them is one step.
                Action::When { once, act, .. } => {
                    if self.rules_from != self.frame { self.drop_rules(out); self.rules_from = self.frame }
                    if self.rules.len() < RULES { self.log(&a.action); self.rules.push(Rule { id: a.id, once, act: *act, fired: 0 }); out.push(Effect::Rule(a)) }
                }
                Action::Note(t) => self.memory.notes.push(t),
                h @ Action::Hit { .. } => { self.log(&h); self.armed = Some(self.epoch); out.push(Effect::Arm { epoch: self.epoch, action: h }) }
                a => out.push(Effect::Show(a)),
            }
        }
        if !matches!(self.mode, Mode::Run) { return }
        // Keep a standby session warming before the active one gets long.
        let (a, b) = (self.active, 1 - self.active);
        if self.cfg.rotate && self.slots[a].used >= self.cfg.warm_at && self.slots[b].st == St::Cold { self.spawn(b, now, out) }
        if self.slots[a].st == St::Cold { self.spawn(a, now, out) }
        if !self.due(now) { return }
        if self.slots[a].used >= self.cfg.retire_at && self.slots[b].st == St::Ready {
            out.push(Effect::Kill(a));
            self.slots[a] = Slot { st: St::Cold, epoch: 0, used: 0, since: now };
            self.active = b;
            self.fresh_slot = true;
        }
        let a = self.active;
        if self.slots[a].st != St::Ready { return }
        self.frame += 1;
        let mut st = format!("f{}", self.frame);
        if self.got > 0 && !self.pending.iter().any(|p| p.starts_with("did ")) { st += &format!(" did {}/{}", self.ran, self.got) }
        if !self.rules.is_empty() { st += &format!("\nrules on: {}", self.rules.iter().map(|r| format!("{} fired {}", r.act.encode(), r.fired)).collect::<Vec<_>>().join(", ")) }
        // Two turns in a row wrote the same lines and nothing on the screen changed since the first of them.
        if self.same >= 1 && self.calm >= 2 { self.wary = true; st += "\nYou wrote the same lines twice and nothing on the screen changed. Try something different: if the same lines come a third time, they will not run and the task will end as stuck." }
        self.calm = (self.calm + 1).min(3);
        (self.judged, self.allowed) = (false, false);
        let whole = self.fresh_slot || self.cfg.stateless;
        for p in self.pending.drain(..) { if !(whole && p.starts_with("TASK: ")) { st += "\n"; st += &p } }
        if whole { st = format!("{}\n{st}", self.handoff()) }
        self.slots[a] = Slot { st: St::Busy, epoch: self.epoch, used: self.slots[a].used + 1, since: now };
        (self.news, self.unseen) = (false, false);
        (self.fresh_slot, self.dirty, self.free, self.acted, self.ended, self.got, self.ran, self.sent_at, self.next) = (false, false, false, false, false, 0, 0, now, Next::Settle);
        out.push(Effect::Send { slot: a, epoch: self.epoch, status: st });
    }

    fn spawn(&mut self, i: usize, now: Ms, out: &mut Vec<Effect>) {
        self.slots[i] = Slot { st: St::Warming, epoch: 0, used: 0, since: now };
        out.push(Effect::Spawn(i, self.handoff()));
    }

    pub fn handoff(&self) -> String {
        let m = &self.memory;
        let mut s = format!("TASK: {}", m.task);
        for t in &m.standing { s += &format!("\nUSER (earlier): {t}") }
        for t in &m.notes { s += &format!("\nYOUR NOTE: {t}") }
        if !m.recent.is_empty() { s += &format!("\nRECENT ACTIONS: {}", m.recent.iter().cloned().collect::<Vec<_>>().join(" | ")) }
        s
    }

    /// Is it time to show the model the screen again?
    fn due(&self, now: Ms) -> bool {
        if !self.ended || self.exec.is_some() || !self.queue.is_empty() { return false }
        if self.next == Next::Now { return true }
        if self.armed.is_some() { return false } // local code is handling the screen until the reflex ends
        let reacted = !self.acted || self.changed_at > self.acted_at;
        let quiet = reacted && now.saturating_sub(self.changed_at) >= QUIET || now.saturating_sub(self.acted_at) >= QUIET_MAX;
        match self.next {
            Next::Now => true,
            Next::Settle => quiet,
            // Small or ordinary movement can wait a few seconds; news cannot. Constant movement elsewhere must not hold news back.
            Next::Change => self.acted && now.saturating_sub(self.acted_at) >= CHECK || self.news && now.saturating_sub(self.sent_at) >= (if self.rules.is_empty() { GAP_MIN } else { RULE_GAP }) || quiet && self.dirty && now.saturating_sub(self.sent_at) >= self.gap.max(MURMUR) || now.saturating_sub(self.sent_at) >= if self.rules.is_empty() && self.armed.is_none() { POKE_IDLE } else { POKE },
            Next::At(t) | Next::Until(t) => now >= t,
        }
    }
    pub fn can_send(&self, now: Ms) -> bool { self.mode == Mode::Run && self.slots[self.active].st == St::Ready && self.due(now) }
}
