//! The `codex` speech engine: hears through Codex realtime on the ChatGPT login of the Codex CLI. No API key, no local model.
//! It runs as `noground hear-codex`, a child of noground, so a failure here cannot stop clicking and typing; it reads
//! 16 kHz mono 16-bit sound on stdin and writes the same JSON lines as ears/ears.py (ready, draft, final, stop).
//! With a ChatGPT login Codex only offers realtime over WebRTC, so this is the WebRTC end of the call: Codex passes our
//! offer to OpenAI and hands back the answer; the words come back as Codex notifications. The parts that need no
//! network are at the top and always built; the call itself needs the `codex-voice` feature.

use serde_json::{json, Value};

/// G.711 mu-law, the codec every WebRTC end accepts and that needs no library.
pub fn ulaw(x: i16) -> u8 {
    let mut s = x as i32;
    let sign = if s < 0 { s = -s; 0x80 } else { 0 };
    s = s.min(32635) + 0x84;
    let exp = (7 - (s.leading_zeros() as i32 - 17)).clamp(0, 7);
    let mant = (s >> (exp + 3)) & 0x0f;
    !(sign | (exp << 4) | mant) as u8
}

/// Turns 16 kHz s16le bytes, in blocks of any size, into 20 ms frames of 8 kHz mu-law.
#[derive(Default)]
pub struct Frames { carry: Vec<u8>, out: Vec<u8> }
impl Frames {
    pub fn push(&mut self, b: &[u8]) -> Vec<Vec<u8>> {
        self.carry.extend_from_slice(b);
        let whole = self.carry.len() / 4 * 4; // two samples in, one out
        for p in self.carry[..whole].chunks_exact(4) {
            let (a, c) = (i16::from_le_bytes([p[0], p[1]]) as i32, i16::from_le_bytes([p[2], p[3]]) as i32);
            self.out.push(ulaw(((a + c) / 2) as i16));
        }
        self.carry.drain(..whole);
        let mut v = vec![];
        while self.out.len() >= 160 { v.push(self.out.drain(..160).collect()) }
        v
    }
}

/// Short phrases with "stop" in them stop noground at once, the same rule as ears.py.
pub fn is_stop(t: &str) -> bool {
    let w: Vec<String> = t.to_lowercase().split(|c: char| !(c.is_alphabetic() || c == '\'')).filter(|w| !w.is_empty()).map(String::from).collect();
    !w.is_empty() && w.len() <= 3 && w.iter().any(|w| w == "stop")
}

/// Spaces as a person would write them: single, and none before punctuation.
pub fn tidy(t: &str) -> String {
    let mut o = t.split_whitespace().collect::<Vec<_>>().join(" ");
    for p in [" .", " ,", " ?", " !", " ;", " :"] { o = o.replace(p, &p[1..]) }
    o
}

/// The user's words as they come in: pieces become drafts; the first sign that the sentence is over makes it final.
#[derive(Default)]
pub struct Words { so_far: String, stopped: bool, ended: bool }
impl Words {
    pub fn delta(&mut self, d: &str) -> Vec<Value> {
        if self.ended { self.so_far.clear(); self.ended = false; self.stopped = false }
        self.so_far.push_str(d);
        let t = &tidy(&self.so_far);
        if t.is_empty() || self.stopped { return vec![] }
        if is_stop(t) { self.stopped = true; return vec![json!({"stop": t})] }
        vec![json!({"draft": t})]
    }
    /// The sentence is over. Codex says so twice (a hand-off, then the finished transcript); only the first counts.
    /// The words heard since the last sentence win over Codex's text, which can still hold earlier sentences.
    pub fn end(&mut self, text: &str) -> Vec<Value> {
        if self.ended { return vec![] }
        let t = if self.so_far.trim().is_empty() { tidy(text) } else { tidy(&self.so_far) };
        self.ended = true;
        if t.is_empty() || self.stopped { return vec![] } // a stop already went out
        if is_stop(&t) { return vec![json!({"stop": t})] }
        vec![json!({"final": t})]
    }
}

/// `codex login status` with a ChatGPT login, and nothing else, lets the engine run.
pub fn chatgpt_login(status: &str) -> bool { status.lines().any(|l| l.trim() == "Logged in using ChatGPT") }

/// Which engines to try, best first. Codex is the default whenever this build has it and Codex is signed in with ChatGPT,
/// so nothing local has to be installed; the local engine stays as the fallback.
pub fn engines(want: &str, built_in: bool, codex_ok: bool, local: &str) -> Vec<String> {
    match want {
        "" if built_in && codex_ok => vec!["codex".into(), local.into()],
        "" => vec![local.into()],
        "codex" => vec!["codex".into(), local.into()],
        "claude" => vec!["claude".into(), local.into()],
        w => vec![w.into()],
    }
}

/// Asks the Codex CLI whether it is signed in with ChatGPT. Keys are kept out of its environment.
pub fn codex_signed_in() -> bool {
    let (home, path) = (std::env::var("HOME").unwrap_or_default(), std::env::var("PATH").unwrap_or_default());
    let exe = crate::backend::installed("codex", &home, &path);
    if !exe.contains('/') { return false }
    let mut c = std::process::Command::new(&exe);
    c.args(["login", "status"]).env_clear().envs(crate::keyguard::child_env(std::env::vars())).stdin(std::process::Stdio::null());
    if let Some(d) = std::path::Path::new(&exe).parent() { c.env("PATH", format!("{}:{path}", d.display())); }
    c.output().is_ok_and(|o| chatgpt_login(&String::from_utf8_lossy(&o.stdout)) || chatgpt_login(&String::from_utf8_lossy(&o.stderr)))
}

#[cfg(feature = "codex-voice")]
pub use call::hear;

#[cfg(feature = "codex-voice")]
mod call {
    use super::*;
    use std::{sync::Arc, time::{Duration, Instant}};
    use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, process::{ChildStdin, Command}, sync::{mpsc, Mutex}};
    use webrtc::{
        api::{media_engine::{MediaEngine, MIME_TYPE_PCMU}, setting_engine::SettingEngine, APIBuilder},
        dtls::extension::extension_use_srtp::SrtpProtectionProfile,
        ice_transport::ice_server::RTCIceServer,
        media::Sample,
        peer_connection::{configuration::RTCConfiguration, peer_connection_state::RTCPeerConnectionState, sdp::session_description::RTCSessionDescription},
        rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType},
        track::track_local::{track_local_static_sample::TrackLocalStaticSample, TrackLocal},
    };

    const CODEX_OFF: [&str; 18] = ["apps", "plugins", "remote_plugin", "browser_use", "browser_use_external", "computer_use", "image_generation", "goals", "hooks", "multi_agent", "shell_tool", "unified_exec", "view_image", "tool_suggest", "skill_search", "sleep_tool", "code_mode_host", "workspace_dependencies"];
    /// Realtime hands each sentence to a Codex turn. That turn is cut off at once, and is told to do nothing if it gets a moment.
    const QUIET: &str = "You only receive dictation. Do nothing and reply with nothing.";

    fn say(v: Value) { println!("{v}"); }
    fn t0() -> &'static Instant { static T: std::sync::OnceLock<Instant> = std::sync::OnceLock::new(); T.get_or_init(Instant::now) }
    fn log(s: &str) { if std::env::var_os("NOGROUND_EARS_DEBUG").is_some() { eprintln!("codex ears {:.3} {s}", t0().elapsed().as_secs_f64()) } }
    async fn put(w: &Arc<Mutex<ChildStdin>>, v: Value) { let mut g = w.lock().await; let _ = g.write_all(format!("{v}\n").as_bytes()).await; let _ = g.flush().await; }

    /// Codex's app server, asked to quit when the engine ends, however it ends. `codex` is usually a Node launcher that
    /// does not pass a quit on to the real program it starts, so the server gets a process group of its own (made by
    /// us, holding only what this engine started) and the whole group is asked to quit, then killed if it lingers.
    struct Quit(tokio::process::Child);
    impl Drop for Quit {
        fn drop(&mut self) {
            extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
            let group = self.0.id().map(|p| -(p as i32)); // the server's own group: the launcher and the real program
            if let Some(g) = group { unsafe { kill(g, 15) }; } // SIGTERM
            // Done when nobody is left in the group (the launcher is reaped first, so it does not count as left).
            for _ in 0..30 { let _ = self.0.try_wait(); if group.is_none_or(|g| unsafe { kill(g, 0) } != 0) { return } std::thread::sleep(Duration::from_millis(50)) }
            if let Some(g) = group { unsafe { kill(g, 9) }; }
            let _ = self.0.start_kill();
        }
    }

    /// The engine's whole life. Returns the exit code.
    pub fn hear() -> i32 {
        t0();
        let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() { Ok(r) => r, Err(e) => { eprintln!("codex voice: {e}"); return 1 } };
        match rt.block_on(run()) { Ok(()) => 0, Err(e) => { eprintln!("codex voice: {e}"); 1 } }
    }

    async fn run() -> Result<(), String> {
        let e = |e: webrtc::Error| e.to_string();
        let pcmu = RTCRtpCodecCapability { mime_type: MIME_TYPE_PCMU.into(), clock_rate: 8000, channels: 1, ..Default::default() };
        let mut me = MediaEngine::default();
        me.register_codec(RTCRtpCodecParameters { capability: pcmu.clone(), payload_type: 0, ..Default::default() }, RTPCodecType::Audio).map_err(e)?;
        // AES-256-GCM keys break this WebRTC library's SRTP setup, so only the 128-bit kinds are offered.
        let mut se = SettingEngine::default();
        se.set_srtp_protection_profiles(vec![SrtpProtectionProfile::Srtp_Aead_Aes_128_Gcm, SrtpProtectionProfile::Srtp_Aes128_Cm_Hmac_Sha1_80]);
        let api = APIBuilder::new().with_media_engine(me).with_setting_engine(se).build();
        let pc = Arc::new(api.new_peer_connection(RTCConfiguration { ice_servers: vec![RTCIceServer { urls: vec!["stun:stun.l.google.com:19302".into()], ..Default::default() }], ..Default::default() }).await.map_err(e)?);
        let track = Arc::new(TrackLocalStaticSample::new(pcmu, "audio".into(), "noground".into()));
        let sender = pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>).await.map_err(e)?;
        tokio::spawn(async move { let mut b = vec![0u8; 1500]; while sender.read(&mut b).await.is_ok() {} });
        let _dc = pc.create_data_channel("oai-events", None).await.map_err(e)?; // the realtime service expects it
        let (up_tx, mut up_rx) = mpsc::channel::<bool>(2);
        pc.on_peer_connection_state_change(Box::new(move |s| { log(&format!("call {s}")); let t = up_tx.clone(); Box::pin(async move {
            match s { RTCPeerConnectionState::Connected => { let _ = t.send(true).await; } RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => { let _ = t.send(false).await; } _ => {} }
        }) }));
        pc.on_track(Box::new(|_, _, _| Box::pin(async {}))); // whatever the model says out loud is not played
        let offer = pc.create_offer(None).await.map_err(e)?;
        let mut gathered = pc.gathering_complete_promise().await;
        pc.set_local_description(offer).await.map_err(e)?;
        let _ = gathered.recv().await;
        let sdp = pc.local_description().await.ok_or("no offer")?.sdp;

        let (home, path) = (std::env::var("HOME").unwrap_or_default(), std::env::var("PATH").unwrap_or_default());
        let exe = crate::backend::installed("codex", &home, &path);
        let mut c = std::process::Command::new(&exe);
        c.arg("app-server");
        for f in CODEX_OFF { c.args(["-c", &format!("features.{f}=false")]); }
        c.env_clear().envs(crate::keyguard::child_env(std::env::vars())); // never an API key
        if let Some(d) = std::path::Path::new(&exe).parent() { c.env("PATH", format!("{}:{path}", d.display())); }
        c.current_dir(std::env::temp_dir());
        let mut c = Command::from(crate::backend::guarded(&c)); // its own process group, ended if this engine is killed
        c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
        let mut child = Quit(c.spawn().map_err(|e| format!("could not start {exe}: {e}"))?);
        let w = Arc::new(Mutex::new(child.0.stdin.take().unwrap()));
        put(&w, json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"noground","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true,"requestAttestation":false}}})).await;
        let mut lines = BufReader::new(child.0.stdout.take().unwrap()).lines();
        let thread: Arc<Mutex<Option<String>>> = Arc::default();
        let (pc2, w2, th2) = (pc.clone(), w.clone(), thread.clone());
        let mut reader = tokio::spawn(async move {
            let mut words = Words::default();
            while let Ok(Some(l)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                let m = v["method"].as_str().unwrap_or("");
                if !m.starts_with("mcpServer") && m != "thread/realtime/outputAudio/delta" { log(&l[..l.len().min(240)]) }
                if v["id"].is_u64() && v.get("error").is_some() { return Err(format!("Codex said: {}", v["error"]["message"])) }
                match v["id"].as_u64() {
                    Some(1) => { put(&w2, json!({"method":"initialized","params":{}})).await; put(&w2, json!({"id":2,"method":"account/read","params":{}})).await }
                    Some(2) => { crate::keyguard::codex_ok(&v["result"])?; put(&w2, json!({"id":4,"method":"config/read","params":{}})).await }
                    Some(4) => { put(&w2, json!({"id":3,"method":"thread/start","params":{"ephemeral":true,"cwd":std::env::temp_dir(),"sandbox":"read-only","approvalPolicy":"never","baseInstructions":QUIET,"config":crate::backend::codex_no_servers(&v["result"])}})).await }
                    Some(3) => {
                        let t = v["result"]["thread"]["id"].as_str().unwrap_or("").to_string();
                        *th2.lock().await = Some(t.clone());
                        put(&w2, json!({"id":5,"method":"thread/realtime/start","params":{"threadId":t,"outputModality":"audio","version":"v3","includeStartupContext":false,"delegationAckFiller":false,"clientManagedHandoffs":true,"transport":{"type":"webrtc","sdp":sdp}}})).await
                    }
                    _ => {}
                }
                let q = &v["params"];
                match m {
                    "thread/realtime/sdp" => { let a = RTCSessionDescription::answer(q["sdp"].as_str().unwrap_or("").into()).map_err(|e| e.to_string())?; pc2.set_remote_description(a).await.map_err(|e| format!("bad answer: {e}"))? }
                    "thread/realtime/error" => return Err(format!("realtime: {}", q["message"].as_str().unwrap_or("?"))),
                    "thread/realtime/closed" => return Err(format!("realtime closed: {}", q["reason"].as_str().unwrap_or("?"))),
                    "thread/realtime/transcript/delta" if q["role"] == "user" => for o in words.delta(q["delta"].as_str().unwrap_or("")) { say(o) },
                    "thread/realtime/itemAdded" if q["item"]["type"] == "handoff_request" => for o in words.end(q["item"]["input_transcript"].as_str().unwrap_or("")) { say(o) },
                    "thread/realtime/transcript/done" if q["role"] == "user" => for o in words.end(q["text"].as_str().unwrap_or("")) { say(o) },
                    // Each sentence starts a Codex turn; nobody needs its answer, so it is stopped before it costs anything.
                    "turn/started" => { let t = th2.lock().await.clone(); put(&w2, json!({"id":7,"method":"turn/interrupt","params":{"threadId":t,"turnId":q["turn"]["id"]}})).await }
                    _ => {}
                }
            }
            Err("Codex exited".into())
        });
        tokio::select! {
            r = &mut reader => return r.map_err(|e| e.to_string())?,
            u = up_rx.recv() => if u != Some(true) { return Err("the call did not connect".into()) },
            _ = tokio::time::sleep(Duration::from_secs(120)) => return Err("the call did not connect within 2 minutes".into()),
        }
        say(json!({"ready": "codex"}));
        let feed = async {
            let (mut stdin, mut frames, mut b) = (tokio::io::stdin(), Frames::default(), vec![0u8; 960]);
            while stdin.read_exact(&mut b).await.is_ok() {
                for f in frames.push(&b) { let _ = track.write_sample(&Sample { data: f.into(), duration: Duration::from_millis(20), ..Default::default() }).await; }
            }
        };
        let r = tokio::select! {
            r = &mut reader => r.map_err(|e| e.to_string()).and_then(|r| r),
            u = up_rx.recv() => if u == Some(true) { Ok(()) } else { Err("the call dropped".into()) },
            _ = feed => Ok(()), // the sound ended: noground is closing
        };
        if let Some(t) = thread.lock().await.clone() { put(&w, json!({"id":9,"method":"thread/realtime/stop","params":{"threadId":t}})).await; }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = pc.close().await;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn unulaw(u: u8) -> i32 { let u = !u as i32; let s = (((u & 0x0f) << 3) + 0x84 << ((u >> 4) & 7)) - 0x84; if u & 0x80 != 0 { -s } else { s } }
    #[test]
    fn ulaw_round_trips_closely() {
        for x in [-32768i16, -20000, -1000, -10, 0, 10, 1000, 20000, 32767] { let y = unulaw(ulaw(x)); assert!((y - x as i32).abs() <= (x as i32).abs() / 16 + 8, "{x} -> {y}") }
        assert_eq!(ulaw(0), 0xff);
    }
    #[test]
    fn frames_are_20ms_of_8khz() {
        let mut f = Frames::default();
        assert_eq!((0..10).map(|_| f.push(&[0u8; 960]).len()).sum::<usize>(), 15); // 300 ms in, 15 frames of 160 bytes out
        assert!(f.push(&[1u8; 3]).is_empty()); // odd sizes are kept for later
        assert!(f.push(&[0u8; 1024]).iter().all(|x| x.len() == 160));
    }
    #[test]
    fn words_become_drafts_then_one_final() {
        let mut w = Words::default();
        assert_eq!(w.delta(" Open the"), vec![json!({"draft": "Open the"})]);
        assert_eq!(w.delta(" settings."), vec![json!({"draft": "Open the settings."})]);
        assert_eq!(w.end("Open the settings."), vec![json!({"final": "Open the settings."})]);
        assert_eq!(w.end(" Open the settings."), Vec::<Value>::new()); // the second notice of the same end
        assert_eq!(w.delta(" Now click"), vec![json!({"draft": "Now click"})]);
        assert_eq!(w.delta(" Continue"), vec![json!({"draft": "Now click Continue"})]);
        assert_eq!(w.delta(" ."), vec![json!({"draft": "Now click Continue."})]);
        // Codex's hand-off can still carry the sentence before; only this one is final.
        assert_eq!(w.end("Open the settings.  Now click Continue ."), vec![json!({"final": "Now click Continue."})]);
        assert_eq!(w.end(""), Vec::<Value>::new());
        let mut w = Words::default();
        assert_eq!(w.end(" Only the hand-off  heard this "), vec![json!({"final": "Only the hand-off heard this"})]);
    }
    #[test]
    fn stop_goes_out_once_without_waiting() {
        let mut w = Words::default();
        assert_eq!(w.delta(" Stop."), vec![json!({"stop": "Stop."})]);
        assert_eq!(w.end("Stop."), Vec::<Value>::new());
        assert_eq!(w.delta(" Don't stop the music now"), vec![json!({"draft": "Don't stop the music now"})]);
        assert_eq!(w.end(""), vec![json!({"final": "Don't stop the music now"})]);
    }
    #[test]
    fn login_status_must_be_chatgpt() {
        assert!(chatgpt_login("Logged in using ChatGPT\n"));
        assert!(!chatgpt_login("Logged in using an API key - sk-proj-***\n"));
        assert!(!chatgpt_login("Not logged in\n"));
    }
    #[test]
    fn codex_is_the_default_only_when_built_in_and_signed_in() {
        assert_eq!(engines("", true, true, "parakeet"), ["codex", "parakeet"]);
        assert_eq!(engines("", true, false, "parakeet"), ["parakeet"]);
        assert_eq!(engines("", false, true, "parakeet"), ["parakeet"]);
        assert_eq!(engines("codex", true, false, "parakeet"), ["codex", "parakeet"]);
        assert_eq!(engines("whisper", true, true, "parakeet"), ["whisper"]);
    }
}
