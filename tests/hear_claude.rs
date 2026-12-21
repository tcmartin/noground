use noground::hear_claude::{answers, read, settings, Act, Driver, Screen, CLEAR, DOWN_ENTER, ENTER, SPACE};
use serde_json::json;

const LINE: &str = "────────────────────────────────────────";
fn rows(body: &[&str]) -> Vec<String> { body.iter().map(|s| s.to_string()).collect() }
fn boxed(input: &str) -> Vec<String> { rows(&["  Claude Code v2.1.353", "", LINE, input, LINE, "  ⏵⏵ auto mode on (shift+tab to cycle)"]) }
fn keys(a: &[Act]) -> Vec<&str> { a.iter().filter_map(|a| if let Act::Keys(k) = a { Some(*k) } else { None }).collect() }
fn said(a: &[Act]) -> Vec<serde_json::Value> { a.iter().filter_map(|a| if let Act::Say(v) = a { Some(v.clone()) } else { None }).collect() }

#[test] fn reads_claude_codes_screen() {
    // An empty box shows a hint, which is not the user's words.
    assert_eq!(read(&boxed("❯ Try \"fix lint errors\"")), Screen { ready: true, ..Default::default() });
    // A non-breaking space after the prompt sign, as Claude Code draws it on a real terminal.
    assert_eq!(read(&boxed("❯\u{a0}Try \"fix lint errors\"")), Screen { ready: true, ..Default::default() });
    // The microphone is on: the sound-level bar ends the box.
    assert_eq!(read(&boxed("❯ ▁")), Screen { ready: true, recording: true, ..Default::default() });
    assert_eq!(read(&boxed("❯ Open the settings.▃")).text, "Open the settings.");
    assert!(read(&boxed("❯ Open the settings.▃")).recording);
    // A long sentence wraps onto the next row.
    let r = rows(&[LINE, "❯ Open the settings and turn on dark mode and then close every tab", "  except this one.▁", LINE]);
    assert_eq!(read(&r).text, "Open the settings and turn on dark mode and then close every tab except this one.");
    // Words left in the box after the microphone stopped.
    let s = read(&boxed("❯ Close every tab."));
    assert!(s.ready && !s.recording && s.text == "Close every tab.");
    // The folder question, and a "❯" in a menu, are not the message box.
    let t = rows(&[LINE, " Trust this folder?", " ❯ No, exit", "   Yes, I trust this folder"]);
    assert!(read(&t).trust);
    assert!(!read(&rows(&["Pick one", " ❯ No, exit"])).ready);
    // Claude Code says dictation cannot work.
    assert!(read(&rows(&["❯ /voice tap", "  ⎿  Voice mode isn't available here."])).broken.is_some());
}

#[test] fn answers_the_folder_question_then_turns_the_microphone_on() {
    let mut d = Driver::default();
    let trust = Screen { trust: true, ..Default::default() };
    assert_eq!(keys(&d.tick(&trust, 5000, None)), [DOWN_ENTER]);
    assert!(keys(&d.tick(&trust, 5500, None)).is_empty(), "once, until it has had time to answer");
    let empty = Screen { ready: true, ..Default::default() };
    assert_eq!(keys(&d.tick(&empty, 6000, None)), [SPACE]);
    assert!(keys(&d.tick(&empty, 6500, None)).is_empty(), "no second tap while the first takes effect");
    assert_eq!(keys(&d.tick(&empty, 7100, None)), [SPACE], "taps again if the microphone did not come on");
    let on = Screen { ready: true, recording: true, ..Default::default() };
    assert_eq!(said(&d.tick(&on, 7200, None)), [json!({"ready": "claude"})]);
    assert!(d.started());
}

#[test] fn sends_the_words_once_the_sentence_is_over() {
    let mut d = Driver::default();
    let talk = |t: &str| Screen { ready: true, recording: true, text: t.into(), ..Default::default() };
    d.tick(&talk(""), 0, Some(0));
    assert_eq!(said(&d.tick(&talk("Open the"), 100, Some(0))), [json!({"draft": "Open the"})]);
    // The speech service closed the sentence: noground gets it as final at once, without waiting for it to be sent.
    assert_eq!(said(&d.tick(&talk("Open the settings."), 300, Some(0))), [json!({"draft": "Open the settings."}), json!({"final": "Open the settings."})]);
    // It is sent 300 ms later, however loud the room is, to clear the box.
    assert!(keys(&d.tick(&talk("Open the settings."), 550, Some(0))).is_empty());
    assert_eq!(keys(&d.tick(&talk("Open the settings."), 600, Some(0))), [SPACE]);
    // While the hook has not answered, nothing else is pressed.
    assert!(d.tick(&talk("Open the settings."), 800, Some(700)).is_empty());
    assert!(said(&d.heard("Open the settings.")).is_empty(), "already passed on");
    // The refused message comes back into the box: it is cleared, then the microphone goes back on.
    let back = Screen { ready: true, text: "Open the settings.".into(), ..Default::default() };
    assert_eq!(keys(&d.tick(&back, 1300, Some(800))), [CLEAR]);
    assert_eq!(keys(&d.tick(&Screen { ready: true, ..Default::default() }, 1400, Some(900))), [SPACE]);
}

#[test] fn words_after_a_finished_sentence_are_new_words() {
    let mut d = Driver::default();
    let talk = |t: &str| Screen { ready: true, recording: true, text: t.into(), ..Default::default() };
    d.tick(&talk(""), 0, Some(0));
    assert_eq!(said(&d.tick(&talk("Open the settings."), 100, Some(0))), [json!({"draft": "Open the settings."}), json!({"final": "Open the settings."})]);
    // The user goes on before the box is sent: only the new words count, and they wait for their own ending.
    assert_eq!(said(&d.tick(&talk("Open the settings. Then turn"), 200, Some(0))), [json!({"draft": "Then turn"})]);
    assert_eq!(said(&d.tick(&talk("Open the settings. Then turn on dark mode."), 400, Some(0))), [json!({"draft": "Then turn on dark mode."}), json!({"final": "Then turn on dark mode."})]);
    assert_eq!(keys(&d.tick(&talk("Open the settings. Then turn on dark mode."), 700, Some(0))), [SPACE]);
    assert!(said(&d.heard("Open the settings. Then turn on dark mode.")).is_empty());
    // A sentence without its own ending is still given by the hook, without the part already passed on.
    let mut d = Driver::default();
    d.tick(&talk("Open the settings."), 0, None);
    d.tick(&talk("Open the settings. And scroll"), 100, None);
    assert_eq!(said(&d.heard("Open the settings. And scroll down")), [json!({"final": "And scroll down"})]);
}

#[test] fn half_a_sentence_waits_for_a_long_pause_in_a_quiet_room() {
    assert!(noground::hear_claude::ended("Is it on?") && noground::hear_claude::ended("Say \"hi.\"") && !noground::hear_claude::ended("Open the calculator app and work"));
    let mut d = Driver::default();
    let talk = |t: &str| Screen { ready: true, recording: true, text: t.into(), ..Default::default() };
    d.tick(&talk("Open the calculator app and work"), 0, Some(0));
    assert!(keys(&d.tick(&talk("Open the calculator app and work"), 1400, Some(1400))).is_empty());
    assert!(keys(&d.tick(&talk("Open the calculator app and work"), 1500, Some(600))).is_empty(), "still talking");
    assert_eq!(keys(&d.tick(&talk("Open the calculator app and work"), 1600, Some(700))), [SPACE]);
}

#[test] fn without_sound_the_words_alone_decide() {
    let mut d = Driver::default();
    let talk = |t: &str| Screen { ready: true, recording: true, text: t.into(), ..Default::default() };
    d.tick(&talk("Scroll down"), 0, None);
    assert!(keys(&d.tick(&talk("Scroll down"), 1400, None)).is_empty());
    assert_eq!(keys(&d.tick(&talk("Scroll down"), 1500, None)), [SPACE]);
}

#[test] fn words_left_unsent_when_the_microphone_stopped_by_itself_are_sent() {
    let mut d = Driver::default();
    let left = Screen { ready: true, text: "Close every tab.".into(), ..Default::default() };
    assert_eq!(keys(&d.tick(&left, 0, None)), [ENTER]);
    assert_eq!(said(&d.heard("Close every tab.")), [json!({"final": "Close every tab."})]);
    assert_eq!(keys(&d.tick(&left, 100, None)), [CLEAR], "the same words coming back are not sent twice");
}

#[test] fn a_send_with_no_answer_is_given_up_after_four_seconds() {
    let mut d = Driver::default();
    let talk = Screen { ready: true, recording: true, text: "Hello there.".into(), ..Default::default() };
    assert_eq!(said(&d.tick(&talk, 0, None)).len(), 3, "ready, draft and final");
    assert_eq!(keys(&d.tick(&talk, 300, None)), [SPACE]);
    let empty = Screen { ready: true, ..Default::default() };
    assert!(keys(&d.tick(&empty, 4200, None)).is_empty());
    assert_eq!(keys(&d.tick(&empty, 4300, None)), [SPACE]);
}

#[test] fn stops_when_claude_code_says_dictation_cannot_work() {
    let mut d = Driver::default();
    let s = Screen { broken: Some("Voice mode isn't available here.".into()), ..Default::default() };
    assert!(matches!(d.tick(&s, 0, None).as_slice(), [Act::Fail(_)]));
}

#[test] fn the_hook_refuses_every_message_so_no_model_call_is_made() {
    let v = settings("/Applications/noground.app/Contents/MacOS/noground", "/tmp/it's.sock");
    assert_eq!(v["voice"], json!({"enabled": true, "mode": "tap"}));
    let cmd = v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"].as_str().unwrap();
    assert_eq!(cmd, "'/Applications/noground.app/Contents/MacOS/noground' claude-heard '/tmp/it'\\''s.sock'");
    // The hook itself: reads the message, passes the words to the socket, and exits 2, which refuses the message.
    let dir = std::env::temp_dir().join(format!("ng-hook-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("h.sock");
    let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_noground")).args(["claude-heard", sock.to_str().unwrap()])
        .stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().unwrap();
    std::io::Write::write_all(c.stdin.as_mut().unwrap(), br#"{"hook_event_name":"UserPromptSubmit","prompt":"Close every tab."}"#).unwrap();
    drop(c.stdin.take());
    let (mut s, _) = l.accept().unwrap();
    let mut got = String::new();
    std::io::Read::read_to_string(&mut s, &mut got).unwrap();
    assert_eq!(got, "Close every tab.");
    assert_eq!(c.wait().unwrap().code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test] fn answers_terminal_questions() {
    assert_eq!(answers(b"\x1b[?25l\x1b[6n"), [b"\x1b[1;1R" as &[u8]]);
    assert!(answers(b"plain text").is_empty());
}

#[test] fn claude_voice_is_picked_by_name_with_the_local_engine_behind_it() {
    assert_eq!(noground::ears::pick("claude", "parakeet"), ["claude", "parakeet"]);
    assert!(noground::ears::engine_command("claude").unwrap().ends_with("' hear-claude"));
}

#[test] fn a_sentence_already_passed_on_is_not_passed_on_again() {
    let mut d = Driver::default();
    let talk = |t: &str| Screen { ready: true, recording: true, text: t.into(), ..Default::default() };
    d.tick(&talk("Open the calculator app and work out 9 times 7."), 0, None);
    // Seen live: after the send the box is empty for a moment, and the hook's copy differs in case.
    d.tick(&talk(""), 350, None);
    assert!(said(&d.heard("Open the Calculator app and work out 9 times 7.")).is_empty());
}
