"""Plants one bug at a time in the scheduler and confirms the checker catches it. Works on a copy."""
import subprocess, shutil, pathlib, os, sys
root = pathlib.Path(__file__).parent.parent; tmp = root/'target/mutants'
shutil.rmtree(tmp, ignore_errors=True); tmp.mkdir(parents=True)
for f in ('src','tests','ears'): shutil.copytree(root/f, tmp/f, ignore=shutil.ignore_patterns('.venv','__pycache__'))
for f in ('Cargo.toml','Cargo.lock'): shutil.copy(root/f, tmp/f)
if (root/'build.rs').exists(): shutil.copy(root/'build.rs', tmp); shutil.copytree(root/'mac', tmp/'mac')
src = (root/'src/sched.rs').read_text()
M = [
 ('runs on a changed screen', 'if !fresh && !a.free {', 'if false {'),
 ('skips the confirm box', "Verdict::Confirm(l) => { self.mode = Mode::Confirm(a.id); out.push(Effect::AskConfirm(a.id, l)); self.exec = Some((a, Phase::Confirming)) }", "Verdict::Confirm(_) => { out.push(Effect::Inject(a.clone())); self.exec = Some((a, Phase::Injecting)) }"),
 ('ignores the user taking over', '(self.mode, self.took_at) = (Mode::Takeover, now);\n', 'self.took_at = now;\n'),
 ('takeover does not cancel', 'self.cancel(Some("the user took the mouse or keyboard, then handed it back".into()), now, out);', ''),
 ('stop does not stick', 'self.mode = Mode::Stop;', ''),
 ('reflex survives a cancel', 'if self.armed.take().is_some() { out.push(Effect::Disarm) }\n        if self.drop', 'if self.drop'),
 ('forgets an injection in flight', '            _ => self.exec = None,\n        }\n        self.ended', '            _ => {}\n        }\n        self.exec = None;\n        self.ended'),
 ('queue survives a cancel', 'self.queue.clear();\n        self.parser', 'self.parser'),
 ('looks while acting', 'if !self.ended || self.exec.is_some() ||', 'if !self.ended ||'),
 ('sends to a draining session', 'if self.slots[a].st != St::Ready { return }', 'if !matches!(self.slots[a].st, St::Ready | St::Drain) { return }'),
 ('acts before the sentence is finished', '&& self.exec.is_none() && !self.held && !self.wary {', '&& self.exec.is_none() && !self.wary {'),
 ('any yes approves', ('Yes(id) => if self.mode == Mode::Confirm(id) {', 'if a.id == id && a.epoch == self.epoch { *p'), ('Yes(_) => if matches!(self.mode, Mode::Confirm(_)) {', 'if true { *p')),
 ('late reflex accepted', 'self.armed == Some(epoch) && epoch == self.epoch &&', ''),
 ('drained session never recovers', 'St::Drain => self.slots[i].st = St::Ready,', 'St::Drain => {}'),
 ('rules survive a cancel', 'if self.drop_rules(out) && why.is_some()', 'if false'),
 ('a switched-off rule still fires', 'if self.mode == Mode::Run && epoch == self.epoch && !self.held && self.exec.is_none() && self.queue.is_empty() {\n                if let Some(r) = self.rules.iter_mut().find(|r| r.id == rule) {\n                    r.fired += 1;\n                    let action = r.act.clone();', 'if self.exec.is_none() {\n                { let action = self.rules.first().map_or(Action::Click(crate::grammar::P { x: 1, y: 1 }, 1), |r| r.act.clone());'),
 ('a one-time rule fires again', 'self.rules.remove(i);\n                    self.pending.push(format!("rule done', 'self.pending.push(format!("rule done'),
 ('rules run on with nobody looking', 'if now.saturating_sub(self.sent_at) > RULE_MAX && self.drop_rules(out)', 'if false'),
 ('keeps typing into a pop-up', 'if lines { self.cancel(', 'if false { self.cancel('),
 ('believes done without looking', 'Action::Done(_) if self.acted && self.doubted < 2 =>', 'Action::Done(_) if false =>'),
 ('skips a repeat after the screen changed', 'fn stirred(&mut self) { self.calm = 0; self.wary = false }', 'fn stirred(&mut self) {}'),
 ('runs the third blind repeat', 'return self.stuck("the same actions changed nothing three times", now, out)', 'return'),
 ('held repeats run before they are judged', '&& !self.held && !self.wary {', '&& !self.held {'),
 ('refusals never stop the run', 'if self.refused >= REFUSED_MAX {', 'if false {'),
 ('keeps going after it is stuck', 'self.mode = Mode::Idle;\n        self.pending.clear();', 'self.pending.clear();'),
 ('an action that ran is reported as not run', 'self.pending.push(format!("\\"{s}\\" had already started', 'drop(format!("\\"{s}\\" had already started'),
]
missed = []
env = dict(os.environ, NG_DEPTH=os.environ.get('NG_DEPTH', '6'), CARGO_TARGET_DIR=str(root/'target/mut-build'))
for name, a, b in M:
    bad = src
    for x, y in zip(*((a, b) if isinstance(a, tuple) else ((a,), (b,)))):
        assert src.count(x) == 1, (name, src.count(x)); bad = bad.replace(x, y)
    (tmp/'src/sched.rs').write_text(bad)
    r = subprocess.run(['cargo','test','--release','--test','checker'], cwd=tmp, env=env, capture_output=True, text=True)
    if 'could not compile' in r.stderr: sys.exit(f'{name}: does not compile\n{r.stderr[-800:]}')
    why = next((l for l in (r.stdout).splitlines() if l.startswith(('I','J','sent','looked','checked a','stuck','no order'))), '')[:110]
    print('caught' if r.returncode else 'MISSED', '-', name, '-', why)
    if not r.returncode: missed.append(name)
sys.exit(bool(missed))
