use noground::{ears::{is_quit, Meaning}, sched::Event::*};
use serde_json::json;

#[test] fn words_become_the_right_events() {
    let mut m = Meaning::default();
    // A sentence that grows: think early, act when it is final.
    assert_eq!(m.of(&json!({"draft": "Open the settings"}), 0), [Draft("Open the settings".into())]);
    assert_eq!(m.of(&json!({"final": "Open the settings"}), 0), [Commit]);
    assert_eq!(m.of(&json!({"draft": "Open the settings"}), 0), [Draft("Open the settings".into())]);
    assert_eq!(m.of(&json!({"final": "Open the settings and turn on dark mode"}), 0), [Draft("Open the settings and turn on dark mode".into()), Commit]);
    assert_eq!(m.of(&json!({"final": "Scroll down"}), 0), [Steer("Scroll down".into())]);
    for s in ["Stop.", "please stop", "Okay, stop!"] { assert_eq!(m.of(&json!({"final": s}), 0), [Stop], "{s}"); }
    assert_eq!(m.of(&json!({"final": "stop at the second one"}), 0), [Steer("stop at the second one".into())]);
    assert_eq!(m.of(&json!({"final": "Go on."}), 0), [Resume]);
    for s in ["Thank you.", "Um", "...", ""] { assert_eq!(m.of(&json!({"final": s}), 0), [], "{s:?}"); }
}
#[test] fn answers_count_only_while_a_question_is_open() {
    let mut m = Meaning::default();
    assert_eq!(m.of(&json!({"final": "Yes."}), 7), [Yes(7)]); assert_eq!(m.of(&json!({"final": "Send it"}), 7), [Yes(7)]);
    assert_eq!(m.of(&json!({"final": "No, don\u{2019}t!"}), 7), [No(7)]);
    assert_eq!(m.of(&json!({"final": "Yes."}), 0), [Steer("Yes.".into())], "nothing was asked, so nothing is approved");
    // A longer sentence is never an approval, even if it starts with yes, and it does not start anything while the question is open.
    assert_eq!(m.of(&json!({"draft": "yes but change the subject"}), 7), []);
    assert_eq!(m.of(&json!({"final": "yes but change the subject"}), 7), [Steer("yes but change the subject".into())]);
}

#[test] fn quit_is_heard_however_the_name_is_spelled() {
    for q in ["Quit not ground.", "quit no ground", "Close noground!", "Exit not ground"] { assert!(is_quit(q), "{q}"); }
    assert!(!is_quit("there's not ground coffee left"));
}

#[test] fn quit_closes_noground_only_when_said_alone() {
    for t in ["quit", "Quit.", "quit noground", "Close noground!", "exit noground"] { assert!(is_quit(t), "{t}") }
    for t in ["quit Safari", "don't quit", "quit the app and open Mail", "stop", ""] { assert!(!is_quit(t), "{t}") }
}

#[test]
fn codex_is_built_in_and_runs_as_a_child_of_noground() {
    let c = noground::ears::engine_command("codex");
    if cfg!(feature = "codex-voice") { let c = c.unwrap(); assert!(c.ends_with("' hear-codex"), "{c}") } else { assert!(c.is_err()) }
    // An explicit choice other than codex never asks Codex anything.
    assert_eq!(noground::ears::pick("whisper", "parakeet"), ["whisper"]);
}

#[test] fn the_same_sentence_twice_counts_once() {
    let mut m = Meaning::default();
    assert_eq!(m.of(&json!({"final": "Open the calculator app."}), 0), [Steer("Open the calculator app.".into())]);
    assert!(m.of(&json!({"final": "open the Calculator app"}), 0).is_empty());
    assert_eq!(m.of(&json!({"final": "Next."}), 0), [Steer("Next.".into())]);
    assert_eq!(m.of(&json!({"final": "Next."}), 0), [Steer("Next.".into())], "a short command said twice is meant twice");
}
