# noground

![noground](media/logo/noground-logo.png)

A frontier model using your computer in real time.

noground shows Claude (or GPT through Codex) a small picture of your screen and runs what it writes back, line by line, as the words arrive. It talks to Claude by running your own installed copy of Claude Code, unmodified; noground never sees your login. The app makes no tool calls and uses no API keys. The model makes every decision; local code only carries them out, pauses them or refuses them.

[**Website and videos**](https://tcmartin.github.io/noground/) · [**Download for Mac or Linux**](https://github.com/tcmartin/noground/releases/latest) · [**SDK for Python and TypeScript**](#build-it-into-your-product)

Install on Mac or Linux with one line. It checks the download against the release checksums and needs no sudo:

```bash
curl -fsSL https://tcmartin.github.io/noground/install.sh | sh
```

## What you need

- A Mac with Apple silicon on macOS 15 or later, or Linux with an X11 screen
- [Claude Code](https://claude.com/claude-code) or Codex, signed in. On a Mac, the setup window installs Claude Code for you if neither is there. **Use version 2.1.346 or newer: it answers about twice as fast as 2.1.312** (514 ms against 1,043 ms here)
- Heavy automated use may count against your plan differently from everyday use. Check [Anthropic's terms](https://code.claude.com/docs/en/legal-and-compliance) for your case
- To build it yourself: Rust, and Xcode's command line tools on a Mac

It sends a picture about once a second while it works, so it uses your plan's allowance quickly. `--max-turns` sets a limit.

## Use it

On a Mac, the one-line install opens noground for you. The first time, a setup window shows the three things it needs (Claude Code or Codex, control of the mouse and keyboard, and a view of the screen), with a button for each, and restarts noground when they are done. Then type or say what to do.

```bash
open dist/noground.app --args run "Open my notes and make a packing list for Duluth"
```

On Linux (X11):

```bash
target/release/noground run "Fill in this form from the note on the left"
```

While it works:
- **Move your mouse** to take over. Say or type "go on" to hand back.
- **Escape twice** stops the task. **Say or type "quit"** closes noground, or use **Quit noground** in its menu bar icon.
- **Hold right Option** to talk, **tap it twice** for hands-free, or press **Ctrl+Option+Space** to type. (Mac)
- **Say "stop"** to stop, and "yes" or "no" to answer a question.
- noground does not stop to ask before acting. With `--ask` it asks before buttons such as Send, Delete or Pay, and **Enter or Escape** answers the yes/no box.

To start by voice instead of a typed task, run it with `--listen` and just talk. If Claude Code is installed, noground hears you through Claude Code's own voice dictation, on your Claude login: nothing else to install, no API key, ready in a few seconds, and your words arrive about a second after you stop. Claude Code runs hidden with noground's settings only, and a hook hands noground your words before any model sees them. On Linux, Claude Code records with SoX or arecord.

With `--ears codex`, or when Claude Code isn't installed but Codex is signed in with ChatGPT, noground hears you through OpenAI's transcription on that login instead. Codex can take 15 seconds or more to connect, so a local engine listens until it is ready, and takes over again if Codex drops. Run `noground setup-voice` once to set up that local engine: Parakeet, on a Mac or on Linux with an NVIDIA card. Without it, a Mac uses Apple's recognizer. Any other engine works too, as long as it follows `ears/ears.py`.

`--speak` reads replies out loud, and `--voice COMMAND` uses any speech program you like for that.

`--camera default` also shows Claude your webcam. It is off unless you ask for it, and **those pictures go to the model like the screen does**. On Linux it needs ffmpeg.

`noground --help` lists the options. Start with `--apps "Google Chrome"` so it has to ask before touching anything else.

**Your screen goes to the model.** Every picture shows the whole main display, including other windows. Close what you don't want sent.

## How it gets fast

| label | what happens | measured (Linux, Sonnet 5.5) |
|---|---|---|
| MODEL | a new look before every action | 96 landed clicks a minute on a jumping target, 78 on a drifting one |
| BATCH | many actions from one look | 60 clicks in 0.84 s |
| REFLEX | the model boxes something and says "click this wherever it appears"; local code does it | 1,156 to 1,728 landed clicks a minute |
| RULES | Claude writes "when something enters this area, press this key"; local code does it and Claude keeps adjusting it | the Chrome dinosaur game: median best score 855 over 13 runs (238 to 1,101), against 47 before |

More things that help:
- **Noticing trouble.** If a large pop-up appears while Claude is typing, the rest of its lines stop. With a pop-up that takes the keyboard, at most 1 of 12 words ended up in it, against 5 to 8 before. If an action changed nothing, Claude is told within about a second. And it has to see the result before it can say it is done.
- **Rules.** `when 156248268268 k space~180` presses space for 180 ms whenever something enters that box. `once` does it one time, which is useful for waiting: a button that worked for only one second was clicked 24, 95 and 272 ms after it appeared. Claude gets a new look at least every 15 seconds to change or stop its rules, and every click a rule makes goes through the same safety checks.
- **Only what changed.** If little changed, Claude gets a picture a third of the size, sharp where the change is. If nothing changed, it gets no picture at all. On a jumping target that cut the cost per click from 952 to 616 tokens.
- **A sense of time.** Every look carries the clock, and Claude can write `at 35` or `p 1000` to act on an exact second. It drew a clock and ticked the second hand 45 times from one look.
- **Planning ahead (Mac).** Claude can write `c Export` for a button that is not on the screen yet. noground reads the screen on your Mac, waits for it to appear, and clicks it. A ten-step export took 6.5 s and 3 looks, against 9.9 s and 8 looks going step by step. If two things have the same text, it asks Claude instead of guessing.
- **Starting early (Mac, hands-free).** Claude starts working on your words at a short pause, but nothing is clicked until you have finished. The first action usually comes about a third of a second after that (median 357 ms, slowest 1.1 s over nine tries).
- **Following.** If the thing Claude pointed at has moved but looks the same, the click goes to where it is now. If two things look alike, nothing is clicked and Claude looks again.
- **Video.** When something is moving, the picture includes four small frames from the last second, so Claude can see direction.

**Next to Freefall**, another open project, with the same model, plan and screen, noground cost about a third as much per task at OpenAI's API prices: 0.5¢ against 3.9¢ for 40 targets, 0.6¢ against 1.7¢ for a form, and 0.14¢ against 0.45¢ per hit on a jumping target. It was also faster: 40 targets in 9.5 s against 28.4 s, and 23 hits against 8 in 30 s. Freefall made no wrong click; noground made one, and got one form answer wrong (both fixed in 0.4.0). The test pages are ours and Freefall's Linux version is a preview, so read the [details](docs/RESULTS.md#next-to-freefall-december-16-2026).

Full numbers, conditions and the comparison with Skydive are in [docs/RESULTS.md](docs/RESULTS.md).

Why it is cheap: nothing is sent while the screen is still, an action costs about three tokens because points are plain digits, and one reply can hold dozens of actions.

## Build it into your product

The same engine is a library for Python and TypeScript, for products that run computer use in cloud sandboxes such as [E2B](https://e2b.dev) or Docker, with any model, through its API.

```python
from noground import Computer, E2B, Anthropic

async with Computer(E2B(), Anthropic("claude-sonnet-5-5")) as pc:
    r = await pc.run("In Wikipedia, look up Duluth, Minnesota and tell me its population")
    print(r.text)   # Duluth's population was 86,697 at the 2020 census...
```

```ts
import { Computer, E2B, OpenAI } from "noground";
const pc = new Computer(new E2B(), new OpenAI("gpt-6.1-terra", { reasoningEffort: "low" }));
console.log((await pc.run("Fill in the signup form with the test user")).text);
await pc.close();
```

noground itself runs inside the sandbox, next to the screen: it watches, clicks, types and runs reflexes there. Your program only passes the model's pictures and text back and forth, so your API key never enters the sandbox, and seeing and clicking never wait on the network. Models: any OpenAI-compatible Chat Completions API, or Anthropic's Messages API. No tool calling needed.

`noground proxy` answers both API formats with your own Claude Code or Codex login, on this computer only, so you can test an integration end to end without paying for API calls.

[Python](sdk/python/README.md) · [TypeScript](sdk/js/README.md) · [How close it is to noground itself](docs/SDK.md)

## What is checked, and what is not

A checker runs the real scheduler through every order of events up to seven steps deep (54 million steps) and confirms, among other things, that nothing runs after you take over or stop, that no action runs on a screen that changed under it, and that a paused action runs only after your yes. It also confirms that nothing is clicked while you are still talking. Rules can only do what Claude wrote, stop the moment you take over, and never run for more than a minute without a new look. It also confirms that Claude stops when something unexpected appears, is told when an interrupted action may have gone through, and does not finish before seeing the result. Twenty-one bugs planted on purpose are all caught.

That does not cover everything:
- noground does not stop to ask before it acts. Add `--ask` to have it wait for your yes before risky buttons such as Send, Delete or Buy, Enter in a chat app, or closing a window. That check depends on the buttons' words: on a Mac, noground asks the app for the button's name and, if there is none, reads it off the screen. A button with only an icon has no words. Use `--strict` to be asked about those too.
- Some things are never done, with or without `--ask`: typing into a password field, shortcuts that lock the screen or log you out, and terminal commands that erase disks or files. With `--apps`, other apps are refused.
- On a Mac, password fields are blacked out of every picture before the model or anything else in noground sees it. noground checks the field with keyboard focus for each frame. If that field is a password field it cannot measure, or the app does not answer in time, noground holds the frame back and says "Paused: a password field is on screen" until focus moves away. Other password fields in the front window are found by a quick background scan, so a large page or a field that just moved can slip through for a moment. A password shown as plain text stays hidden only while its field keeps focus. Fields that an app does not report as password fields, such as ones drawn by a game or a remote desktop, are not hidden. Only the front app's focused window is scanned, and the `--record` demo video is not masked (it stays on your Mac).
- On Linux, password fields are not hidden. X11 gives noground no way to find them, so do not show it a screen with a password on it.
- **Versions before 0.3.0 could press Send or Delete without asking** when the app was too busy to name the button. Please update.
- The first run of a new build needs a minute or so before planning ahead works, while macOS prepares its text reader.
- On Linux there are no button labels or planning ahead yet, so only the app list and the model's own judgement protect you.
- Linux means X11 for now. The Wayland desktop is not supported.
- Codex works on a ChatGPT plan, on Mac and Linux. It is slower than Claude Sonnet.
- If a page is slow to redraw, the next look can show things that were already clicked, and they may be clicked again.
- Voice was tested with recorded computer speech and added noise, not yet with a person in a real room. On Linux, spoken commands were tested the same way, not yet with a live microphone.
- The camera was tested with a made-up video feed and with recorded webcam videos of people making hand gestures (see docs/RESULTS.md), not yet with a live webcam. Spoken replies were tested into a file, not through speakers.
- Local Qwen 4 connects and aims well, but does not follow the instructions reliably.

## Build and test

```bash
cargo test --release
```
```bash
python3 scripts/mutate.py
```
```bash
cargo build --release && scripts/build-app.sh target/release/noground
```
```bash
python3 tests/mac_live.py
```

## Reshoot the demos

On the Linux box, with the virtual screen running (`linux/screen.sh start`):

```bash
python3 scripts/demo.py chase
```

The others are `grid`, `form`, `paint` and `2048`. Copy `runs/demo-*` to `media/raw/`, then:

```bash
python3 scripts/edit.py media/final/noground-wide.mp4
```

Add `--tall` for the vertical cut and `--music FILE` for sound.

## License

MIT. The Poppins font in `media/` is under the SIL Open Font License.

An independent project, not affiliated with Anthropic or OpenAI.
