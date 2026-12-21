//! `open NAME`: starts an app by name and waits until it is in front, so the next line of the reply can use it.
//! Much faster than going through Spotlight or a launcher by hand. Only app names are accepted, never paths or links.

use std::{process::{Command, Stdio}, time::{Duration, Instant}};

/// An app name the model may ask for: letters, digits, spaces and a little punctuation, as app names have.
pub fn valid(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n.chars().count() <= 60 && !n.starts_with(['.', '-']) && n.chars().all(|c| c.is_alphanumeric() || " .-_&+'()".contains(c))
}

/// Starts the app and waits, at most 3 s, until it is in front. Returns whether it came to the front.
pub fn open(name: &str) -> bool {
    if !valid(name) { return false }
    let t = Instant::now();
    if !start(name) { return false }
    while t.elapsed() < Duration::from_secs(3) {
        if in_front(name) { return true }
        std::thread::sleep(Duration::from_millis(40));
    }
    false
}

fn quiet(c: &mut Command) -> bool { c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) }
fn output(c: &mut Command) -> String { c.stdin(Stdio::null()).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default() }

/// The same name, ignoring case, spaces and a trailing ".app".
pub fn same(a: &str, b: &str) -> bool {
    let n = |s: &str| s.trim().trim_end_matches(".app").to_lowercase().chars().filter(|c| !c.is_whitespace()).collect::<String>();
    n(a) == n(b)
}

#[cfg(target_os = "macos")]
fn start(name: &str) -> bool {
    // Look in the usual folders first, so "calculator" finds Calculator.app; Launch Services knows the rest.
    let home = std::env::var("HOME").unwrap_or_default();
    for d in ["/Applications".to_string(), "/System/Applications".into(), "/System/Applications/Utilities".into(), "/Applications/Utilities".into(), format!("{home}/Applications")] {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            if f.ends_with(".app") && same(&f, name) { return quiet(Command::new("/usr/bin/open").arg(e.path())) }
        }
    }
    quiet(Command::new("/usr/bin/open").args(["-a", name]))
}

#[cfg(target_os = "macos")]
fn in_front(name: &str) -> bool {
    let asn = output(Command::new("/usr/bin/lsappinfo").arg("front"));
    let asn = asn.trim();
    if asn.is_empty() { return false }
    front_name(&output(Command::new("/usr/bin/lsappinfo").args(["info", "-only", "name", asn]))).is_some_and(|n| same(&n, name))
}

/// The app's name from `lsappinfo info`, whose first line reads: "Calculator" ASN:0x0-0x79ac9a5: (in front)
pub fn front_name(info: &str) -> Option<String> {
    let l = info.lines().next()?.trim_start();
    Some(l.strip_prefix('"')?.split('"').next()?.to_string())
}

#[cfg(not(target_os = "macos"))]
fn start(name: &str) -> bool {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs = vec![format!("{home}/.local/share/applications")];
    dirs.extend(std::env::var("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into()).split(':').map(|d| format!("{d}/applications")));
    dirs.push("/var/lib/flatpak/exports/share/applications".into());
    for d in &dirs {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "desktop") { continue }
            let id = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let named = text.lines().any(|l| l.strip_prefix("Name=").is_some_and(|n| same(n, name)));
            if named || same(&id, name) || id.rsplit('.').next().is_some_and(|last| same(last, name)) {
                if quiet(Command::new("gtk-launch").arg(&id)) { return true }
            }
        }
    }
    // A program on the PATH with that name, such as "firefox".
    Command::new(name.to_lowercase().replace(' ', "-")).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

#[cfg(not(target_os = "macos"))]
fn in_front(_name: &str) -> bool { true } // the screen check that follows every action shows whether it opened
