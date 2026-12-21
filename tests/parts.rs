use noground::{backend::*, grammar::{Action, Line, Parser, P}, keyguard::*, safety::*, sched::Verdict, vision::*};
use proptest::prelude::*;
use serde_json::json;
use std::sync::{mpsc, Arc};

struct Img { w: usize, h: usize, px: Vec<u8> }
impl Img {
    fn new(w: usize, h: usize, c: [u8; 3]) -> Self { Img { w, h, px: [c[0], c[1], c[2], 255].repeat(w * h) } }
    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: [u8; 3]) { for j in y..y + h { for i in x..x + w { self.px[(j * self.w + i) * 4..][..3].copy_from_slice(&c) } } }
    fn disc(&mut self, cx: i32, cy: i32, r: i32, c: [u8; 3]) { for j in -r..=r { for i in -r..=r { if i * i + j * j <= r * r { let k = ((cy + j) as usize * self.w + (cx + i) as usize) * 4; self.px[k..k + 3].copy_from_slice(&c) } } } }
    fn frame(&self, t: u64) -> Frame { Frame { w: self.w, h: self.h, t, px: Arc::new(self.px.clone()) } }
}
const BG: [u8; 3] = [14, 11, 11];
const ORANGE: [u8; 3] = [0, 77, 255];
const BLUE: [u8; 3] = [230, 90, 20];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test] fn points_land_where_they_look(sw in 64usize..8000, sh in 64usize..6000, cx in 0.0..8000.0f64, cy in 0.0..6000.0f64, x in 0u16..1000, y in 0u16..1000) {
        let m = Map::layout(sw, sh, Pt { x: cx, y: cy });
        prop_assert!(m.w <= 999 && m.h <= 999 && m.src.x + m.src.w <= sw && m.src.y + m.src.h <= sh);
        if let Some(s) = m.to_screen(P { x, y }) {
            prop_assert!(s.x >= 0.0 && s.y >= 0.0 && s.x < sw as f64 && s.y < sh as f64);
            if (y as usize) < m.over.h { let b = m.to_overview(s); prop_assert!(b.x.abs_diff(x) <= 1 && b.y.abs_diff(y) <= 1) }
        } else { prop_assert!(y as usize >= m.over.h || x as usize >= m.over.w) }
    }
    #[test] fn no_key_ever_reaches_a_model(k in "[A-Z_]{1,24}", v in ".{0,20}") {
        let out = child_env([(k, v), ("OPENAI_API_KEY".into(), "x".into()), ("ANTHROPIC_API_KEY".into(), "x".into()), ("CLAUDE_CODE_OAUTH_TOKEN".into(), "x".into()), ("ANTHROPIC_BASE_URL".into(), "x".into()), ("HOME".into(), "/h".into())]);
        prop_assert!(out.iter().all(|(k, _)| !k.contains("KEY") && !k.contains("TOKEN") && !k.contains("SECRET") && !k.contains("ANTHROPIC") && !k.contains("OPENAI")));
        prop_assert!(out.iter().any(|(k, _)| k == "HOME"));
    }
}
#[test] fn retina_layout_matches_the_design() {
    let m = Map::layout(3024, 1964, Pt { x: 1512.0, y: 982.0 });
    assert_eq!((m.w, m.h, m.over.h), (768, 791, 499));
    assert_eq!(m.to_screen(P { x: 100, y: 500 }), None); // the gutter
    assert_eq!(m.to_screen(P { x: 0, y: 503 }), Some(Pt { x: m.src.x as f64 + 0.5, y: m.src.y as f64 + 0.5 }));
}
#[test] fn thousandths_cover_the_same_picture() {
    let mut m = Map::layout(1600, 900, Pt { x: 800.0, y: 450.0 }); m.thousandths = true;
    let q = m.to_screen(P { x: 500, y: (200 * 1000 / m.h) as u16 }).unwrap();
    assert!((q.x - 800.0).abs() < 3.0 && (q.y - 200.0 * 900.0 / m.over.h as f64).abs() < 5.0, "{q:?}");
    for x in [0, 999] { for y in [0, 999] { assert!(m.to_screen(P { x, y }).is_some(), "corner {x},{y}") } }
}
#[test] fn compose_shows_the_screen_and_a_sharp_crop() {
    let mut i = Img::new(3024, 1964, BG); i.rect(1500, 960, 40, 40, ORANGE);
    let f = i.frame(0); let m = Map::layout(f.w, f.h, Pt { x: 1520.0, y: 980.0 });
    let out = compose(&f, &m, None);
    let at = |p: P| { let k = (p.y as usize * m.w + p.x as usize) * 3; [out[k], out[k + 1], out[k + 2]] };
    assert_eq!(at(m.to_overview(Pt { x: 1520.0, y: 980.0 })), [255, 77, 0]);
    let crop = P { x: (1520 - m.src.x) as u16, y: (m.crop.y + 980 - m.src.y) as u16 };
    assert_eq!(at(crop), [255, 77, 0]);
    assert!(jpeg(&out, m.w, m.h).len() < 120_000);
}
#[test] fn guard_allows_only_what_the_model_saw() {
    let mut i = Img::new(800, 600, BG); i.rect(100, 100, 60, 30, ORANGE);
    let at = Pt { x: 130.0, y: 115.0 }; let far = Pt { x: 600.0, y: 400.0 };
    let mut g = Guard::new(i.frame(0), 1.0);
    assert_eq!(g.check(&i.frame(10), at), Fresh::Yes);
    let mut moved = Img::new(800, 600, BG); moved.rect(300, 300, 60, 30, ORANGE);
    assert_eq!(g.check(&moved.frame(20), at), Fresh::Stale, "the button is gone");
    assert_eq!(g.check(&moved.frame(20), far), Fresh::Yes, "nothing changed over there");
    // Our own click changes the button. Wait for it to settle, then accept the new look, then notice later changes.
    g.acted(at, 100); i.rect(100, 100, 60, 30, BLUE);
    assert_eq!(g.check(&i.frame(120), at), Fresh::Wait);
    assert_eq!(g.check(&i.frame(151), at), Fresh::Yes);
    assert_eq!(g.check(&moved.frame(400), at), Fresh::Stale);
}
#[test] fn video_strip_shows_motion_and_is_never_clickable() {
    let mut seen = std::collections::VecDeque::new();
    for i in 0..10usize { let mut s = Img::new(1600, 900, BG); s.rect(100 + i * 100, 400, 80, 80, ORANGE); seen.push_back(Thumb::of(&s.frame(1000 + i as u64 * 100))); }
    let now = 1950; let s = strip(&seen, now).expect("the screen was moving");
    assert_eq!(s.iter().map(|t| t.t).collect::<Vec<_>>(), [1000, 1300, 1600, 1800], "what was on screen 900, 600, 300 and 100 ms ago");
    assert!(strip(&seen, 5000).is_none(), "nothing moved lately");
    let f = Img::new(1600, 900, BG).frame(now); let mut m = Map::layout(1600, 900, Pt { x: 800.0, y: 450.0 });
    let (mut rgb, old) = (compose(&f, &m, None), m.h);
    assert!(add_strip(&mut rgb, &mut m, &s)); assert_eq!(rgb.len(), m.w * m.h * 3); assert!(m.h <= 999);
    for y in old..m.h { for x in (0..768).step_by(50) { assert_eq!(m.to_screen(P { x, y: y as u16 }), None) } }
    let orange_x = |i: usize| (0..192).find(|x| { let o = ((old + 4 + 49) * m.w + i * 192 + x + 2) * 3; rgb[o] > 200 && rgb[o + 1] < 120 }).expect("target visible in the strip");
    assert!(orange_x(0) < orange_x(1) && orange_x(1) < orange_x(2) && orange_x(2) < orange_x(3), "it moves to the right");
    // A screen too tall for the strip is left alone.
    let t = Img::new(900, 1600, BG).frame(0); let mut m = Map::layout(900, 1600, Pt { x: 1.0, y: 1.0 }); let mut rgb = compose(&t, &m, None); let n = rgb.len();
    let tall: Vec<_> = (0..4).map(|_| Thumb::of(&t)).collect(); assert!(!add_strip(&mut rgb, &mut m, &tall)); assert_eq!(rgb.len(), n);
}
#[test] fn follows_a_target_that_moved_but_never_guesses() {
    let mut a = Img::new(1600, 900, BG); a.disc(500, 400, 32, ORANGE); let a = a.frame(0); let p = Pt { x: 503.0, y: 396.0 };
    for (x, y) in [(560, 400), (500, 300), (731, 533), (333, 441), (505, 404)] {
        let mut b = Img::new(1600, 900, BG); b.disc(x, y, 32, ORANGE); let q = follow(&a, &b.frame(1), p, 1.0).expect("found");
        assert!((q.x - x as f64 - 3.0).hypot(q.y - y as f64 + 4.0) < 12.0, "{x},{y} gave {q:?}");
    }
    let mut two = Img::new(1600, 900, BG); two.disc(600, 400, 32, ORANGE); two.disc(400, 300, 32, ORANGE);
    assert_eq!(follow(&a, &two.frame(1), p, 1.0), None, "two lookalikes: ask the model again");
    assert_eq!(follow(&a, &Img::new(1600, 900, BG).frame(1), p, 1.0), None, "it is gone");
    let mut other = Img::new(1600, 900, BG); other.disc(560, 400, 32, BLUE);
    assert_eq!(follow(&a, &other.frame(1), p, 1.0), None, "a different thing appeared");
    // The button itself changed but everything around it stayed: the surroundings must not count as a match.
    let card = |c: [u8; 3]| { let mut i = Img::new(1600, 900, BG); for k in 0..6 { i.rect(430 + k * 26, 330, 12, 12, BLUE); i.rect(430 + k * 26, 470, 12, 12, BLUE) } i.rect(470, 385, 60, 30, c); i };
    assert_eq!(follow(&card(ORANGE).frame(0), &card([40, 180, 40]).frame(1), Pt { x: 500.0, y: 400.0 }, 1.0), None, "same place, different button");
    let mut far = Img::new(1600, 900, BG); far.disc(1300, 400, 32, ORANGE);
    assert_eq!(follow(&a, &far.frame(1), p, 1.0), None, "too far away to be sure");
}
#[test] fn small_flickers_are_not_worth_a_turn() {
    let a = Img::new(1512, 982, BG); let mut b = Img::new(1512, 982, BG); b.rect(500, 500, 2, 18, [255; 3]);
    assert!(!material_change(&a.frame(0), &b.frame(1)), "a caret");
    b.rect(500, 500, 120, 60, [255; 3]);
    assert!(material_change(&a.frame(0), &b.frame(1)), "a button");
}
#[test] fn reflex_finds_the_pattern_anywhere_and_ignores_decoys() {
    let mut i = Img::new(3024, 1964, BG); i.disc(700, 700, 64, ORANGE);
    let p = Pattern::new(&i.frame(0), Rect { x: 636, y: 636, w: 129, h: 129 }).unwrap();
    for (x, y) in [(90, 90), (1501, 977), (2900, 1850), (333, 1234)] {
        let mut j = Img::new(3024, 1964, BG); j.disc((x + 900) % 2800 + 100, 400, 64, BLUE); j.disc(x, y, 64, ORANGE);
        let f = j.frame(1); let t = std::time::Instant::now(); let r = p.find(&f).expect("found"); let ms = t.elapsed().as_secs_f64() * 1e3;
        assert!((r.x - x as f64).hypot(r.y - y as f64) < 20.0, "{x},{y} gave {r:?}");
        println!("find {ms:.1} ms");
        if !cfg!(debug_assertions) { assert!(ms < 25.0, "too slow: {ms}") }
    }
    let mut d = Img::new(3024, 1964, BG); d.disc(700, 700, 64, BLUE);
    assert_eq!(p.find(&d.frame(1)), None, "a decoy is not the target");
    assert_eq!(p.find(&Img::new(3024, 1964, BG).frame(1)), None, "an empty screen has no target");
    assert!(Pattern::new(&Img::new(800, 600, BG).frame(0), Rect { x: 0, y: 0, w: 50, h: 50 }).is_none(), "a blank patch is refused");
}
/// Regression, December 15: a still target was lost forever when it landed between the search's grid steps.
#[test] fn reflex_finds_every_pixel_alignment() {
    for (r, loose) in [(64, 0), (64, 14), (40, 5), (12, 2)] {
        let mut i = Img::new(1400, 900, BG); i.disc(503, 407, r, ORANGE);
        let side = (2 * (r + loose) + 1) as usize;
        let p = Pattern::new(&i.frame(0), Rect { x: (503 - r - loose) as usize, y: (407 - r - loose) as usize, w: side, h: side }).unwrap();
        let mut lost = vec![];
        for dy in 0..17 { for dx in 0..17 {
            let (x, y) = (300 + dx, 600 + dy); let mut j = Img::new(1400, 900, BG); j.disc(x, y, r, ORANGE); j.disc(1000, 200, r, BLUE);
            match p.find(&j.frame(1)) { Some(q) if (q.x - x as f64).hypot(q.y - y as f64) < (r as f64 / 2.0) => {} o => lost.push((dx, dy, o)) }
        } }
        assert!(lost.is_empty(), "radius {r}, {loose} px of slack: lost {} of 289, e.g. {:?}", lost.len(), &lost[..lost.len().min(3)]);
    }
}
fn act(s: &str) -> Action { match Parser::default().feed(format!("{s}\n").as_bytes()).remove(0) { Line::Act(a) => a, b => panic!("{b:?}") } }
#[test] fn risky_things_pause_and_ordinary_things_do_not() {
    let t = |app: &str, l: &str| Target { app: app.into(), role: "AXButton".into(), labels: vec![l.into()], ..Default::default() };
    let pol = Policy::default(); let ask = |a: &str, t: &Target| matches!(classify(&act(a), t, &pol), Verdict::Confirm(_));
    for l in ["Send", "Send ⌘↩", "Delete…", "Move to Trash", "Place Order", "Don’t Save", "Post", "Pay $4.00", "Log in"] { assert!(ask("100100", &t("X", l)), "{l}") }
    for l in ["Sender", "Cancel", "Compose", "Sort by date", "Postpone", "Display", "New Game", "Deleted items"] { assert!(!ask("100100", &t("X", l)), "{l}") }
    assert!(!ask("100100", &t("X", &"please send the report to Dana before you delete anything from the shared folder".repeat(2))), "long text is content");
    for (a, app) in [(r"t hello\n", "Messages"), ("k enter", "Slack"), ("k cmd+enter", "Safari"), ("k cmd+delete", "Finder")] { assert!(ask(a, &Target { app: app.into(), ..Default::default() }), "{a} in {app}") }
    for (a, app) in [("k enter", "Safari"), ("t hello", "Messages"), ("k tab", "Mail")] { assert!(!ask(a, &Target { app: app.into(), ..Default::default() }), "{a} in {app}") }
    // Seen live: a busy browser did not name its Send button in time, and the click went through.
    let quiet = Target { app: "Google Chrome".into(), silent: true, ..Default::default() };
    for a in ["300300", "d300300", "r300300", "g300300400400", "t hello"] { assert!(ask(a, &quiet), "{a} on something unknown") }
    for a in ["m300300", "s300300+3", "k tab"] { assert!(!ask(a, &quiet), "{a}") }
    assert!(ask("300300", &Target { labels: vec!["Send".into()], ..quiet.clone() })); assert!(!ask("300300", &Target { labels: vec!["Save draft".into()], ..quiet.clone() }));
    let pw = Target { secure_field: true, ..Default::default() };
    for a in ["t hunter2", "k h u n"] { assert!(matches!(classify(&act(a), &pw, &pol), Verdict::Refuse(_)), "{a}") }
    let only = Policy { apps: vec!["TextEdit".into()], strict: false, ask: true };
    assert!(matches!(classify(&act("100100"), &t("Safari", "x"), &only), Verdict::Confirm(_)));
    assert_eq!(classify(&act("100100"), &t("TextEdit", "x"), &only), Verdict::Allow);
}
#[test] fn nothing_waits_for_a_yes_unless_asked_to() {
    let t = |app: &str, l: &str| Target { app: app.into(), role: "AXButton".into(), labels: vec![l.into()], ..Default::default() };
    let free = Policy::default(); let ask = Policy { ask: true, ..Default::default() };
    // Risky buttons, chat Enter, unknown places: asked about only with --ask.
    for (a, tg) in [("100100", t("Mail", "Send")), (r"t hello\n", Target { app: "Messages".into(), ..Default::default() }), ("k cmd+w", t("Safari", "")), ("300300", Target { silent: true, ..Default::default() })] {
        assert_eq!(decide(&act(a), &tg, &free), Verdict::Allow, "{a}");
        assert!(matches!(decide(&act(a), &tg, &ask), Verdict::Confirm(_)), "{a} with --ask");
    }
    // Refusals stand either way.
    let pw = Target { secure_field: true, ..Default::default() };
    for p in [&free, &ask] {
        assert!(matches!(decide(&act("t hunter2"), &pw, p), Verdict::Refuse(_)));
        assert!(matches!(decide(&act("k cmd+ctrl+q"), &t("Finder", ""), p), Verdict::Refuse(_)));
    }
    // An app outside --apps is refused instead of asked about; inside it, all goes.
    let only = Policy { apps: vec!["TextEdit".into()], ..Default::default() };
    assert!(matches!(decide(&act("100100"), &t("Safari", "x"), &only), Verdict::Refuse(_)));
    assert_eq!(decide(&act("100100"), &t("TextEdit", "Delete"), &only), Verdict::Allow);
    assert_eq!(decide(&act("m100100"), &t("Safari", "x"), &only), Verdict::Allow);
}
#[test] fn only_logins_and_own_computers() {
    use serde_json::json;
    assert!(claude_ok(&json!({"apiKeySource":"none"})).is_ok());
    for v in [json!({"apiKeySource":"ANTHROPIC_API_KEY"}), json!({})] { assert!(claude_ok(&v).is_err()) }
    assert!(codex_ok(&json!({"account":{"type":"chatgpt"}})).is_ok());
    for v in [json!({"account":{"type":"apiKey"}}), json!({"account":null})] { assert!(codex_ok(&v).is_err()) }
    for h in ["localhost", "127.0.0.1", "192.168.1.5", "100.101.2.3", "[::1]"] { assert!(local_host_ok(h), "{h}") }
    for h in ["api.openai.com", "8.8.8.8", "100.200.1.1", "localhost.evil.com", "127.0.0.1.evil.com"] { assert!(!local_host_ok(h), "{h}") }
}
#[test] fn claude_messages_are_read_correctly() {
    use serde_json::json;
    assert_eq!(claude_event(&json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"12"}}})), Some(Out::Delta("12".into())));
    assert!(matches!(claude_event(&json!({"type":"result","subtype":"success","usage":{}})), Some(Out::End { normal: true, .. })));
    assert!(matches!(claude_event(&json!({"type":"result","subtype":"error_during_execution"})), Some(Out::End { normal: false, .. })));
    assert!(matches!(claude_event(&json!({"type":"system","subtype":"init","apiKeySource":"ANTHROPIC_API_KEY"})), Some(Out::Dead(_))));
}
/// Costs a few real turns on the subscription: cargo test --release --test parts -- --ignored live_ --nocapture --test-threads 1
#[test] #[ignore] fn live_claude() { live(Kind::Claude { model: "claude-sonnet-5-5".into(), effort: "low".into() }) }
#[test] #[ignore] fn live_codex() { live(Kind::Codex { model: "gpt-6.1-terra".into(), effort: "low".into(), ssh: None, tier: None }) }
fn live(k: Kind) {
    std::env::set_var("OPENAI_API_KEY", "planted"); std::env::set_var("ANTHROPIC_API_KEY", "planted-and-invalid");
    let (tx, rx) = mpsc::channel();
    let mut s = open(&k, "Do exactly what the user says. No other words.", Box::new(move |o| { let _ = tx.send(o); })).unwrap();
    let hear = |s: &mut Box<dyn Session>, text: &str, cut: bool| {
        let t = std::time::Instant::now(); let (mut txt, mut first, mut did) = (String::new(), None, false);
        loop { match rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
            Out::Delta(d) => { first.get_or_insert(t.elapsed()); txt += &d; if cut && !did { did = true; s.interrupt() } }
            Out::End { normal, usage } => { println!("{text:.40} -> {txt:.60?} normal={normal} first={first:?} all={:?} {usage:?}", t.elapsed()); return (txt, normal) }
            Out::Dead(e) => panic!("{e}"),
        } }
    };
    s.send(None, "Write 123456 on one line and 654321 on the next"); assert_eq!(hear(&mut s, "two lines", false), ("123456\n654321".into(), true));
    s.send(None, "Write 111"); s.send(None, "Write 222"); // noground opens every session with two messages in a row
    assert_eq!(hear(&mut s, "first of two", false), ("111".into(), true)); assert_eq!(hear(&mut s, "second of two", false), ("222".into(), true));
    s.send(None, "Count from 1 to 600, one number per line");
    let (t, normal) = hear(&mut s, "count, cut short", true); assert!(!normal && t.lines().count() < 590);
    s.interrupt(); // too late: nothing is being said
    s.send(None, "Write 777"); assert_eq!(hear(&mut s, "after the cut", false), ("777".into(), true));
}

#[test] fn named_targets_are_exact_or_nothing() {
    use noground::text::*;
    let line = |n: u32, y: f64, s: &str| -> Vec<Word> { let mut x = 100.0; s.split(' ').map(|w| { let q = Word { s: w.into(), x, y, w: w.len() as f64 * 10.0, h: 20.0, line: n }; x += q.w + 8.0; q }).collect() };
    let page: Vec<Word> = [line(0, 10.0, "File Edit View"), line(1, 50.0, "Export"), line(2, 90.0, "Export as PDF…"), line(3, 130.0, "Don’t Save"), line(4, 170.0, "Delete"), line(5, 210.0, "Delete")].concat();
    assert_eq!(locate(&page, "Export"), Found::One(130.0, 60.0), "the line that says exactly this, not the longer one");
    assert!(matches!(locate(&page, "export as pdf"), Found::One(_, y) if y == 100.0));
    assert!(matches!(locate(&page, "Edit"), Found::One(x, _) if x == 168.0), "one word inside a menu bar");
    assert!(matches!(locate(&page, "Don't Save"), Found::One(..)));
    assert_eq!(locate(&page, "Delete"), Found::Many(2));
    for s in ["Expo", "Save", "Open", "…", ""] { assert!(!matches!(locate(&page, s), Found::Many(_)), "{s}") }
    for s in ["Expo", "Open", "…", ""] { assert_eq!(locate(&page, s), Found::None, "{s}") }
}

#[test] fn the_changed_area_is_found_and_cut_out() {
    let a = Img::new(800, 600, BG); let mut b = Img::new(800, 600, BG); b.rect(300, 200, 100, 50, ORANGE);
    let (a, b) = (a.frame(0), b.frame(1)); let r = changed_area(&a, &b, 10).unwrap();
    assert!(r.x <= 300 && r.y <= 200 && r.x + r.w >= 400 && r.y + r.h >= 250 && r.w < 130 && r.h < 80, "{r:?}");
    assert_eq!(cut(&b, r).at(310 - r.x, 210 - r.y), ORANGE); assert_eq!(changed_area(&a, &a, 10), None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test] fn small_pictures_point_true(sw in 800usize..4000, sh in 600usize..2400, cx in 0.0..4000.0f64, cy in 0.0..2400.0f64, zoom in 1usize..3, x in 0u16..768, y in 0u16..288) {
        let m = Map::compact(sw, sh, Pt { x: cx, y: cy }, zoom);
        prop_assert!(m.src.x + m.src.w <= sw && m.src.y + m.src.h <= sh && m.crop.x + m.crop.w <= m.w && m.crop.h <= m.h);
        if let Some(s) = m.to_screen(P { x, y }) {
            prop_assert!(s.x >= 0.0 && s.y >= 0.0 && s.x < sw as f64 && s.y < sh as f64);
            if x as usize >= m.crop.x { prop_assert!(s.x >= m.src.x as f64 && s.x <= (m.src.x + m.src.w) as f64 && s.y >= m.src.y as f64 && s.y <= (m.src.y + m.src.h) as f64) }
        }
    }
}
#[test] fn a_small_picture_shows_what_changed() {
    let mut i = Img::new(3024, 1964, BG); i.rect(2000, 1500, 60, 40, ORANGE); let f = i.frame(0);
    let m = Map::compact(f.w, f.h, Pt { x: 2030.0, y: 1520.0 }, 2); let out = compose(&f, &m, None);
    assert_eq!((m.w, m.h, out.len()), (768, 288, 768 * 288 * 3));
    let at = |x: usize, y: usize| { let k = (y * m.w + x) * 3; [out[k], out[k + 1], out[k + 2]] };
    let (x, y) = (m.crop.x + (2030 - m.src.x) / 2, (1520 - m.src.y) / 2);
    assert_eq!(at(x, y), [255, 77, 0], "sharp on the right");
    let s = m.to_screen(P { x: x as u16, y: y as u16 }).unwrap(); assert!((s.x - 2030.0).abs() < 2.0 && (s.y - 1520.0).abs() < 2.0);
    let o = m.to_overview(Pt { x: 2030.0, y: 1520.0 }); assert!(at(o.x as usize, o.y as usize)[0] > 150, "visible on the left");
}
#[test] fn the_camera_is_shown_but_never_clickable() {
    let noise = |seed: u32, lift: u8| { let mut i = Img::new(640, 360, [80, 80, 80]); let mut r = seed; for p in i.px.iter_mut() { r = r.wrapping_mul(1664525).wrapping_add(1013904223); *p = p.saturating_add((r >> 28) as u8 + lift) } i };
    let (a, b) = (noise(1, 0).frame(0), noise(2, 0).frame(1));
    let mut h = noise(4, 0); h.rect(200, 100, 120, 140, [200, 220, 250]); let h = h.frame(1);
    let f = Img::new(1600, 900, BG).frame(0); let mut m = Map::compact(1600, 900, Pt { x: 1.0, y: 1.0 }, 1); let mut rgb = compose(&f, &m, None);
    assert!(add_camera(&mut rgb, &mut m, &[a.clone(), b.clone(), a.clone(), b.clone(), a.clone(), b.clone(), a.clone(), h])); assert_eq!((rgb.len(), m.h), (768 * m.h * 3, 288 + 4 + 218));
    for x in (0..768).step_by(40) { for y in 288..m.h { assert_eq!(m.to_screen(P { x, y: y as u16 }), None) } }
    // The newest picture is the last of eight, bottom right; the hand at (260, 170) of 640x360 lands at (576 + 78, 110 + 51) there.
    let k = ((292 + 110 + 51) * 768 + 576 + 78) * 3; assert_eq!(rgb[k..k + 3], [250, 220, 200], "the hand is where it should be");
    let k = ((292 + 51) * 768 + 78) * 3; assert_ne!(rgb[k..k + 3], [250, 220, 200], "and not in the oldest picture");
}

#[test] fn separate_changes_are_told_apart() {
    let mut a = Img::new(1600, 900, BG); a.disc(300, 300, 32, ORANGE); let mut b = Img::new(1600, 900, BG); b.disc(1200, 600, 32, ORANGE);
    let (s, share) = changed_spots(&a.frame(0), &b.frame(1), 32);
    assert_eq!(s.len(), 2, "{s:?}"); assert!(share < 0.04);
    assert!(s.iter().any(|r| r.x <= 1200 && r.x + r.w >= 1200 && r.y <= 600 && r.y + r.h >= 600) && s.iter().any(|r| r.x <= 300 && r.x + r.w >= 300));
    assert_eq!(changed_spots(&a.frame(0), &a.frame(1), 32).0, []);
}
#[test] fn a_button_is_read_off_the_screen_when_its_app_is_silent() {
    use noground::text::{words_at, Word};
    let w = |s: &str, x: f64, y: f64, w: f64, line: u32| Word { s: s.into(), x, y, w, h: 20.0, line };
    // One recognised line, two buttons side by side, and text above them.
    let page = [w("Please", 0.0, 0.0, 60.0, 0), w("read", 66.0, 0.0, 40.0, 0), w("Send", 20.0, 100.0, 50.0, 1), w("now", 76.0, 100.0, 40.0, 1), w("Save", 180.0, 100.0, 48.0, 1), w("draft", 234.0, 100.0, 50.0, 1)];
    let at = |x, y| words_at(&page, x, y, 1.0);
    assert_eq!(at(45.0, 110.0).as_deref(), Some("Send now")); assert_eq!(at(5.0, 118.0).as_deref(), Some("Send now"));
    assert_eq!(at(230.0, 92.0).as_deref(), Some("Save draft")); assert_eq!(at(600.0, 110.0), None); assert_eq!(at(45.0, 60.0), None);
}
#[test] fn a_box_drawn_to_the_edge_keeps_its_corner() {
    for m in [Map::layout(1600, 900, Pt { x: 800.0, y: 450.0 }), Map::compact(1600, 900, Pt { x: 800.0, y: 450.0 }, 1)] {
        assert!(m.to_screen(P { x: m.w as u16, y: 100 }).is_some()); assert!(m.to_screen(P { x: m.w as u16 + 1, y: 100 }).is_none());
        assert!(m.to_screen(P { x: 10, y: m.h as u16 + 1 }).is_none());
    }
}

/// December 16: the app could not find Codex when the terminal's PATH was missing, and said Claude Code was not installed.
#[test] fn tools_are_found_without_the_terminals_path() {
    let home = std::env::temp_dir().join(format!("ng-find-{}", std::process::id())); let h = home.to_str().unwrap();
    let put = |d: &str| { let d = home.join(d); std::fs::create_dir_all(&d).unwrap(); std::fs::write(d.join("ngtool"), "").unwrap(); d.join("ngtool").to_string_lossy().to_string() };
    assert_eq!(installed("ngtool", h, "/usr/bin"), "ngtool");
    put(".nvm/versions/node/v9.1.0/bin"); let newest = put(".nvm/versions/node/v23.3.0/bin");
    assert_eq!(installed("ngtool", h, "/usr/bin"), newest);
    let local = put(".local/bin"); assert_eq!(installed("ngtool", h, "/usr/bin"), local);
    std::fs::remove_dir_all(&home).unwrap();
    let codex = Kind::Codex { model: "m".into(), effort: "low".into(), ssh: None, tier: None };
    assert!(codex.missing().contains("Codex") && Kind::Claude { model: "m".into(), effort: "low".into() }.missing().contains("Claude Code"));
}
#[test] fn codex_threads_switch_off_the_users_own_servers() {
    let v = codex_no_servers(&json!({"config": {"mcp_servers": {"computer-use": {"command": "x"}, "fff": {}}}}));
    assert_eq!(v, json!({"mcp_servers.computer-use.enabled": false, "mcp_servers.fff.enabled": false}));
    assert_eq!(codex_no_servers(&json!({})), json!({}));
}

/// December 16: Codex joined two messages into one reply, and noground waited forever for the second answer.
/// Any order of sending, stopping and ending: one reply at a time, nothing lost or reordered, and only the current reply is ever stopped.
#[test] fn codex_messages_go_one_at_a_time() {
    proptest!(|(ops in prop::collection::vec(0u8..4, 0..80))| {
        let mut s = CodexState::default(); let (mut sent, mut out, mut live, mut named, mut want) = (0, vec![], None, false, false);
        for o in ops { match o {
            0 => { if let Some(m) = s.offer(json!(sent)) { prop_assert!(live.is_none()); out.push(m.clone()); live = Some(m); named = false; want = false } sent += 1 }
            1 if live.is_some() && !named => { prop_assert_eq!(s.started("t").is_some(), want, "an early stop reaches its own reply, and no other"); named = true }
            2 => { let c = s.stop(); prop_assert_eq!(c.is_some(), named && live.is_some()); if live.is_some() && !named { want = true } }
            3 if named && live.is_some() => { live = s.ended(); named = false; want = false; if let Some(m) = &live { out.push(m.clone()) } }
            _ => {}
        } }
        while live.is_some() { live = s.ended(); if let Some(m) = &live { out.push(m.clone()) } }
        prop_assert_eq!(out, (0..sent).map(|i| json!(i)).collect::<Vec<_>>());
    });
}
#[test] fn moved_logins_are_found() {
    let out = child_env([("CODEX_HOME".into(), "/x".into()), ("CLAUDE_CONFIG_DIR".into(), "/y".into()), ("CODEX_API_KEY".into(), "k".into())]);
    assert_eq!(out, [("CODEX_HOME".to_string(), "/x".to_string()), ("CLAUDE_CONFIG_DIR".to_string(), "/y".to_string())]);
}

#[test]
fn without_ask_the_model_is_told_to_decide_for_itself() {
    use noground::{backend::Kind, engine::prompt_for};
    for kind in [Kind::Claude { model: "m".into(), effort: "low".into() }, Kind::Local { url: "u".into(), model: "m".into() }] {
        let (quiet, asking) = (prompt_for(&kind, false), prompt_for(&kind, true));
        assert_ne!(quiet, asking, "each prompt must change when nobody wants to be asked");
        assert!(!quiet.contains("use ask and wait"), "no waiting for a yes by default");
        assert!(!quiet.contains("a permission or a password, use ask"), "pop-ups the task does not need are declined, not asked about");
        assert!(!quiet.contains("Do this before sending, deleting or paying"));
    }
    let quiet = prompt_for(&Kind::Claude { model: "m".into(), effort: "low".into() }, false);
    assert!(quiet.contains("Use ask only for a password"), "passwords still go to the user");
    assert!(quiet.contains("Never type a password"));
    assert!(prompt_for(&Kind::Claude { model: "m".into(), effort: "low".into() }, true).contains("use ask and wait"));
}

#[test]
fn the_model_is_told_to_finish_the_whole_task() {
    use noground::{backend::Kind, engine::prompt_for};
    for ask in [false, true] {
        let p = prompt_for(&Kind::Claude { model: "m".into(), effort: "low".into() }, ask);
        assert!(p.contains("Keep going until the whole task is finished"));
        assert!(p.contains("Write done only when nothing the user asked for is left"));
    }
}

#[test]
fn a_task_carries_on_by_itself_once_the_user_lets_go() {
    use noground::sched::{Cfg, Event, Mode, State, HANDBACK};
    let mut s = State::new(Cfg::default());
    s.step(Event::Task("close the tabs".into()), 0);
    assert_eq!(s.mode, Mode::Run);
    s.step(Event::UserInput, 1000);
    assert_eq!(s.mode, Mode::Takeover, "the user's own mouse stops noground at once");
    s.step(Event::UserInput, 2500); // still moving
    s.step(Event::Tick, 2500 + HANDBACK - 1);
    assert_eq!(s.mode, Mode::Takeover, "not while the user is still using the mouse");
    s.step(Event::Tick, 2500 + HANDBACK);
    assert_eq!(s.mode, Mode::Run, "once the mouse and keys have been quiet, the task goes on without being told");
    s.step(Event::Stop, 9000);
    s.step(Event::Tick, 99000);
    assert_eq!(s.mode, Mode::Stop, "a real stop stays stopped");
}

#[test]
fn a_plain_wait_looks_again_soon_when_nothing_is_watching() {
    // Seen live: replies of just `w` each left the task sitting still for 15 seconds.
    use noground::sched::*;
    let mut s = State::new(Cfg::default()); let mut sends = vec![];
    let mut go = |s: &mut State, e: Event, t: Ms| { for f in s.step(e, t) { if let Effect::Send { .. } = f { sends.push(t) } } };
    go(&mut s, Event::Task("x".into()), 0); go(&mut s, Event::Warm(0), 10);
    go(&mut s, Event::Delta(0, b"w\n".to_vec()), 500); go(&mut s, Event::End(0, true), 520);
    for t in (530..20_000).step_by(10) { go(&mut s, Event::Tick, t) }
    assert!(sends.len() >= 2, "{sends:?}");
    let gap = sends[1] - sends[0];
    assert!(gap <= 3_050, "looked again only after {gap} ms: {sends:?}");
}

#[test]
fn spoken_words_are_acted_on_as_they_come() {
    use noground::sched::*;
    let mut s = State::new(Cfg::default());
    let mut all = vec![];
    fn go(s: &mut State, all: &mut Vec<Effect>, e: Event, t: Ms) -> Vec<Effect> { let o = s.step(e, t); all.extend(o.clone()); o }
    go(&mut s, &mut all, Event::Draft("Open the calculator".into()), 0);
    go(&mut s, &mut all, Event::Warm(0), 10);
    assert!(all.iter().any(|f| matches!(f, Effect::Send { status, .. } if status.contains("Open the calculator"))), "the first words start the task");
    // The model's reply to the first words runs at once, while the user is still talking.
    let o = go(&mut s, &mut all, Event::Delta(0, b"100100\n".to_vec()), 500);
    assert!(o.iter().any(|f| matches!(f, Effect::Check(_))), "{o:?}");
    // More words in the same sentence: nothing in flight is stopped.
    let o = go(&mut s, &mut all, Event::Draft("Open the calculator app and work out 9 times 7.".into()), 600);
    assert!(!o.iter().any(|f| matches!(f, Effect::Interrupt(_) | Effect::Epoch(_) | Effect::Halt(_))), "{o:?}");
    go(&mut s, &mut all, Event::Commit, 600);
    // The model says done before it has read the rest: it is told to read it, and the next turn carries the whole sentence.
    go(&mut s, &mut all, Event::Delta(0, b"done\n".to_vec()), 700);
    let Some(id) = all.iter().rev().find_map(|f| if let Effect::Check(a) = f { Some(a.id) } else { None }) else { panic!() };
    go(&mut s, &mut all, Event::Checked { act: id, fresh: true, verdict: Verdict::Allow }, 710);
    go(&mut s, &mut all, Event::Done(id), 720);
    go(&mut s, &mut all, Event::End(0, true), 730);
    for t in (740..3000).step_by(20) { go(&mut s, &mut all, Event::Tick, t); go(&mut s, &mut all, Event::Changed, t); }
    assert!(!all.iter().any(|f| matches!(f, Effect::Finished(_))), "not done before reading every word");
    assert!(all.iter().any(|f| matches!(f, Effect::Send { status, .. } if status.contains("TASK: Open the calculator app and work out 9 times 7."))));
}

#[test]
fn words_the_speech_service_changes_start_over() {
    use noground::sched::*;
    assert!(extends("open the calculator app", "open the calc") && !extends("close the tab", "open the"));
    let mut s = State::new(Cfg::default());
    s.step(Event::Draft("open the mail".into()), 0);
    s.step(Event::Warm(0), 10);
    s.step(Event::Delta(0, b"k cmd+space\n".to_vec()), 50);
    let o = s.step(Event::Draft("open the map".into()), 100);
    assert!(o.iter().any(|f| matches!(f, Effect::Epoch(_))), "{o:?}");
    assert_eq!(s.memory.task, "open the map");
}

#[test]
fn a_bare_star_or_plus_is_that_key() {
    let mut p = Parser::default();
    let l = p.feed(b"k *\nk +\nk star*2\n");
    let keys: Vec<String> = l.iter().filter_map(|l| if let Line::Act(Action::Keys(k)) = l { Some(format!("{}x{}", k[0].key, k[0].times)) } else { None }).collect();
    assert_eq!(keys, ["starx1", "plusx1", "starx2"], "{l:?}");
}

#[test]
fn the_model_is_told_not_to_redo_steps_and_to_act_on_words_as_they_come() {
    let p = include_str!("../src/prompt.txt");
    assert!(p.contains("Never redo a step only to check it"));
    assert!(p.contains("while the user is still talking"));
}

#[test]
fn open_starts_an_app_by_name_and_never_a_path() {
    let mut p = Parser::default();
    let l = p.feed(b"open Calculator\nopen Google Chrome\n");
    assert_eq!(l, [Line::Act(Action::Open("Calculator".into())), Line::Act(Action::Open("Google Chrome".into()))]);
    for bad in ["open /bin/sh\n", "open ../x\n", "open https://x.com\n", "open -a Terminal\n"] { assert!(matches!(Parser::default().feed(bad.as_bytes()).as_slice(), [Line::Bad(_)]), "{bad}"); }
    assert!(Action::Open("Calculator".into()).is_input());
    assert_eq!(Action::Open("Calculator".into()).encode(), "open Calculator");
    assert!(noground::launch::same("calculator", "Calculator.app") && noground::launch::same("Google Chrome", "googlechrome") && !noground::launch::same("Mail", "Maps"));
    assert!(include_str!("../src/prompt.txt").contains("open Calculator"));
    // Seen live: the wait for the app ran its full 3 s because this line was misread.
    assert_eq!(noground::launch::front_name("\"Calculator\" ASN:0x0-0x79ac9a5: (in front) \n    bundleID=[ NULL ]").as_deref(), Some("Calculator"));
}

#[test]
fn open_follows_the_app_list() {
    let t = Target::default();
    let anyone = Policy::default();
    assert_eq!(decide(&Action::Open("Terminal".into()), &t, &anyone), Verdict::Allow);
    let only = Policy { apps: vec!["Calculator".into()], ..Policy::default() };
    assert_eq!(decide(&Action::Open("calculator".into()), &t, &only), Verdict::Allow);
    assert!(matches!(decide(&Action::Open("Mail".into()), &t, &only), Verdict::Refuse(_)));
}
