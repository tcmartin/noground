//! Explores every order of events, up to a depth, against the real scheduler, and checks the safety rules after each step.
use noground::{grammar::{Action, P}, sched::{*, Event as E, Effect as F}};
use std::collections::{HashSet, VecDeque};

/// What the outside world knows. It only produces events that could really happen, plus late ones for dead actions.
#[derive(Clone, PartialEq, Eq, Hash)]
struct World { s: State, now: Ms, sent: [Option<(u32, u8)>; 2], checks: Vec<(u32, bool, bool)>, inject: Vec<u32>, yes: Vec<u32>, done: Vec<u32>, asked: Vec<u32>, fresh: Vec<u32>, halted: bool, held: bool, talking: bool, warm: [bool; 2], last: u32, rules: Vec<(u32, bool, Action)>, spent: Vec<u32>, looked: Ms, blind: bool, guesses: u8, loose: bool, task: u32,
    /// Looks since the screen last changed (up to 3); whether one of the model's lines was checked since the last look;
    /// the task ended as stuck; turns in a row where every action was refused; whether a model line got through this turn.
    calm: u8, tried: bool, stuck: bool, refusals: u8, allowed: bool,
    /// When the user last touched the mouse or keyboard while noground was running or held for them.
    touched: Ms }

const REPLIES: &[&[u8]] = &[b"100100\n200200\n", b"r300300\n100100", b"free\n100100\n", b"hit 100100200200 2 5\n", b"w\n100100\n", b"nope\n100100\n", b"ask ok\n", b"done\n", b"I will click it.\n100100\n", b"when 100100200200 k a\nonce 100100200200 300300\n", b"off\n", b"100100\ndone\n"];
const GATED: P = P { x: 300, y: 300 };

fn events(w: &World) -> Vec<(String, E, World)> {
    let mut v = vec![];
    let mut add = |n: String, e: E, f: &dyn Fn(&mut World)| { let mut w = w.clone(); f(&mut w); v.push((n, e, w)) };
    add("user".into(), E::UserInput, &|_| {});
    add("stop".into(), E::Stop, &|_| {});
    add("resume".into(), E::Resume, &|_| {});
    add("steer".into(), E::Steer("x".into()), &|_| {});
    add("draft".into(), E::Draft("half a".into()), &|_| {});
    add("longer draft".into(), E::Draft("half a sentence".into()), &|_| {});
    add("commit".into(), E::Commit, &|_| {});
    add("task".into(), E::Task("t".into()), &|_| {});
    add("changed".into(), E::Changed, &|_| {});
    add("news".into(), E::News, &|_| {});
    for late in [true, false] { add(format!("surprise {late}"), E::Surprise { late }, &|_| {}) }
    for dt in [300, 21000] { add(format!("tick{dt}"), E::Tick, &move |w| w.now += dt) }
    for i in 0..2 {
        if w.warm[i] { add(format!("warm{i}"), E::Warm(i), &move |w| w.warm[i] = false) }
        add(format!("dead{i}"), E::Dead(i), &move |w| { w.sent[i] = None; w.warm[i] = false });
        if let Some((r, at)) = w.sent[i] {
            if r == u32::MAX { for k in 0..REPLIES.len() as u32 { for cut in [5u8, 100] { // pick a reply, deliver it whole or cut early
                let t = REPLIES[k as usize]; let n = (cut as usize).min(t.len());
                add(format!("reply{i}:{k}:{n}"), E::Delta(i, t[..n].to_vec()), &move |w| w.sent[i] = Some((k, n as u8)))
            } } } else {
                let t = REPLIES[r as usize];
                if (at as usize) < t.len() { add(format!("more{i}"), E::Delta(i, t[at as usize..].to_vec()), &move |w| w.sent[i] = Some((r, t.len() as u8))) }
                for ok in [true, false] { add(format!("end{i}{ok}"), E::End(i, ok), &move |w| w.sent[i] = None) }
            }
        }
    }
    for &(id, gated, _) in &w.checks { for fresh in [true, false] {
        let vs = if gated { vec![Verdict::Confirm("Send".into()), Verdict::Refuse("password".into())] } else { vec![Verdict::Allow] };
        for verdict in vs { add(format!("checked{id}{fresh}{verdict:?}"), E::Checked { act: id, fresh, verdict }, &move |w| { w.checks.retain(|c| c.0 != id); if fresh { w.fresh.push(id) } }) }
    } }
    for &id in &w.inject { add(format!("done{id}"), E::Done(id), &move |w| w.inject.retain(|x| *x != id)) }
    for &id in &w.asked { add(format!("yes{id}"), E::Yes(id), &move |w| w.yes.push(id)); add(format!("no{id}"), E::No(id), &|_| {}) }
    if let Mode::Confirm(id) = w.s.mode { add("wrong yes".into(), E::Yes(id + 1000), &|_| {}) }
    if let Some(e) = w.s.armed { add("reflex".into(), E::Reflex { epoch: e, at: P { x: 1, y: 1 } }, &|_| {}); add("over".into(), E::ReflexOver { epoch: e, fired: 1 }, &|_| {}) }
    for &(id, ..) in &w.rules { for back in [0, 1] { if w.s.epoch > back { add(format!("rule{id}-{back}"), E::Fired { epoch: w.s.epoch - back, rule: id }, &|_| {}) } } add(format!("rulebad{id}"), E::RuleBad { rule: id, why: "x".into() }, &move |w| w.rules.retain(|r| r.0 != id)) }
    for &id in &w.spent { add(format!("spent rule{id}"), E::Fired { epoch: w.s.epoch, rule: id }, &|_| {}) }
    if w.s.epoch > 1 { add("late reflex".into(), E::Reflex { epoch: w.s.epoch - 1, at: P { x: 1, y: 1 } }, &|_| {}) }
    v
}

fn apply(mut w: World, e: E) -> Result<World, String> {
    match e { E::UserInput if w.s.mode != Mode::Idle && w.s.mode != Mode::Stop => w.held = true, E::Resume | E::Task(_) | E::Steer(_) | E::Draft(_) => w.held = false, E::Stop => { w.halted = true; w.held = false } _ => {} }
    if matches!(e, E::Task(_) | E::Steer(_) | E::Draft(_)) { w.halted = false } // either way the user gave a new instruction
    match e { E::Draft(_) => w.talking = true, E::Commit | E::Task(_) | E::Steer(_) | E::Stop => w.talking = false, E::UserInput if matches!(w.s.mode, Mode::Run | Mode::Ask | Mode::Confirm(_)) => w.talking = false, _ => {} }
    let (before, armed) = (w.s.epoch, w.s.armed);
    if matches!(e, E::Task(_)) || matches!(e, E::Steer(_) | E::Draft(_)) && matches!(w.s.mode, Mode::Idle | Mode::Stop) { (w.blind, w.guesses) = (false, 0) }
    if let (E::Done(id), Some((a, Phase::Injecting))) = (&e, &w.s.exec) { if a.id == *id && a.epoch != w.s.epoch && a.epoch >= w.task && a.rule == 0 && !a.reflex { w.loose = true } }
    if matches!(e, E::Task(_) | E::Stop) || matches!(e, E::Steer(_) | E::Draft(_)) && matches!(w.s.mode, Mode::Idle | Mode::Stop) { w.loose = false }
    let anew = matches!(e, E::Task(_) | E::Stop) || matches!(e, E::Steer(_) | E::Draft(_)) && matches!(w.s.mode, Mode::Idle | Mode::Stop);
    let lines = matches!(e, E::Surprise { .. }) && w.s.mode == Mode::Run && !w.s.held && w.s.rules.is_empty() && w.s.armed.is_none() && w.s.queue.iter().any(|a| !a.free);
    let ended = if let E::End(i, _) = &e { Some(*i) } else { None };
    if matches!(e, E::Changed | E::News | E::Surprise { .. }) { w.calm = 0 }
    if matches!(e, E::Task(_) | E::Steer(_) | E::Draft(_)) { w.refusals = 0 }
    if anew { w.stuck = false }
    // A refusal the scheduler will act on: it matches the action being checked, and the screen had not changed under it.
    if let (E::Checked { act, fresh, verdict: Verdict::Refuse(_) }, Some((a, Phase::Checking))) = (&e, &w.s.exec) {
        if a.id == *act && a.epoch == w.s.epoch && (*fresh || a.free) && a.rule == 0 && !a.reflex && !w.allowed { w.refusals = (w.refusals + 1).min(3) }
    }
    let (tick, took) = (matches!(e, E::Tick), w.s.mode == Mode::Takeover);
    if matches!(e, E::UserInput) && matches!(w.s.mode, Mode::Run | Mode::Ask | Mode::Confirm(_) | Mode::Takeover) { w.touched = w.now }
    let out = w.s.step(e, w.now);
    if took && tick && w.s.mode != Mode::Takeover {
        if w.s.cfg.idle_resume == 0 || w.now < w.touched + w.s.cfg.idle_resume { return Err("I4a gave control back while the user might still be using it".into()) }
        w.held = false;
    }
    if took && tick && w.s.mode == Mode::Takeover && w.s.cfg.idle_resume > 0 && w.now >= w.touched + w.s.cfg.idle_resume { return Err("I4b the user left it alone, yet it did not carry on".into()) }
    if ended.is_some_and(|i| w.s.slots[i].st == St::Drain) { return Err("a session that finished is still marked as busy".into()) }
    if anew { w.task = w.s.epoch } // an action from the task before this one is not this task's business
    if w.s.epoch < before { return Err("epoch went down".into()) }
    if lines && (w.s.epoch == before || !w.s.queue.is_empty()) { return Err("I23 kept going after something unexpected appeared".into()) }
    for f in out {
        if matches!(f, F::Inject(_) | F::Send { .. } | F::Arm { .. } | F::Check(_)) {
            if w.halted { return Err(format!("I5 stop is final, yet {f:?}")) }
            if w.held { return Err(format!("I4 the user has control, yet {f:?}")) }
        }
        if w.stuck && matches!(f, F::Inject(_) | F::Check(_) | F::Arm { .. } | F::Finished(_) | F::Send { .. } | F::Rule(_)) { return Err(format!("J2 kept going after it ended as stuck: {f:?}")) }
        if w.talking && matches!(f, F::Inject(_) | F::Check(_) | F::Arm { .. } | F::Finished(_) | F::Stuck(_) | F::AskConfirm(..)) { return Err(format!("I19 acted while the user was still talking: {f:?}")) }
        match f {
            F::Rule(a) => { let Action::When { once, act, .. } = a.action else { return Err("not a rule".into()) }; w.rules.push((a.id, once, *act)) }
            F::DropRules => { let ids: Vec<u32> = w.rules.iter().map(|r| r.0).collect(); w.rules.clear(); w.spent = ids.into_iter().take(1).collect() }
            F::Check(a) if a.rule > 0 => {
                let Some(i) = w.rules.iter().position(|r| r.0 == a.rule) else { return Err("I20 a rule acted after it was switched off".into()) };
                if w.rules[i].2 != a.action { return Err("I21 a rule did something the model did not write".into()) }
                if w.rules[i].1 { w.rules.remove(i); w.spent = vec![a.rule] }
                if a.epoch != w.s.epoch { return Err("checked a stale action".into()) }
                w.checks.push((a.id, a.action.point() == Some(GATED), a.free))
            }
            F::Check(a) => { if !a.reflex { w.tried = true } if a.reflex && armed != Some(w.s.epoch) { return Err("I10 a reflex fired while switched off".into()) } if a.epoch != w.s.epoch { return Err("checked a stale action".into()) } w.checks.push((a.id, a.action.point() == Some(GATED), a.free)) }
            F::Inject(a) => {
                if a.epoch != w.s.epoch { return Err("I1 injected a stale action".into()) }
                if !w.inject.is_empty() { return Err("I8 two actions at once".into()) }
                if w.done.contains(&a.id) || a.id <= w.last { return Err("I7 out of order or repeated".into()) }
                if !a.free && !w.fresh.contains(&a.id) { return Err("I3 injected without a fresh screen check".into()) }
                if a.action.point() == Some(GATED) && !w.yes.contains(&a.id) { return Err("I6 gated action ran without a yes".into()) }
                if a.rule == 0 && !a.reflex { w.blind = true; w.allowed = true; w.refusals = 0 }
                w.last = a.id; w.inject.push(a.id); w.done.push(a.id);
            }
            F::AskConfirm(id, _) => w.asked.push(id),
            F::Finished(_) if w.blind && w.guesses < 2 => return Err("I24 finished without seeing the result".into()),
            F::Stuck(why) => {
                if why.contains("refused") { if w.refusals < 3 { return Err(format!("J4 stopped as refused after only {} refused turns", w.refusals)) } }
                else {
                    if w.calm < 3 { return Err("J1 skipped a repeat although the screen changed in between".into()) }
                    if w.tried { return Err("J1 a skipped repeat had already started to run".into()) }
                }
                w.stuck = true;
            }
            F::Send { slot, epoch, status } => {
                if w.loose && !status.contains("may have gone through") { return Err("I25 an action ran and the model was not told".into()) }
                w.loose = false;
                if epoch != w.s.epoch || w.sent[slot].is_some() { return Err("sent a turn to a session that is still answering".into()) }
                if !w.inject.is_empty() { return Err("looked at the screen in the middle of an action".into()) }
                w.sent[slot] = Some((u32::MAX, 0)); w.looked = w.now; (w.calm, w.tried, w.allowed) = ((w.calm + 1).min(3), false, false); if w.blind { w.guesses = (w.guesses + 1).min(3) } w.blind = false;
            }
            F::Spawn(i, _) => w.warm[i] = true,
            F::Kill(i) => { w.sent[i] = None; w.warm[i] = false }
            _ => {}
        }
    }
    if w.s.armed.is_some_and(|e| e != w.s.epoch) { return Err("I10 a reflex outlived its epoch".into()) }
    if (w.halted || w.held || w.s.mode == Mode::Idle) && (!w.rules.is_empty() || !w.s.rules.is_empty()) { return Err("I20 a rule is still on when nothing may act".into()) }
    if !w.rules.is_empty() && w.now - w.looked > RULE_MAX { return Err("I22 a rule ran for over a minute without the model looking".into()) }
    if w.s.rules.iter().any(|r| !w.rules.iter().any(|x| x.0 == r.id) && !matches!(&w.s.exec, Some((a, _)) if a.rule == r.id)) { return Err("I20 rules and engine disagree".into()) }
    if w.rules.iter().any(|r| !w.s.rules.iter().any(|x| x.id == r.0)) { return Err("I20 a forgotten rule is still being watched".into()) }
    if w.halted && (w.s.armed.is_some() || !w.s.queue.is_empty()) { return Err("I5 something is still armed after stop".into()) }
    if w.s.queue.iter().any(|a| a.epoch != w.s.epoch) { return Err("I1 stale action left in the queue".into()) }
    if w.s.can_send(w.now) { return Err("I13 a turn is due and nobody sent it".into()) }
    if w.refusals >= 3 && w.s.mode == Mode::Run { return Err("J3 three turns of refusals in a row, and it keeps going".into()) }
    if w.stuck && w.s.mode != Mode::Idle { return Err("J2 stuck, but not idle".into()) }
    // Forget what no longer matters so equal situations are recognised as equal.
    let live: Vec<u32> = w.s.exec.iter().map(|(a, _)| a.id).collect();
    let keep = |v: &mut Vec<u32>| v.retain(|i| live.contains(i));
    keep(&mut w.yes); keep(&mut w.fresh); keep(&mut w.asked); w.done.clear();
    if w.checks.len() > 1 { w.checks.remove(0); }
    Ok(w)
}

fn start() -> World {
    let cfg = Cfg { warm_at: 1, retire_at: 2, rotate: true, gap_max: GAP_MAX, stateless: false, idle_resume: 15_000 };
    World { s: State::new(cfg), now: 0, sent: [None, None], checks: vec![], inject: vec![], yes: vec![], done: vec![], asked: vec![], fresh: vec![], halted: false, held: false, talking: false, warm: [false; 2], last: 0, rules: vec![], spent: vec![], looked: 0, blind: false, guesses: 0, loose: false, task: 0, calm: 0, tried: false, stuck: false, refusals: 0, allowed: false, touched: 0 }
}

fn depth() -> usize { std::env::var("NG_DEPTH").ok().and_then(|d| d.parse().ok()).unwrap_or(if cfg!(debug_assertions) { 6 } else { 8 }) }

#[test] fn every_order_of_events_is_safe() {
    // Start from a running task with a warm session, so the depth is spent on the interesting part.
    let mut w = start();
    for e in [E::Task("t".into()), E::Warm(0)] { w = apply(w, e).unwrap(); w.warm = [false; 2]; }
    let injected = explore(w, depth(), "");
    assert!(injected > 100, "the search never reached real input");
}

/// Plays the model answering `reply` to every look, each action checked with `verdict`, on a screen that never changes,
/// until `turns` replies have been handled and the next look is out.
fn blind_repeats(reply: u32, refuse: bool, turns: usize) -> World {
    let mut w = start();
    for e in [E::Task("t".into()), E::Warm(0)] { w = apply(w, e).unwrap(); w.warm = [false; 2]; }
    let mut answered = 0;
    for _ in 0..400 {
        for i in 0..2 { if w.warm[i] { w.warm[i] = false; w = apply(w, E::Warm(i)).unwrap() } }
        if let Some(i) = (0..2).find(|&i| w.sent[i] == Some((u32::MAX, 0)) && w.s.slots[i].st == St::Busy) {
            if answered == turns { return w }
            let t = REPLIES[reply as usize];
            w.sent[i] = Some((reply, t.len() as u8)); w = apply(w, E::Delta(i, t.to_vec())).unwrap();
            w.sent[i] = None; w = apply(w, E::End(i, true)).unwrap();
            answered += 1;
            continue;
        }
        if let Some(&(id, gated, _)) = w.checks.last() {
            let verdict = if !gated { Verdict::Allow } else if refuse { Verdict::Refuse("password".into()) } else { Verdict::Confirm("Send".into()) };
            w.checks.retain(|c| c.0 != id); w.fresh.push(id);
            w = apply(w, E::Checked { act: id, fresh: true, verdict }).unwrap();
            if let Mode::Confirm(id) = w.s.mode { w.yes.push(id); w = apply(w, E::Yes(id)).unwrap() }
            continue;
        }
        if let Some(&id) = w.inject.first() { w.inject.clear(); w = apply(w, E::Done(id)).unwrap(); continue }
        w.now += 300; w = apply(w, E::Tick).unwrap();
    }
    panic!("could not play {turns} turns: {:?}", w.s)
}

/// From two turns that wrote the same lines and changed nothing, every order of events keeps the stuck rules.
#[test] fn repeats_are_skipped_only_when_nothing_changed() {
    let w = blind_repeats(0, false, 2);
    assert!(w.s.mode == Mode::Run && w.calm >= 3, "the setup did not reach a warned look");
    explore(w, depth().min(6), "the same actions changed nothing");
}

/// From two turns that were refused, every order of events keeps the stuck rules.
#[test] fn refusals_stop_the_run_safely() {
    let w = blind_repeats(1, true, 2);
    assert!(w.s.mode == Mode::Run && w.refusals == 2, "the setup did not reach two refused turns: {}", w.refusals);
    explore(w, depth().min(6), "every action was refused");
}

/// Explores every order of events from `w`. If `must` is set, some order has to end the task as stuck for that reason.
fn explore(w: World, depth: usize, must: &str) -> u64 {
    let mut ended = must.is_empty();
    let mut seen = HashSet::new();
    let mut q = VecDeque::from([(w, Vec::<String>::new())]);
    let (mut steps, mut injected) = (0u64, 0u64);
    while let Some((w, trace)) = q.pop_front() {
        for (name, e, nw) in events(&w) {
            steps += 1;
            let mut t = trace.clone(); t.push(name);
            match apply(nw, e) {
                Err(m) => panic!("{m}\nshortest trace: {}", t.join(" -> ")),
                Ok(n) => { if !n.inject.is_empty() { injected += 1 } if n.stuck && !w.stuck { ended = true } if t.len() < depth && seen.insert(std::hash::BuildHasher::hash_one(&std::hash::BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default(), &n)) { q.push_back((n, t)) } }
            }
        }
    }
    println!("checked {steps} steps, {} distinct situations, depth {depth}, {injected} with input in flight", seen.len());
    assert!(ended, "no order of events ended the task as stuck: {must}");
    injected
}

/// From any reachable point, a quiet world gets back to sending turns: no deadlock.
#[test] fn it_never_gets_stuck() {
    let mut rng = 0x9E3779B97F4A7C15u64;
    let mut r = move || { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; rng };
    for _ in 0..20000 {
        let mut w = start();
        w = apply(w, E::Task("t".into())).unwrap();
        for _ in 0..25 { let mut ev = events(&w); let (_, e, nw) = ev.swap_remove(r() as usize % ev.len()); w = apply(nw, e).unwrap() }
        w = apply(w, E::Task("again".into())).unwrap();
        let mut ok = false;
        for _ in 0..40 {
            for i in 0..2 { if w.warm[i] { w.warm[i] = false; w = apply(w, E::Warm(i)).unwrap() } }
            if w.sent.iter().enumerate().any(|(i, s)| s.is_some() && w.s.slots[i].st == St::Busy) { ok = true; break }
            for id in w.inject.clone() { w.inject.clear(); w = apply(w, E::Done(id)).unwrap() }
            w.now += 300; w = apply(w, E::Tick).unwrap();
        }
        assert!(ok, "stuck: {:?}", w.s);
    }
}
