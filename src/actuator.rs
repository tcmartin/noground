//! Turns one action into raw mouse and keyboard events, and posts them while checking that the user has not taken over.

use crate::{grammar::{Action, Chord}, vision::Pt};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};

#[derive(Clone, Debug, PartialEq)]
pub enum Raw { Move(Pt, bool), Down(Pt, u8, u8), Up(Pt, u8, u8), Scroll(Pt, i32, i32), Key { chord: Chord, down: bool }, Text(String), Front(String), Sleep(u64) }

/// Published by the scheduler and by the thread that watches the user. An older epoch means "do not post".
#[derive(Default)]
pub struct Gate { pub epoch: AtomicU32, pub halt: AtomicBool }

pub const LEFT: u8 = 0;
pub const RIGHT: u8 = 1;

/// `at` turns an image point into a screen point (in points). Everything was checked beforehand.
pub fn plan(a: &Action, pts: &[Pt], hold_ms: u64) -> Vec<Raw> {
    use Raw::*;
    let p = pts.first().copied().unwrap_or(Pt { x: 0.0, y: 0.0 });
    let click = |b: u8, n: u8| vec![Down(p, b, n), Sleep(hold_ms), Up(p, b, n)];
    let mut v = vec![];
    match a {
        Action::Front(n) => v.push(Front(n.clone())),
        Action::Name(_) => { v.push(Move(p, false)); v.extend(click(LEFT, 1)) }
        Action::Click(_, n) => { v.push(Move(p, false)); for i in 0..*n { if i > 0 { v.push(Sleep(hold_ms)) } v.extend(click(LEFT, 1)) } }
        Action::Double(_) => { v.push(Move(p, false)); v.extend(click(LEFT, 1)); v.push(Sleep(30)); v.extend(click(LEFT, 2)) }
        Action::Right(_) => { v.push(Move(p, false)); v.extend(click(RIGHT, 1)) }
        Action::Move(_) => v.push(Move(p, false)),
        Action::Drag(_) => {
            v.extend([Move(p, false), Sleep(8), Down(p, LEFT, 1), Sleep(12)]);
            for w in pts.windows(2) {
                let n = ((w[1].x - w[0].x).hypot(w[1].y - w[0].y) / 12.0).ceil().clamp(2.0, 60.0) as usize;
                for i in 1..=n { let t = i as f64 / n as f64; v.extend([Move(Pt { x: w[0].x + (w[1].x - w[0].x) * t, y: w[0].y + (w[1].y - w[0].y) * t }, true), Sleep(2)]) }
            }
            v.extend([Sleep(12), Up(*pts.last().unwrap_or(&p), LEFT, 1)]);
        }
        Action::Scroll(_, dy, dx) => { v.push(Move(p, false)); let n = dy.abs().max(dx.abs()).clamp(1, 60); for i in 0..n { v.extend([Scroll(p, if i < dy.abs() { dy.signum() } else { 0 }, if i < dx.abs() { dx.signum() } else { 0 }), Sleep(6)]) } }
        Action::Keys(k) => for c in k { for _ in 0..c.times { v.push(Key { chord: c.clone(), down: true });
            // A long hold is many short waits, so letting go never has to wait for the end of it.
            if c.hold == 0 { v.push(Sleep(hold_ms)) } else { let mut left = c.hold as u64; while left > 0 { let n = left.min(10); v.push(Sleep(n)); left -= n } }
            v.extend([Key { chord: c.clone(), down: false }, Sleep(hold_ms)]) } },
        Action::Type(t) => {
            let key = |k: &str| Chord { cmd: false, ctrl: false, alt: false, shift: false, fun: false, key: k.into(), times: 1, hold: 0 };
            let mut run = String::new();
            let flush = |run: &mut String, v: &mut Vec<Raw>| if !run.is_empty() { v.extend([Text(std::mem::take(run)), Sleep(4)]) };
            for c in t.chars() {
                match c {
                    '\n' | '\t' => { flush(&mut run, &mut v); let k = key(if c == '\n' { "enter" } else { "tab" }); v.extend([Key { chord: k.clone(), down: true }, Sleep(hold_ms), Key { chord: k, down: false }, Sleep(hold_ms)]) }
                    c => { run.push(c); if run.chars().count() >= 8 { flush(&mut run, &mut v) } }
                }
            }
            flush(&mut run, &mut v);
        }
        _ => {}
    }
    v
}

/// Posts the events. Before every one it checks the gate; if the action is void it stops and lets go of anything it holds.
/// Returns true if everything was posted.
pub fn run(events: &[Raw], epoch: u32, gate: &Gate, post: &mut dyn FnMut(&Raw), sleep: &mut dyn FnMut(u64)) -> bool {
    let mut held: Vec<Raw> = vec![];
    for e in events {
        if gate.halt.load(SeqCst) || gate.epoch.load(SeqCst) != epoch { for h in held.iter().rev() { post(h) } return false }
        match e {
            Raw::Sleep(n) => { sleep(*n); continue }
            Raw::Down(p, b, n) => held.push(Raw::Up(*p, *b, *n)),
            Raw::Key { chord, down: true } => held.push(Raw::Key { chord: chord.clone(), down: false }),
            Raw::Up(_, b, _) => held.retain(|h| !matches!(h, Raw::Up(_, c, _) if c == b)),
            Raw::Key { chord, down: false } => held.retain(|h| !matches!(h, Raw::Key { chord: c, .. } if c == chord)),
            _ => {}
        }
        post(e);
    }
    true
}
