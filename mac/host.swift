// The macOS side of noground: screen capture, input, accessibility, the overlay, the recorder and push-to-talk.
// It makes no decisions. Rust calls the ng_* functions and gets frames, user input and text back through three callbacks.
import AppKit
import ScreenCaptureKit
import AVFoundation
import Speech
import ApplicationServices
import Vision

typealias FrameFn = @convention(c) (UnsafePointer<UInt8>, Int32, Int32, Int32) -> Void
/// A screen frame, the password fields on it (x, y, width, height in screen points, four numbers each), how many, and
/// whether to hold it back: 1 when a password field has focus but cannot be measured, 2 when the app did not answer.
public typealias ScreenFn = @convention(c) (UnsafePointer<UInt8>, Int32, Int32, Int32, UnsafePointer<Double>?, Int32, Int32) -> Void
typealias UserFn = @convention(c) (Int32) -> Void
typealias TextFn = @convention(c) (UnsafePointer<CChar>) -> Void

let kTag: Int64 = 0x6E6F67726E64 // marks events we made, so the watcher can tell them from the user's
let orange = NSColor(srgbRed: 1, green: 0x4D/255.0, blue: 0, alpha: 1)
let paper = NSColor(srgbRed: 0xF4/255.0, green: 0xF1/255.0, blue: 0xEA/255.0, alpha: 1)
let ink = NSColor(srgbRed: 0x0B/255.0, green: 0x0B/255.0, blue: 0x0E/255.0, alpha: 1)

/// Explains the two permissions, opens the right settings page, and quits: macOS only applies them to a fresh start.
func askPermissions() {
    let ax = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
    let scr = CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess()
    NSApp.setActivationPolicy(.regular); NSApp.activate(ignoringOtherApps: true)
    let a = NSAlert(); a.messageText = "noground needs two permissions"
    a.informativeText = "To see your screen and use the mouse and keyboard, turn on noground under Accessibility and under Screen & System Audio Recording in System Settings, Privacy & Security. Then open noground again."
    a.addButton(withTitle: "Open System Settings"); a.addButton(withTitle: "Quit")
    if a.runModal() == .alertFirstButtonReturn { NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?" + (ax ? (scr ? "Privacy" : "Privacy_ScreenCapture") : "Privacy_Accessibility"))!) }
}
/// The first-run window. It lists what noground still needs, fixes each with one click, and restarts noground when
/// they are done, because macOS only applies Screen Recording to a fresh start. Nothing else runs until then.
final class Setup: NSObject {
    static let me = Setup()
    var win: NSWindow?, timer: Timer?, rows: [(check: () -> Bool, mark: NSTextField, button: NSButton)] = [], start: NSButton!
    var axOK: Bool { AXIsProcessTrusted() }
    var screenOK: Bool { CGPreflightScreenCaptureAccess() }
    /// Rust looks for Claude Code and Codex before it starts; this looks again after the user installs one.
    var modelOK: Bool {
        if ProcessInfo.processInfo.environment["NOGROUND_NO_MODEL"] == nil { return true }
        let h = NSHomeDirectory()
        return ["claude", "codex"].contains { t in ["\(h)/.local/bin", "/opt/homebrew/bin", "/usr/local/bin", "\(h)/.npm-global/bin", "\(h)/.bun/bin", "\(h)/.claude/local"].contains { FileManager.default.isExecutableFile(atPath: "\($0)/\(t)") } }
    }
    var needed: Bool { !(axOK && screenOK && modelOK) }

    func show() {
        setenv("NOGROUND_SETTING_UP", "1", 1) // so Rust waits for the user instead of giving up on the screen
        NSApp.setActivationPolicy(.regular); NSApp.activate(ignoringOtherApps: true)
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 520, height: 330), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        w.title = "Set up noground"; w.isReleasedWhenClosed = false
        let title = NSTextField(labelWithString: "Set up noground"); title.font = .systemFont(ofSize: 22, weight: .bold)
        let sub = NSTextField(wrappingLabelWithString: "Three steps, about a minute. noground runs through your own Claude Code or Codex. It needs no API key.")
        sub.textColor = .secondaryLabelColor
        let stack = NSStackView(views: [title, sub]); stack.orientation = .vertical; stack.alignment = .leading; stack.spacing = 14
        stack.setCustomSpacing(22, after: sub)
        for (label, button, check, act) in [
            ("Claude Code or Codex is installed", "Install Claude Code", { self.modelOK }, #selector(installModel)),
            ("noground may use the mouse and keyboard", "Allow", { self.axOK }, #selector(allowAX)),
            ("noground may see the screen", "Allow", { self.screenOK }, #selector(allowScreen)),
        ] as [(String, String, () -> Bool, Selector)] {
            let mark = NSTextField(labelWithString: ""); mark.font = .systemFont(ofSize: 16, weight: .bold); mark.widthAnchor.constraint(equalToConstant: 22).isActive = true
            let text = NSTextField(labelWithString: label); text.font = .systemFont(ofSize: 14)
            let b = NSButton(title: button, target: self, action: act); b.bezelStyle = .rounded
            let row = NSStackView(views: [mark, text, NSView(), b]); row.spacing = 8; row.widthAnchor.constraint(equalToConstant: 470).isActive = true
            stack.addArrangedSubview(row); rows.append((check, mark, b))
        }
        let note = NSTextField(wrappingLabelWithString: "macOS shows a switch for noground in System Settings. Turn it on, then come back here.")
        note.textColor = .secondaryLabelColor; note.font = .systemFont(ofSize: 12)
        start = NSButton(title: "Start noground", target: self, action: #selector(restart)); start.bezelStyle = .rounded; start.keyEquivalent = "\r"
        let quit = NSButton(title: "Quit", target: self, action: #selector(quitSetup)); quit.bezelStyle = .rounded
        let bottom = NSStackView(views: [NSView(), quit, start]); bottom.widthAnchor.constraint(equalToConstant: 470).isActive = true
        stack.setCustomSpacing(18, after: stack.arrangedSubviews.last!); stack.addArrangedSubview(note); stack.addArrangedSubview(bottom)
        stack.edgeInsets = NSEdgeInsets(top: 24, left: 25, bottom: 22, right: 25); w.contentView = stack
        w.center(); w.makeKeyAndOrderFront(nil); win = w
        refresh(); timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { _ in self.refresh() }
    }
    func refresh() {
        for r in rows { let ok = r.check(); r.mark.stringValue = ok ? "✓" : "○"; r.mark.textColor = ok ? .systemGreen : .tertiaryLabelColor; r.button.isHidden = ok }
        // Screen Recording often reads as off until noground restarts, so only the other two must be done to go on.
        start.isEnabled = axOK && modelOK
    }
    @objc func installModel() {
        // Anthropic's own installer, then Claude Code itself, which signs the user in.
        let f = NSTemporaryDirectory() + "install-claude-code.command"
        try? "#!/bin/zsh\ncurl -fsSL https://claude.ai/install.sh | bash && echo && echo 'Sign in below, then go back to noground.' && ~/.local/bin/claude\n".write(toFile: f, atomically: true, encoding: .utf8)
        chmod(f, 0o755); NSWorkspace.shared.open(URL(fileURLWithPath: f))
    }
    @objc func allowAX() { _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary); settings("Privacy_Accessibility") }
    @objc func allowScreen() { _ = CGRequestScreenCaptureAccess(); settings("Privacy_ScreenCapture") }
    func settings(_ pane: String) { NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)")!) }
    @objc func restart() {
        let b = Bundle.main.bundlePath
        if b.hasSuffix(".app") { for k in ["NOGROUND_SETUP", "NOGROUND_SETTING_UP", "NOGROUND_NO_MODEL"] { unsetenv(k) }; let p = Process(); p.executableURL = URL(fileURLWithPath: "/usr/bin/open"); p.arguments = ["-n", b]; try? p.run(); p.waitUntilExit() }
        else { fputs("setup is done; run noground again\n", stderr) }
        exit(0)
    }
    @objc func quitSetup() { exit(0) }
}
final class Host: NSObject, SCStreamOutput, SCStreamDelegate, SCRecordingOutputDelegate {
    static let me = Host()
    var onFrame: ScreenFn!, onUser: UserFn!, onText: TextFn!
    var scale = 2.0, size = CGSize.zero
    var stream: SCStream?, recorder: SCStream?, recording: SCRecordingOutput?
    let source = CGEventSource(stateID: .privateState)
    let q = DispatchQueue(label: "ng.frames", qos: .userInteractive)
    var recordPath = "", recordDone: (() -> Void)?
    var restarts: [TimeInterval] = [] // when the main stream was last restarted after macOS stopped it

    func say(_ s: String) { s.withCString { onText($0) } }

    func start() {
        if Setup.me.needed || ProcessInfo.processInfo.environment["NOGROUND_SETUP"] != nil { return Setup.me.show() } // NOGROUND_SETUP=1 shows it anyway
        let s = NSScreen.main!
        scale = s.backingScaleFactor; size = s.frame.size
        Overlay.me.open(on: s)
        Watcher.me.start()
        if ProcessInfo.processInfo.environment["NOGROUND_OPEN_TYPING"] != nil { DispatchQueue.main.asyncAfter(deadline: .now() + 1) { if Overlay.me.input == nil { Overlay.me.typeHere() }; Overlay.me.show(["caption": "Type what to do. To close noground, type quit, or use its icon in the menu bar."]) } }
        // Let the overlay window reach the window server first, so it can be left out of the capture.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { Task { do { try await self.capture() } catch { fputs("capture failed: \(error)\n", stderr); DispatchQueue.main.async { askPermissions(); exit(3) } } } }
    }
    func capture() async throws {
        let d = try await startMain()
        if !recordPath.isEmpty { // a second stream that keeps the overlay and the pointer, for demo videos
            let r = SCStreamConfiguration()
            r.width = Int(size.width * scale); r.height = Int(size.height * scale); r.minimumFrameInterval = CMTime(value: 1, timescale: 60); r.showsCursor = true
            let rs = SCStream(filter: SCContentFilter(display: d, excludingApplications: [], exceptingWindows: []), configuration: r, delegate: self)
            let rc = SCRecordingOutputConfiguration(); rc.outputURL = URL(fileURLWithPath: recordPath); rc.videoCodecType = .hevc; rc.outputFileType = .mov
            let ro = SCRecordingOutput(configuration: rc, delegate: self)
            try rs.addRecordingOutput(ro); try await rs.startCapture()
            recorder = rs; recording = ro
        }
    }
    /// The stream the model sees through: the whole main display, without our own overlay.
    @discardableResult func startMain() async throws -> SCDisplay {
        let c = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        let d = c.displays.first { $0.displayID == CGMainDisplayID() } ?? c.displays[0]
        let mine = c.applications.filter { $0.processID == getpid() }
        let cfg = SCStreamConfiguration()
        cfg.width = Int(size.width * scale); cfg.height = Int(size.height * scale)
        cfg.pixelFormat = kCVPixelFormatType_32BGRA
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: 240) // asking for exactly 60 delivered 30 on a 120 Hz display
        cfg.showsCursor = false; cfg.queueDepth = 4; cfg.colorSpaceName = CGColorSpace.sRGB
        let st = SCStream(filter: SCContentFilter(display: d, excludingApplications: mine, exceptingWindows: []), configuration: cfg, delegate: self)
        try st.addStreamOutput(self, type: .screen, sampleHandlerQueue: q)
        try await st.startCapture()
        stream = st
        return d
    }
    func stream(_ s: SCStream, didOutputSampleBuffer b: CMSampleBuffer, of t: SCStreamOutputType) {
        guard t == .screen, let a = CMSampleBufferGetSampleAttachmentsArray(b, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let raw = a.first?[.status] as? Int, SCFrameStatus(rawValue: raw) == .complete, let p = b.imageBuffer else { return }
        CVPixelBufferLockBaseAddress(p, .readOnly); defer { CVPixelBufferUnlockBaseAddress(p, .readOnly) }
        guard let m = CVPixelBufferGetBaseAddress(p) else { return }
        // Asked after the frame was taken, so a password field that had focus when it was taken is found.
        let (fields, hold) = Secrets.me.check()
        let nums = fields.flatMap { [$0.minX, $0.minY, $0.width, $0.height].map(Double.init) }
        nums.withUnsafeBufferPointer { b in onFrame(m.assumingMemoryBound(to: UInt8.self), Int32(CVPixelBufferGetWidth(p)), Int32(CVPixelBufferGetHeight(p)), Int32(CVPixelBufferGetBytesPerRow(p)), b.baseAddress, Int32(fields.count), hold) }
    }
    /// macOS sometimes ends a stream on its own (SCStreamErrorDomain -3821/-3822, seen when a save panel opens).
    /// That is not the user stopping us: start the main stream again, and give up only if it keeps failing.
    func stream(_ s: SCStream, didStopWithError e: Error) {
        fputs("capture stopped: \(e)\n", stderr)
        if s === recorder { recorder = nil; recording = nil; recordDone?(); return } // lose the demo video, keep working
        guard s === stream else { return }
        stream = nil
        let now = ProcessInfo.processInfo.systemUptime
        restarts = restarts.filter { now - $0 < 60 } + [now]
        if restarts.count > 3 { fputs("capture keeps stopping; giving up\n", stderr); onUser(3); return }
        Task {
            try? await Task.sleep(nanoseconds: 300_000_000)
            do { try await self.startMain(); fputs("capture restarted\n", stderr) }
            catch { fputs("capture restart failed: \(error)\n", stderr); self.onUser(3) }
        }
    }
    func recordingOutputDidFinishRecording(_ r: SCRecordingOutput) { recordDone?() }
    func quit() {
        Secrets.me.restore()
        let end = { DispatchQueue.main.async { NSApp.stop(nil); NSApp.postEvent(NSEvent.otherEvent(with: .applicationDefined, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0, context: nil, subtype: 0, data1: 0, data2: 0)!, atStart: true) } }
        guard let r = recorder else { return end() }
        recordDone = end
        Task { try? await r.stopCapture() }
        DispatchQueue.main.asyncAfter(deadline: .now() + 5) { end() }
    }
}

// Sees the user's own mouse and keyboard. Escape twice stops everything; anything else hands control back to the user.
final class Watcher {
    static let me = Watcher()
    var tap: CFMachPort?, lastEsc = 0.0, moved = 0.0, movedAt = 0.0, talking = false, lastTalk = 0.0
    var confirm: Int? // set while a yes/no box is open; Enter and Escape then answer it
    func start() {
        let kinds: [CGEventType] = [.mouseMoved, .leftMouseDown, .rightMouseDown, .leftMouseDragged, .scrollWheel, .keyDown, .flagsChanged]
        let mask = kinds.reduce(CGEventMask(0)) { $0 | (1 << $1.rawValue) }
        tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap, options: .defaultTap, eventsOfInterest: mask, callback: { _, t, e, _ in Watcher.me.see(t, e) ? nil : Unmanaged.passUnretained(e) }, userInfo: nil)
        guard let tap else { fputs("cannot watch for your input; refusing to run without a way to stop\n", stderr); askPermissions(); exit(4) }
        let th = Thread { CFRunLoopAddSource(CFRunLoopGetCurrent(), CFMachPortCreateRunLoopSource(nil, tap, 0), .commonModes); CGEvent.tapEnable(tap: tap, enable: true); CFRunLoopRun() }
        th.qualityOfService = .userInteractive; th.start()
    }
    /// Returns true to swallow the event.
    func see(_ t: CGEventType, _ e: CGEvent) -> Bool {
        if t == .tapDisabledByTimeout || t == .tapDisabledByUserInput { if let tap { CGEvent.tapEnable(tap: tap, enable: true) }; return false }
        if e.getIntegerValueField(.eventSourceUserData) == kTag { return false }
        let now = ProcessInfo.processInfo.systemUptime, key = e.getIntegerValueField(.keyboardEventKeycode), f = e.flags
        if t == .flagsChanged { // hold right Option to talk
            if key == 61 { let on = f.contains(.maskAlternate); if on != talking {
                talking = on
                if on, now - lastTalk < 0.35 { DispatchQueue.main.async { Voice.me.toggleFree() } } // two quick taps
                else { DispatchQueue.main.async { on ? Voice.me.begin() : Voice.me.end() } }
                if on { lastTalk = now }
            } }
            return false
        }
        if t == .keyDown {
            if key == 53 { if now - lastEsc < 0.4 { Host.me.onUser(1); lastEsc = 0; return true }; lastEsc = now }
            if let id = confirm, key == 36 || key == 53 { confirm = nil; Host.me.say(key == 36 ? "yes \(id)" : "no \(id)"); DispatchQueue.main.async { Overlay.me.closeBox() }; return true }
            if key == 49 && f.contains(.maskControl) && f.contains(.maskAlternate) { DispatchQueue.main.async { Overlay.me.typeHere() }; return true } // Ctrl+Option+Space
            if Overlay.me.typing { return false }
        }
        if t == .mouseMoved { // ignore a bumped desk: it takes 12 points within a fifth of a second
            if now - movedAt > 0.2 { moved = 0 }
            movedAt = now; moved += hypot(e.getDoubleValueField(.mouseEventDeltaX), e.getDoubleValueField(.mouseEventDeltaY))
            if moved < 12 { return false }
        }
        Host.me.onUser(0)
        return false
    }
}

// Draws on top of everything, ignores the mouse, and is left out of what the model sees.
final class Overlay: NSObject, NSTextFieldDelegate {
    static let me = Overlay()
    var win: NSPanel!, root: CALayer!, hud: CATextLayer!, pill: CALayer!, eye: CAShapeLayer!, caption: CATextLayer!, box: CALayer?
    var input: NSPanel?, typing = false, H = 0.0, W = 0.0, live = ["label": "", "per_s": 0, "actions": 0, "turns": 0, "tokens": 0, "react": 0] as [String: Any], hold: DispatchWorkItem?
    final class Key: NSPanel { override var canBecomeKey: Bool { true } }

    var status: NSStatusItem?
    /// The menu bar icon: the one place to find and quit noground when it has no window.
    func menu() {
        let i = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength); status = i
        let m = mark(); let im = NSImage(size: NSSize(width: 21, height: 18), flipped: false) { _ in guard let c = NSGraphicsContext.current?.cgContext else { return false }; c.addPath(m); c.fillPath(); return true }
        im.isTemplate = true; i.button?.image = im
        let n = NSMenu()
        for (t, a) in [("Type an instruction", #selector(menuType)), ("Hands-free voice on or off", #selector(menuVoice)), ("Stop now", #selector(menuStop))] { let x = NSMenuItem(title: t, action: a, keyEquivalent: ""); x.target = self; n.addItem(x) }
        n.addItem(.separator()); let x = NSMenuItem(title: "Quit noground", action: #selector(menuQuit), keyEquivalent: "q"); x.target = self; n.addItem(x)
        i.menu = n
    }
    @objc func menuType() { typeHere() }
    @objc func menuVoice() { Voice.me.toggleFree() }
    @objc func menuStop() { Host.me.onUser(2) }
    @objc func menuQuit() { Host.me.onUser(5); raise(SIGINT) }
    func font(_ s: CGFloat, _ w: NSFont.Weight = .semibold) -> NSFont { NSFont.monospacedDigitSystemFont(ofSize: s, weight: w) }
    func open(on s: NSScreen) {
        H = s.frame.height; W = s.frame.width
        win = NSPanel(contentRect: s.frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        win.level = .screenSaver; win.isOpaque = false; win.backgroundColor = .clear; win.ignoresMouseEvents = true; win.hasShadow = false
        win.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]; win.hidesOnDeactivate = false
        let v = NSView(frame: s.frame); v.wantsLayer = true; win.contentView = v; root = v.layer!
        pill = CALayer(); pill.backgroundColor = ink.withAlphaComponent(0.92).cgColor; pill.cornerRadius = 17; pill.frame = CGRect(x: W/2 - 250, y: H - 78, width: 500, height: 34); root.addSublayer(pill)
        let m = CAShapeLayer(); m.path = mark(); m.fillColor = orange.cgColor; m.frame = CGRect(x: 14, y: 8, width: 21, height: 18); pill.addSublayer(m)
        hud = text("noground", 13, paper); hud.frame = CGRect(x: 44, y: 8, width: 450, height: 18); pill.addSublayer(hud)
        eye = CAShapeLayer(); eye.strokeColor = orange.withAlphaComponent(0.8).cgColor; eye.fillColor = nil; eye.lineWidth = 2; eye.lineDashPattern = [10, 6]; root.addSublayer(eye)
        caption = text("", 20, paper); caption.alignmentMode = .center; caption.isWrapped = true; caption.backgroundColor = ink.withAlphaComponent(0.88).cgColor; caption.cornerRadius = 12; caption.opacity = 0; root.addSublayer(caption)
        win.orderFrontRegardless()
        draw(); menu()
    }
    func mark() -> CGPath { // the logo, flipped for AppKit
        let p = CGMutablePath(), k = 0.145; func P(_ x: Double, _ y: Double) -> CGPoint { CGPoint(x: x*k, y: (124 - y)*k) }
        p.move(to: P(0,0)); p.addLine(to: P(42,0)); p.addLine(to: P(42,14)); p.addCurve(to: P(84,-4), control1: P(52,3), control2: P(66,-4)); p.addCurve(to: P(144,59), control1: P(120,-4), control2: P(144,21))
        for (x,y) in [(144,124),(101,124),(86,91),(120,89),(42,28),(42,124),(0,124)] { p.addLine(to: P(Double(x),Double(y))) }
        p.closeSubpath(); return p
    }
    func text(_ s: String, _ size: CGFloat, _ c: NSColor) -> CATextLayer { let t = CATextLayer(); t.string = s; t.font = font(size); t.fontSize = size; t.foregroundColor = c.cgColor; t.contentsScale = Host.me.scale; t.actions = ["contents": NSNull(), "string": NSNull(), "bounds": NSNull(), "position": NSNull()]; return t }
    func draw() {
        let l = live["label"] as? String ?? "", n = { (k: String) in (self.live[k] as? NSNumber)?.intValue ?? 0 }
        let name = l == "REFLEX" ? "REFLEX (set by model)" : l
        hud.string = name.isEmpty ? "noground   ready" : "\(name)   \(n("per_s"))/s   \(n("actions")) actions   \(n("turns")) looks   \(n("tokens")/1000)k tokens"
    }
    func show(_ d: [String: Any]) {
        CATransaction.begin(); CATransaction.setDisableActions(true); defer { CATransaction.commit() }
        if let h = d["hud"] as? [String: Any] { for (k, v) in h { if k == "label", (v as? String) == "" { continue }; live[k] = v }; draw() }
        if let e = d["eye"] as? [Double] { eye.path = CGPath(roundedRect: CGRect(x: e[0], y: H - e[1] - e[3], width: e[2], height: e[3]), cornerWidth: 10, cornerHeight: 10, transform: nil) }
        if let p = d["tap"] as? [Double] { ripple(p[0], H - p[1], d["label"] as? String == "REFLEX") }
        if let t = d["caption"] as? String { speak(t, 4) }
        if d["hush"] != nil { Mouth.me.hush() }
        if let t = d["speak"] as? String { Mouth.me.say(t) }
        if let t = d["ask"] as? String { speak(t + "\n(hold right Option to answer, or press Ctrl+Option+Space to type)", 600) }
        if let t = d["done"] as? String { speak(t.isEmpty ? "Done" : t, 5) }
        if d["state"] as? String == "stopped" { Mouth.me.hush() }
        if d["state"] as? String == "stopped" { speak("Stopped", 2); closeBox() }
        if let id = d["confirm"] as? Int { askBox(d["label"] as? String ?? ""); Watcher.me.confirm = id } else if d["hud"] != nil, Watcher.me.confirm == nil { closeBox() }
        if let m = d["mark"] as? [Double] { note(CGRect(x: m[0] - 22, y: H - m[1] - 22, width: 44, height: 44), d["text"] as? String ?? "", 22) }
        if let b = d["box"] as? [[Double]], b.count == 2 { note(CGRect(x: b[0][0], y: H - b[1][1], width: b[1][0] - b[0][0], height: b[1][1] - b[0][1]), d["text"] as? String ?? "", 8) }
    }
    func fade(_ l: CALayer, _ secs: Double, grow: CGFloat? = nil) {
        l.opacity = 0
        let a = CABasicAnimation(keyPath: "opacity"); a.fromValue = 1; a.toValue = 0; a.duration = secs; l.add(a, forKey: "o")
        if let g = grow { let s = CABasicAnimation(keyPath: "transform.scale"); s.fromValue = 0.3; s.toValue = g; s.duration = secs; s.timingFunction = CAMediaTimingFunction(name: .easeOut); l.add(s, forKey: "s") }
        DispatchQueue.main.asyncAfter(deadline: .now() + secs) { l.removeFromSuperlayer() }
    }
    func ripple(_ x: Double, _ y: Double, _ reflex: Bool) {
        let r = CAShapeLayer(); r.frame = CGRect(x: x - 26, y: y - 26, width: 52, height: 52); r.path = CGPath(ellipseIn: r.bounds.insetBy(dx: 3, dy: 3), transform: nil)
        r.strokeColor = (reflex ? paper : orange).cgColor; r.fillColor = orange.withAlphaComponent(0.25).cgColor; r.lineWidth = 3; root.addSublayer(r); fade(r, 0.45, grow: 1.1)
    }
    func note(_ r: CGRect, _ s: String, _ radius: CGFloat) {
        let b = CAShapeLayer(); b.frame = r; b.path = CGPath(roundedRect: CGRect(origin: .zero, size: r.size), cornerWidth: min(radius, r.width/2), cornerHeight: min(radius, r.height/2), transform: nil); b.strokeColor = orange.cgColor; b.fillColor = nil; b.lineWidth = 3; root.addSublayer(b)
        let t = text(s, 15, ink); t.backgroundColor = orange.cgColor; t.cornerRadius = 6; t.alignmentMode = .center
        let w = (s as NSString).size(withAttributes: [.font: font(15)]).width + 16; t.frame = CGRect(x: min(max(8, r.midX - w/2), W - w - 8), y: r.minY - 28 < 8 ? r.maxY + 6 : r.minY - 28, width: w, height: 22); root.addSublayer(t)
        DispatchQueue.main.asyncAfter(deadline: .now() + 4) { self.fade(b, 0.4); self.fade(t, 0.4) }
    }
    func speak(_ s: String, _ secs: Double) {
        hold?.cancel()
        let w = min(900, W - 80), r = (s as NSString).boundingRect(with: CGSize(width: w - 32, height: 400), options: .usesLineFragmentOrigin, attributes: [.font: font(20)])
        let cw = r.width + 40; caption.string = s; caption.frame = CGRect(x: (W - cw)/2, y: 110, width: cw, height: r.height + 10); caption.opacity = 1
        let h = DispatchWorkItem { self.caption.opacity = 0 }; hold = h; DispatchQueue.main.asyncAfter(deadline: .now() + secs, execute: h)
    }
    func askBox(_ l: String) {
        closeBox()
        let b = CALayer(); b.backgroundColor = ink.cgColor; b.borderColor = orange.cgColor; b.borderWidth = 2; b.cornerRadius = 16; b.frame = CGRect(x: W/2 - 260, y: H/2 - 60, width: 520, height: 120)
        let t = text("OK to \(l)?", 20, paper); t.alignmentMode = .center; t.frame = CGRect(x: 16, y: 66, width: 488, height: 28); b.addSublayer(t)
        let u = text("Enter = yes     Escape = no", 15, orange); u.alignmentMode = .center; u.frame = CGRect(x: 16, y: 26, width: 488, height: 22); b.addSublayer(u)
        root.addSublayer(b); box = b
    }
    func closeBox() { Watcher.me.confirm = nil; box?.removeFromSuperlayer(); box = nil }
    func typeHere() {
        if let i = input { i.close(); input = nil; typing = false; return }
        let p = Key(contentRect: NSRect(x: W/2 - 300, y: 180, width: 600, height: 48), styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        p.level = .screenSaver; p.backgroundColor = ink; p.hasShadow = true
        let f = NSTextField(frame: NSRect(x: 16, y: 10, width: 568, height: 28)); f.isBordered = false; f.drawsBackground = false; f.focusRingType = .none; f.textColor = paper; f.font = font(18); f.placeholderString = "Tell noground what to do"; f.target = self; f.action = #selector(entered(_:))
        p.contentView!.addSubview(f); input = p; typing = true; p.makeKeyAndOrderFront(nil); p.makeFirstResponder(f)
    }
    @objc func entered(_ f: NSTextField) { let s = f.stringValue; input?.close(); input = nil; typing = false; Voice.command(s) }
}

// Push to talk, or hands-free. Speech is recognized on this Mac; if that is not possible it stays off.
final class Voice {
    static let me = Voice()
    let engine = AVAudioEngine(), rec = SFSpeechRecognizer(locale: Locale(identifier: "en-US"))
    var req: SFSpeechAudioBufferRecognitionRequest?, task: SFSpeechRecognitionTask?, heard = "", changed = 0.0, free = false, running = false, round = 0, timer: Timer?, drafted = "", used = "" // `used`: the part of `heard` already acted on
    let early = 0.25, pause = 0.8 // seconds without a new word before Claude starts thinking, and seconds without a new word that count as "finished talking"
    var now: Double { ProcessInfo.processInfo.systemUptime }

    /// "stop", "please stop", "stop it": up to three words, one of them stop. Longer sentences are instructions ("stop at the second one").
    static func isStop(_ s: String) -> Bool { let w = s.lowercased().split { !$0.isLetter }; return w.count <= 3 && w.contains("stop") }
    static func command(_ raw: String) {
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines); if s.isEmpty { return }
        let k = s.lowercased().trimmingCharacters(in: .punctuationCharacters)
        fputs("heard: \(s)\n", stderr)
        if isStop(k) { return Host.me.onUser(4) }
        if ["quit", "quit noground", "close noground", "exit noground"].contains(k) { return Overlay.me.menuQuit() }
        if let id = Watcher.me.confirm {
            if ["yes", "do it", "send it", "go ahead", "yeah", "yep"].contains(k) { Overlay.me.closeBox(); return Host.me.say("yes \(id)") }
            if ["no", "cancel", "don't", "nope"].contains(k) { Overlay.me.closeBox(); return Host.me.say("no \(id)") }
        }
        if ["go on", "continue", "resume", "keep going"].contains(k) { return Host.me.say("resume") }
        Overlay.me.show(["caption": "\u{201C}\(s)\u{201D}"]); Host.me.say("steer \(s.replacingOccurrences(of: "\n", with: " "))")
    }
    /// Asks once for the two permissions, then runs `go` on the main thread if both were given.
    func allowed(_ go: @escaping () -> Void) {
        SFSpeechRecognizer.requestAuthorization { a in
            guard a == .authorized, self.rec?.supportsOnDeviceRecognition == true else { fputs("voice is off: allow Speech Recognition for noground in System Settings\n", stderr); DispatchQueue.main.async { Overlay.me.show(["caption": "Voice is off. Allow Speech Recognition for noground."]) }; return }
            if ProcessInfo.processInfo.environment["NOGROUND_VOICE_FILE"] != nil { return DispatchQueue.main.async(execute: go) }
            AVCaptureDevice.requestAccess(for: .audio) { ok in if ok { DispatchQueue.main.async(execute: go) } else { fputs("voice is off: allow the microphone for noground in System Settings\n", stderr) } }
        }
    }
    func begin() { allowed { self.listen() } }
    func toggleFree() { if free { free = false; stop(); Overlay.me.show(["caption": "Hands-free off"]) } else { free = true; allowed { self.listen() } } }

    private func listen() {
        guard !running else { return }
        running = true; newRound()
        if let path = ProcessInfo.processInfo.environment["NOGROUND_VOICE_FILE"], let f = try? AVAudioFile(forReading: URL(fileURLWithPath: path)) { // tests: a recording stands in for the microphone, at real speed
            Thread.detachNewThread { while let b = AVAudioPCMBuffer(pcmFormat: f.processingFormat, frameCapacity: 2048), (try? f.read(into: b)) != nil, b.frameLength > 0 { self.req?.append(b); usleep(UInt32(Double(b.frameLength) / f.processingFormat.sampleRate * 1e6)) } }
        } else {
            let n = engine.inputNode; n.installTap(onBus: 0, bufferSize: 1024, format: n.outputFormat(forBus: 0)) { b, _ in self.req?.append(b) }
            engine.prepare(); do { try engine.start() } catch { fputs("microphone failed: \(error)\n", stderr); running = false; return }
        }
        Overlay.me.show(["caption": free ? "Listening. Just talk." : "Listening"])
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { _ in 
            guard self.free, !self.fresh.isEmpty else { return }
            let quiet = self.now - self.changed
            if quiet > self.pause { self.commit() }
            // Short phrases may be answers or commands ("yes", "stop"), so those wait for the full pause.
            else if quiet > self.early, self.drafted != self.fresh, self.fresh.split(separator: " ").count >= 3, Watcher.me.confirm == nil { self.drafted = self.fresh; Host.me.say("draft \(self.fresh)") }
         }
    }
    private func newRound() {
        round += 1; heard = ""; used = ""; changed = now; task?.cancel()
        let r = SFSpeechAudioBufferRecognitionRequest(); r.requiresOnDeviceRecognition = true; r.shouldReportPartialResults = true
        r.contextualStrings = ["noground", "go on", "send it", "stop"]; req = r
        let mine = round
        task = rec?.recognitionTask(with: r) { res, err in DispatchQueue.main.async {
            guard mine == self.round else { return }
            if let t = res?.bestTranscription.formattedString, t != self.heard, !t.isEmpty {
                self.heard = t; self.changed = self.now
                if Voice.isStop(self.fresh) { fputs("heard: \(self.fresh)\n", stderr); self.used = t; Host.me.onUser(6) } // no need to wait for a pause
            }
            if err != nil || res?.isFinal == true, self.running, self.free { if !self.fresh.isEmpty { Voice.command(self.fresh) }; self.newRound() } // it ends by itself now and then; start again
        } }
    }
    /// What was said since the last instruction. The recognizer keeps one growing text, which it sometimes starts over after a silence.
    private var fresh: String {
        let a = heard.split(separator: " "), b = used.split(separator: " ")
        let same = zip(a, b).filter { $0.lowercased() == $1.lowercased() }.count
        let kept = !b.isEmpty && a.count >= b.count && same * 2 >= b.count // a few corrected words still count as the same text
        return (kept ? a.dropFirst(b.count) : a[...]).joined(separator: " ")
    }
    private func commit() {
        let h = fresh; used = heard
        if !drafted.isEmpty { if h != drafted { Host.me.say("draft \(h)") }; fputs("heard: \(h)\n", stderr); Overlay.me.show(["caption": "\u{201C}\(h)\u{201D}"]); Host.me.say("commit") } else { Voice.command(h) }
        drafted = ""; if heard.count > 1500 { newRound() } }
    private func stop() { guard running else { return }; running = false; timer?.invalidate(); engine.inputNode.removeTap(onBus: 0); engine.stop(); round += 1; req?.endAudio(); req = nil; task?.cancel(); task = nil }
    /// The talk key was released: give the recognizer a moment to finish the last word.
    func end() { guard running, !free else { return }; DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { let h = self.fresh; self.stop(); Voice.command(h) } }
}

// Says replies out loud, with the system voice or a program of your choice that reads text on its input.
final class Mouth: NSObject, AVSpeechSynthesizerDelegate {
    static let me = Mouth()
    let synth = AVSpeechSynthesizer(); var proc: Process?
    override init() { super.init(); synth.delegate = self }
    func say(_ t: String) {
        hush()
        if let c = ProcessInfo.processInfo.environment["NOGROUND_VOICE_COMMAND"] {
            let p = Process(), i = Pipe(); p.executableURL = URL(fileURLWithPath: "/bin/sh"); p.arguments = ["-c", "exec " + c]; p.standardInput = i
            p.terminationHandler = { _ in Host.me.say("spoke") }
            do { try p.run(); proc = p; i.fileHandleForWriting.write(t.data(using: .utf8)!); try? i.fileHandleForWriting.close() } catch { fputs("the voice command failed: \(error)\n", stderr) }
        } else { let u = AVSpeechUtterance(string: t); u.voice = AVSpeechSynthesisVoice(language: "en-US"); u.rate = 0.54; synth.speak(u) }
    }
    func hush() { if synth.isSpeaking { synth.stopSpeaking(at: .immediate) }; if let p = proc, p.isRunning { p.terminate() }; proc = nil }
    func speechSynthesizer(_ s: AVSpeechSynthesizer, didFinish u: AVSpeechUtterance) { Host.me.say("spoke") }
    func speechSynthesizer(_ s: AVSpeechSynthesizer, didCancel u: AVSpeechUtterance) { Host.me.say("spoke") }
}
/// The camera, small and about 12 times a second. The green light is on for as long as it runs.
final class Eye: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    static let me = Eye(); let s = AVCaptureSession(); var out: FrameFn!, last = 0.0
    func start(_ f: @escaping FrameFn) {
        out = f
        AVCaptureDevice.requestAccess(for: .video) { ok in
            guard ok, let d = AVCaptureDevice.default(for: .video), let i = try? AVCaptureDeviceInput(device: d) else { fputs("camera is off: allow the camera for noground in System Settings\n", stderr); DispatchQueue.main.async { Overlay.me.show(["caption": "Camera is off. Allow the camera for noground."]) }; return }
            self.s.beginConfiguration(); self.s.sessionPreset = .vga640x480; if self.s.canAddInput(i) { self.s.addInput(i) }
            let o = AVCaptureVideoDataOutput(); o.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA]; o.alwaysDiscardsLateVideoFrames = true
            o.setSampleBufferDelegate(self, queue: DispatchQueue(label: "ng.eye")); if self.s.canAddOutput(o) { self.s.addOutput(o) }
            self.s.commitConfiguration(); self.s.startRunning(); DispatchQueue.main.async { Overlay.me.show(["caption": "Camera on"]) }
        }
    }
    func captureOutput(_ o: AVCaptureOutput, didOutput b: CMSampleBuffer, from c: AVCaptureConnection) {
        let t = ProcessInfo.processInfo.systemUptime; guard t - last > 0.08, let p = b.imageBuffer else { return }; last = t
        CVPixelBufferLockBaseAddress(p, .readOnly); defer { CVPixelBufferUnlockBaseAddress(p, .readOnly) }
        guard let m = CVPixelBufferGetBaseAddress(p) else { return }
        out(m.assumingMemoryBound(to: UInt8.self), Int32(CVPixelBufferGetWidth(p)), Int32(CVPixelBufferGetHeight(p)), Int32(CVPixelBufferGetBytesPerRow(p)))
    }
}
@_cdecl("ng_camera") public func ng_camera(_ f: @escaping @convention(c) (UnsafePointer<UInt8>, Int32, Int32, Int32) -> Void) { Eye.me.start(f) }
let mic = AVAudioEngine()
/// Sends the microphone to a speech engine as 16 kHz mono 16-bit sound.
@_cdecl("ng_microphone") public func ng_microphone(_ pcm: @escaping @convention(c) (UnsafePointer<UInt8>, Int32) -> Void) {
    AVCaptureDevice.requestAccess(for: .audio) { ok in
        guard ok else { fputs("voice is off: allow the microphone for noground in System Settings\n", stderr); DispatchQueue.main.async { Overlay.me.show(["caption": "Voice is off. Allow the microphone for noground."]) }; return }
        let n = mic.inputNode; try? n.setVoiceProcessingEnabled(true) // removes most of our own voice from what is heard
        let f = n.outputFormat(forBus: 0), to = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000, channels: 1, interleaved: true)!
        let one = AVAudioFormat(standardFormatWithSampleRate: f.sampleRate, channels: 1)!
        guard let conv = AVAudioConverter(from: one, to: to) else { return }
        n.installTap(onBus: 0, bufferSize: 1024, format: f) { b, _ in
            guard let m = AVAudioPCMBuffer(pcmFormat: one, frameCapacity: b.frameLength), let src = b.floatChannelData, let out = AVAudioPCMBuffer(pcmFormat: to, frameCapacity: AVAudioFrameCount(Double(b.frameLength) * 16000 / f.sampleRate) + 32) else { return }
            m.frameLength = b.frameLength; memcpy(m.floatChannelData![0], src[0], Int(b.frameLength) * 4) // the first channel is the cleaned-up voice
            var used = false
            conv.convert(to: out, error: nil) { _, st in if used { st.pointee = .noDataNow; return nil }; used = true; st.pointee = .haveData; return m }
            if out.frameLength > 0 { out.int16ChannelData![0].withMemoryRebound(to: UInt8.self, capacity: Int(out.frameLength) * 2) { pcm($0, Int32(out.frameLength) * 2) } }
        }
        mic.prepare(); do { try mic.start() } catch { fputs("microphone failed: \(error)\n", stderr) }
    }
}

// ---- Password fields ----
// Finds the password fields on screen, so Rust can black them out of each frame before anything else sees it.
// The focused field is checked for every frame (an answer is reused for at most 30 ms) and fails closed: when it is a
// password field that cannot be measured, or its app does not answer in time, the frame is held back. Other password
// fields in the front window are found by a scan in the background, at most twice a second and within a fixed budget.
// The idea comes from Freefall's SecureFieldMask (MIT, github.com/walidboulanouar/freefall). This is a smaller version
// written for noground.
final class Secrets {
    static let me = Secrets()
    let wait: Float = 0.1 // seconds an app has to answer one question
    let secure = kAXSecureTextFieldSubrole as String
    // Used only on the frame queue.
    var checkedAt = -1.0, answer: (fields: [CGRect], hold: Int32, pid: pid_t) = ([], 0, 0)
    // Fields seen as password fields lately. A page that reveals a password often keeps the same field and only changes
    // its kind, so a field stays hidden while it keeps focus.
    var known: [AXUIElement] = []
    // Shared with the scan, under `lock`.
    let lock = NSLock(); var found: [CGRect] = [], foundPid: pid_t = 0, foundAt = -10.0, scanning = false
    var asked = Set<pid_t>(), turnedOn: [pid_t] = []
    let scanQ = DispatchQueue(label: "ng.secrets", qos: .utility)
    var now: Double { ProcessInfo.processInfo.systemUptime }

    /// For the next frame: the password fields to black out, in screen points, and whether to hold it back.
    func check() -> (fields: [CGRect], hold: Int32) {
        if now - checkedAt >= 0.03 { answer = focused(); checkedAt = now }
        let pid = answer.pid
        lock.lock()
        let others = foundPid == pid && now - foundAt < 1.5 ? found : []
        let due = pid > 0 && pid != getpid() && !scanning && (foundPid != pid || now - foundAt >= 0.5)
        if due { scanning = true }
        lock.unlock()
        if due { scanQ.async { self.scan(pid) } }
        return (answer.fields + others, answer.hold)
    }

    /// Reads an attribute. `ok` is false when the app failed to answer, which is not the same as having no value.
    func ask(_ e: AXUIElement, _ k: String) -> (ok: Bool, v: CFTypeRef?) {
        var v: CFTypeRef?
        switch AXUIElementCopyAttributeValue(e, k as CFString, &v) {
        case .success: return (true, v)
        case .noValue, .attributeUnsupported, .invalidUIElement: return (true, nil)
        default: return (false, nil)
        }
    }
    func isSecure(_ e: AXUIElement) -> Bool? {
        let s = ask(e, kAXSubroleAttribute); guard s.ok else { return nil }
        if s.v as? String == secure || known.contains(where: { CFEqual($0, e) }) { return true }
        let r = ask(e, kAXRoleAttribute); guard r.ok else { return nil }
        return r.v as? String == secure
    }
    /// Where an element is on screen, in points from the top left of the main display. Nil if that cannot be read.
    func place(_ e: AXUIElement) -> CGRect? {
        var o = CGPoint.zero, z = CGSize.zero
        guard let p = ask(e, kAXPositionAttribute).v, CFGetTypeID(p) == AXValueGetTypeID(), AXValueGetValue(p as! AXValue, .cgPoint, &o),
              let q = ask(e, kAXSizeAttribute).v, CFGetTypeID(q) == AXValueGetTypeID(), AXValueGetValue(q as! AXValue, .cgSize, &z) else { return nil }
        let r = CGRect(origin: o, size: z)
        return [r.minX, r.minY, r.width, r.height].allSatisfy(\.isFinite) && r.width > 0 && r.height > 0 ? r : nil
    }

    /// The focused element of the app that has focus, anywhere on screen.
    func focused() -> (fields: [CGRect], hold: Int32, pid: pid_t) {
        let a = ask(AXUIElementCreateSystemWide(), kAXFocusedApplicationAttribute)
        guard a.ok else { return ([], 2, answer.pid) }
        guard let app = element(a.v) else { return ([], 0, 0) } // nothing has focus
        var pid: pid_t = 0; AXUIElementGetPid(app, &pid)
        if pid == getpid() { return ([], 0, pid) } // our own typing box
        expose(pid)
        AXUIElementSetMessagingTimeout(app, wait)
        let f = ask(app, kAXFocusedUIElementAttribute)
        guard f.ok else { return ([], 2, pid) }
        guard var e = element(f.v) else { return ([], 0, pid) }
        // A browser may say the whole page has focus. Then ask the page, and any page inside it.
        for _ in 0..<4 {
            AXUIElementSetMessagingTimeout(e, wait)
            let r = ask(e, kAXRoleAttribute); guard r.ok else { return ([], 2, pid) }
            guard r.v as? String == "AXWebArea" else { break }
            let g = ask(e, kAXFocusedUIElementAttribute); guard g.ok else { return ([], 2, pid) }
            guard let inner = element(g.v), !CFEqual(inner, e) else { return ([], 0, pid) }
            e = inner
        }
        guard let s = isSecure(e) else { return ([], 2, pid) }
        guard s else { return ([], 0, pid) }
        if !known.contains(where: { CFEqual($0, e) }) { known = Array((known + [e]).suffix(8)) }
        guard let r = place(e) else { return ([], 1, pid) }
        return ([r], 0, pid)
    }

    /// Looks for password fields in the app's focused window, within 1500 elements and a quarter of a second.
    func scan(_ pid: pid_t) {
        var out: [CGRect] = []
        defer { lock.lock(); found = out; foundPid = pid; foundAt = now; scanning = false; lock.unlock() }
        let app = AXUIElementCreateApplication(pid); AXUIElementSetMessagingTimeout(app, wait)
        guard let win = element(ask(app, kAXFocusedWindowAttribute).v) else { return }
        let end = now + 0.25; var stack = [win], seen = 0
        while let e = stack.popLast(), seen < 1500, now < end {
            seen += 1; AXUIElementSetMessagingTimeout(e, wait)
            var vals: CFArray?
            guard AXUIElementCopyMultipleAttributeValues(e, [kAXRoleAttribute, kAXSubroleAttribute, kAXChildrenAttribute] as CFArray, AXCopyMultipleAttributeOptions(rawValue: 0), &vals) == .success,
                  let v = vals as? [Any], v.count == 3 else { continue }
            if v[0] as? String == secure || v[1] as? String == secure { if let r = place(e) { out.append(r) }; continue }
            // Web pages can be asked for their text fields directly, which is much faster than walking them.
            if v[0] as? String == "AXWebArea", let fields = textFields(e) {
                for f in fields where now < end { AXUIElementSetMessagingTimeout(f, wait); if ask(f, kAXSubroleAttribute).v as? String == secure, let r = place(f) { out.append(r) } }
                continue
            }
            if let kids = v[2] as? [AXUIElement] { stack += kids }
        }
    }
    func textFields(_ page: AXUIElement) -> [AXUIElement]? {
        let q: [String: Any] = ["AXSearchKey": "AXTextFieldSearchKey", "AXResultsLimit": 200, "AXDirection": "AXDirectionNext", "AXVisibleOnly": false, "AXImmediateDescendantsOnly": false]
        var v: CFTypeRef?
        guard AXUIElementCopyParameterizedAttributeValue(page, "AXUIElementsForSearchPredicate" as CFString, q as CFDictionary, &v) == .success else { return nil }
        return v as? [AXUIElement]
    }

    /// Chromium browsers and Electron apps describe their pages to Accessibility only when asked. Asks once per process,
    /// and remembers which ones it changed so `restore` can set them back. (AXEnhancedUserInterface is left alone: it
    /// also changes how some apps move and animate their windows.)
    func expose(_ pid: pid_t) {
        lock.lock(); let fresh = asked.insert(pid).inserted; lock.unlock()
        guard fresh, let a = NSRunningApplication(processIdentifier: pid) else { return }
        let chromium = ["com.google.Chrome", "com.google.Chrome.beta", "com.google.Chrome.dev", "com.google.Chrome.canary", "org.chromium.Chromium", "com.microsoft.edgemac", "com.brave.Browser", "company.thebrowser.Browser", "com.vivaldi.Vivaldi", "com.operasoftware.Opera"]
        let electron = a.bundleURL.map { FileManager.default.fileExists(atPath: $0.appendingPathComponent("Contents/Frameworks/Electron Framework.framework").path) } ?? false
        guard electron || chromium.contains(a.bundleIdentifier ?? "") else { return }
        let app = AXUIElementCreateApplication(pid); AXUIElementSetMessagingTimeout(app, wait)
        if ask(app, "AXManualAccessibility").v as? Bool == true { return }
        if AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue) == .success { lock.lock(); turnedOn.append(pid); lock.unlock() }
        else { lock.lock(); asked.remove(pid); lock.unlock() } // ask again next time
    }
    func restore() {
        lock.lock(); let l = turnedOn; turnedOn = []; lock.unlock()
        for pid in l { let app = AXUIElementCreateApplication(pid); AXUIElementSetMessagingTimeout(app, wait); AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanFalse) }
    }
}

// ---- Functions Rust calls ----
@_cdecl("ng_start") public func ng_start(_ rec: UnsafePointer<CChar>, _ steer: Bool, _ f: @escaping ScreenFn, _ u: @escaping @convention(c) (Int32) -> Void, _ t: @escaping @convention(c) (UnsafePointer<CChar>) -> Void) {
    Host.me.onFrame = f; Host.me.onUser = u; Host.me.onText = t; Host.me.recordPath = String(cString: rec)
    NSApplication.shared.setActivationPolicy(.accessory)
    AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 0.08)
    warmReader()
    Host.me.start()
}
@_cdecl("ng_loop") public func ng_loop() { NSApp.run() }
@_cdecl("ng_quit") public func ng_quit() { DispatchQueue.main.async { Host.me.quit() } }
@_cdecl("ng_scale") public func ng_scale() -> Double { Host.me.scale }
@_cdecl("ng_pointer") public func ng_pointer(_ x: UnsafeMutablePointer<Double>, _ y: UnsafeMutablePointer<Double>) { let p = CGEvent(source: nil)?.location ?? .zero; x.pointee = p.x; y.pointee = p.y }
func post(_ e: CGEvent?) { guard let e else { return }; e.setIntegerValueField(.eventSourceUserData, value: kTag); e.post(tap: .cghidEventTap) }
@_cdecl("ng_mouse") public func ng_mouse(_ kind: Int32, _ x: Double, _ y: Double, _ b: Int32, _ n: Int32) {
    let r = b == 1, t: CGEventType = kind == 0 ? .mouseMoved : kind == 3 ? .leftMouseDragged : kind == 1 ? (r ? .rightMouseDown : .leftMouseDown) : (r ? .rightMouseUp : .leftMouseUp)
    let e = CGEvent(mouseEventSource: Host.me.source, mouseType: t, mouseCursorPosition: CGPoint(x: x, y: y), mouseButton: r ? .right : .left)
    e?.flags = []; if n > 0 { e?.setIntegerValueField(.mouseEventClickState, value: Int64(n)) }
    post(e)
}
@_cdecl("ng_scroll") public func ng_scroll(_ x: Double, _ y: Double, _ dy: Int32, _ dx: Int32) { let e = CGEvent(scrollWheelEvent2Source: Host.me.source, units: .line, wheelCount: 2, wheel1: -dy * 3, wheel2: -dx * 3, wheel3: 0); e?.location = CGPoint(x: x, y: y); post(e) }
let codes: [String: CGKeyCode] = ["a":0,"s":1,"d":2,"f":3,"h":4,"g":5,"z":6,"x":7,"c":8,"v":9,"b":11,"q":12,"w":13,"e":14,"r":15,"y":16,"t":17,"1":18,"2":19,"3":20,"4":21,"6":22,"5":23,"=":24,"9":25,"7":26,"-":27,"8":28,"0":29,"]":30,"o":31,"u":32,"[":33,"i":34,"p":35,"enter":36,"l":37,"j":38,"'":39,"k":40,";":41,"\\":42,",":43,"/":44,"n":45,"m":46,".":47,"tab":48,"space":49,"`":50,"backspace":51,"esc":53,"star":67,"plus":69,"f5":96,"f6":97,"f7":98,"f3":99,"f8":100,"f9":101,"f11":103,"f10":109,"f12":111,"home":115,"pgup":116,"delete":117,"f4":118,"end":119,"f2":120,"pgdn":121,"f1":122,"left":123,"right":124,"down":125,"up":126]
@_cdecl("ng_key") public func ng_key(_ name: UnsafePointer<CChar>, _ down: Bool, _ m: Int32) {
    guard let c = codes[String(cString: name)] else { return }
    let e = CGEvent(keyboardEventSource: Host.me.source, virtualKey: c, keyDown: down); var f: CGEventFlags = []
    for (i, x) in [CGEventFlags.maskCommand, .maskControl, .maskAlternate, .maskShift, .maskSecondaryFn].enumerated() where m & (1 << Int32(i)) != 0 { f.insert(x) }
    if [115,116,117,119,121,123,124,125,126].contains(c) { f.insert(.maskSecondaryFn) }
    if [123,124,125,126].contains(c) { f.insert(.maskNumericPad) }
    e?.flags = f; post(e)
}
/// The US key for a character, and whether it needs Shift. Sent along with the character, because some apps
/// (Calculator, games) go by the key and ignore the character.
let shifted: [Character: String] = ["*":"8","+":"=","!":"1","@":"2","#":"3","$":"4","%":"5","^":"6","&":"7","(":"9",")":"0","_":"-","{":"[","}":"]","|":"\\",":":";","\"":"'","<":",",">":".","?":"/","~":"`"]
func keyFor(_ ch: Character) -> (CGKeyCode, Bool)? {
    guard ch.isASCII else { return nil }
    if ch == " " { return codes["space"].map { ($0, false) } }
    if let b = shifted[ch], let c = codes[b] { return (c, true) }
    if ch.isUppercase, let c = codes[String(ch).lowercased()] { return (c, true) }
    return codes[String(ch)].map { ($0, false) }
}
@_cdecl("ng_text") public func ng_text(_ s: UnsafePointer<CChar>) {
    let text = String(cString: s)
    var run: [UInt16] = []
    func send(_ u: [UInt16], _ code: CGKeyCode, _ shift: Bool) {
        for d in [true, false] { let e = CGEvent(keyboardEventSource: Host.me.source, virtualKey: code, keyDown: d); e?.flags = shift ? .maskShift : []; e?.keyboardSetUnicodeString(stringLength: u.count, unicodeString: u); post(e) }
    }
    func flush() { if !run.isEmpty { send(run, 0, false); run = [] } }
    for ch in text {
        if let (code, shift) = keyFor(ch) { flush(); send(Array(String(ch).utf16), code, shift) } else { run += Array(String(ch).utf16) }
    }
    flush()
}
var axSilent = false // the app did not answer in time, which is not the same as having nothing to say
func attr(_ e: AXUIElement, _ k: String) -> CFTypeRef? { var v: CFTypeRef?; let r = AXUIElementCopyAttributeValue(e, k as CFString, &v); if r == .cannotComplete { axSilent = true }; return r == .success ? v : nil }
func element(_ v: CFTypeRef?) -> AXUIElement? { guard let v, CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }; return (v as! AXUIElement) }
func labels(_ e: AXUIElement) -> [String] { [kAXTitleAttribute, kAXDescriptionAttribute, kAXHelpAttribute].compactMap { attr(e, $0) as? String }.filter { !$0.isEmpty } }
@_cdecl("ng_probe") public func ng_probe(_ x: Double, _ y: Double, _ focus: Bool, _ out: UnsafeMutablePointer<CChar>, _ len: Int32) {
    axSilent = false
    var d = probe(x, y, focus)
    if axSilent { // a busy app: ask once more and give it time
        let sys = AXUIElementCreateSystemWide(); AXUIElementSetMessagingTimeout(sys, 0.5); axSilent = false
        d = probe(x, y, focus); AXUIElementSetMessagingTimeout(sys, 0.08)
    }
    d["silent"] = axSilent
    let s = (try? JSONSerialization.data(withJSONObject: d)).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
    _ = s.withCString { strlcpy(out, $0, Int(len)) }
}
func probe(_ x: Double, _ y: Double, _ focus: Bool) -> [String: Any] {
    var d: [String: Any] = [:]; let sys = AXUIElementCreateSystemWide(); var el: AXUIElement?
    if focus { el = element(attr(sys, kAXFocusedUIElementAttribute)) } else if AXUIElementCopyElementAtPosition(sys, Float(x), Float(y), &el) == .cannotComplete { axSilent = true }
    var pid: pid_t = 0
    if let e = el {
        AXUIElementGetPid(e, &pid)
        let role = attr(e, kAXRoleAttribute) as? String ?? ""; d["role"] = role
        d["secure"] = attr(e, kAXSubroleAttribute) as? String == kAXSecureTextFieldSubrole
        var l = labels(e)
        // A label inside a button is often a separate piece of text, so look at what it is and at its button.
        if !focus, role == "AXStaticText", let v = attr(e, kAXValueAttribute) as? String { l.append(v) }
        var p = element(attr(e, kAXParentAttribute))
        for _ in 0..<2 { if let q = p, ["AXButton", "AXMenuItem", "AXLink", "AXPopUpButton", "AXMenuButton"].contains(attr(q, kAXRoleAttribute) as? String ?? "") { l += labels(q) }; p = p.flatMap { element(attr($0, kAXParentAttribute)) } }
        d["labels"] = l
        if focus, let w = element(attr(e, kAXWindowAttribute)), let b = element(attr(w, kAXDefaultButtonAttribute)) { d["default"] = labels(b).first ?? "" }
    } else if focus { pid = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0 }
    d["app"] = NSRunningApplication(processIdentifier: pid)?.localizedName ?? ""
    return d
}
@_cdecl("ng_show") public func ng_show(_ j: UnsafePointer<CChar>) {
    guard let d = (try? JSONSerialization.jsonObject(with: Data(bytes: j, count: strlen(j)))) as? [String: Any] else { return }
    DispatchQueue.main.async { Overlay.me.show(d) }
}

@_cdecl("ng_hands_free") public func ng_hands_free() { DispatchQueue.main.async { if !Voice.me.free { Voice.me.toggleFree() } } }
// macOS prepares its text recognizer the first time a program uses it, which can take a minute. That happens here, out of the way.
var readerReady = false
func warmReader() { Thread.detachNewThread {
    let c = CGContext(data: nil, width: 200, height: 60, bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    let r = VNRecognizeTextRequest(); r.recognitionLevel = .accurate; r.usesLanguageCorrection = false
    try? VNImageRequestHandler(cgImage: c.makeImage()!).perform([r]); readerReady = true
} }
/// Reads the words on a picture of the screen, on this Mac. Gives [text, x, y, width, height, line] for each word, in pixels.
@_cdecl("ng_read") public func ng_read(_ p: UnsafePointer<UInt8>, _ w: Int32, _ h: Int32, _ out: UnsafeMutablePointer<CChar>, _ len: Int32) {
    out.pointee = 0
    guard readerReady else { return }
    let W = Int(w), H = Int(h)
    guard let data = CGDataProvider(dataInfo: nil, data: p, size: W*H*4, releaseData: { _, _, _ in }),
          let im = CGImage(width: W, height: H, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: W*4, space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue), provider: data, decode: nil, shouldInterpolate: false, intent: .defaultIntent) else { return }
    let r = VNRecognizeTextRequest(); r.recognitionLevel = .accurate; r.usesLanguageCorrection = false; r.minimumTextHeight = Float(12 / Double(H)) // nothing smaller than 6 points
    try? VNImageRequestHandler(cgImage: im).perform([r])
    var v: [[Any]] = []
    for (n, o) in (r.results ?? []).enumerated() {
        guard let c = o.topCandidates(1).first else { continue }
        c.string.enumerateSubstrings(in: c.string.startIndex..., options: .byWords) { s, range, _, _ in
            guard let s, let b = try? c.boundingBox(for: range)?.boundingBox else { return }
            v.append([s, b.minX * Double(W), (1 - b.maxY) * Double(H), b.width * Double(W), b.height * Double(H), n])
        }
    }
    if let j = try? JSONSerialization.data(withJSONObject: v), let t = String(data: j, encoding: .utf8) { _ = t.withCString { strlcpy(out, $0, Int(len)) } }
}
// For tests only: an event without our tag, exactly as if the user had made it. 0 = move the mouse, 1 = Enter, 2 = Escape twice, 3 = Escape once.
@_cdecl("ng_fake_user") public func ng_fake_user(_ k: Int32) {
    func key(_ c: CGKeyCode) { for d in [true, false] { CGEvent(keyboardEventSource: nil, virtualKey: c, keyDown: d)?.post(tap: .cghidEventTap); usleep(20000) } }
    if k == 0 { let p = CGEvent(source: nil)?.location ?? .zero; for i in 1...8 { let e = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: CGPoint(x: p.x + Double(i*5), y: p.y), mouseButton: .left); e?.setIntegerValueField(.mouseEventDeltaX, value: 5); e?.post(tap: .cghidEventTap); usleep(8000) } }
    if k == 1 { key(36) }; if k == 3 { key(53) }; if k == 2 { key(53); key(53) }
}
