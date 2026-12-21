// Tests with no network: a fake agent that speaks noground's JSON lines, and a local HTTP server that answers
// in the OpenAI and Anthropic streaming formats.

import assert from "node:assert/strict";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { after, before, describe, test } from "node:test";
import { fileURLToPath } from "node:url";

import { chmod, copyFile, mkdtemp, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { Anthropic, Computer, E2B, type Model, Docker, Local, ModelError, OpenAI, agentPath, run, shellQuote, type Event } from "../src/index.js";

const FAKE = fileURLToPath(new URL("../../test/fixtures/fake-agent.mjs", import.meta.url));
const BROKEN = fileURLToPath(new URL("../../test/fixtures/broken-agent.mjs", import.meta.url));

type Seen = { path: string; headers: IncomingMessage["headers"]; body: any };

let server: Server;
let base = "";
const seen: Seen[] = [];
let inflight = 0;
let maxInflight = 0;

function lastUserText(body: any): string {
  const m = body.messages[body.messages.length - 1];
  const parts = Array.isArray(m.content) ? m.content : [{ type: "text", text: m.content }];
  return parts.filter((p: any) => p.type === "text").map((p: any) => p.text).join("");
}

function sse(res: ServerResponse) {
  res.writeHead(200, { "content-type": "text/event-stream" });
  return (data: unknown, event?: string) => res.write((event ? `event: ${event}\n` : "") + `data: ${JSON.stringify(data)}\n\n`);
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function openai(body: any, res: ServerResponse, req: IncomingMessage) {
  const text = lastUserText(body);
  if (text === "boom") {
    res.writeHead(500, { "content-type": "application/json" });
    res.end('{"error":{"message":"server broke"}}');
    return;
  }
  const send = sse(res);
  const chunk = (t: string) => send({ choices: [{ index: 0, delta: { content: t } }] });
  if (text === "first") {
    // Says a little, then never finishes: the SDK has to stop it.
    chunk("par");
    chunk("tial");
    await new Promise((r) => req.socket.once("close", r));
    return;
  }
  if (text === "second") {
    // Echoes what the history says the last reply was.
    const prev = body.messages[body.messages.length - 2];
    chunk(`before: ${prev.content}`);
  } else {
    await sleep(30);
    chunk("you said ");
    chunk(text);
  }
  send({ choices: [], usage: { prompt_tokens: 100, completion_tokens: 7, prompt_tokens_details: { cached_tokens: 40 } } });
  res.end("data: [DONE]\n\n");
}

function anthropic(body: any, res: ServerResponse) {
  const text = lastUserText(body);
  if (text === "boom") {
    const send = sse(res);
    send({ type: "error", error: { type: "overloaded_error", message: "too busy" } }, "error");
    res.end();
    return;
  }
  const send = sse(res);
  send({ type: "message_start", message: { usage: { input_tokens: 10, cache_creation_input_tokens: 5, cache_read_input_tokens: 80, output_tokens: 1 } } }, "message_start");
  send({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }, "content_block_start");
  send({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "hi " } }, "content_block_delta");
  send({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: text } }, "content_block_delta");
  send({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 9 } }, "message_delta");
  send({ type: "message_stop" }, "message_stop");
  res.end();
}

before(async () => {
  server = createServer((req, res) => {
    let raw = "";
    req.on("data", (d) => (raw += d));
    req.on("end", async () => {
      const body = JSON.parse(raw || "{}");
      seen.push({ path: req.url ?? "", headers: req.headers, body });
      inflight++;
      maxInflight = Math.max(maxInflight, inflight);
      try {
        if (req.url === "/v1/chat/completions") await openai(body, res, req);
        else if (req.url === "/v1/messages") anthropic(body, res);
        else {
          res.writeHead(404);
          res.end("no such path");
        }
      } finally {
        inflight--;
      }
    });
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});

after(() => {
  server.closeAllConnections?.();
  server.close();
});

async function collect(it: AsyncIterable<unknown>) {
  const out: unknown[] = [];
  for await (const p of it) out.push(p);
  return out;
}

describe("models", () => {
  test("OpenAI streams text and counts cached tokens", async () => {
    const m = new OpenAI("gpt-test", { apiKey: "local", baseUrl: base + "/v1/", reasoningEffort: "low", maxTokens: 50 });
    const pieces = await collect(m.stream("be brief", [m.user("aW1n", "hello")]));
    assert.deepEqual(pieces, ["you said ", "hello", { usage: { input: 60, cached: 40, output: 7 } }]);
    const req = seen[seen.length - 1];
    assert.equal(req.path, "/v1/chat/completions");
    assert.equal(req.headers.authorization, "Bearer local");
    assert.equal(req.body.reasoning_effort, "low");
    assert.equal(req.body.max_completion_tokens, 50);
    assert.deepEqual(req.body.stream_options, { include_usage: true });
    assert.deepEqual(req.body.messages[0], { role: "system", content: "be brief" });
    assert.equal(req.body.messages[1].content[0].image_url.url, "data:image/jpeg;base64,aW1n");
  });

  test("OpenAI leaves reasoning_effort out unless it is set", async () => {
    const m = new OpenAI("gpt-test", { apiKey: "local", baseUrl: base + "/v1" });
    await collect(m.stream("s", [m.user(null, "x")]));
    assert.equal("reasoning_effort" in seen[seen.length - 1].body, false);
  });

  test("Anthropic marks the instructions and only the newest message for caching", async () => {
    const m = new Anthropic("claude-test", { apiKey: "local", baseUrl: base });
    const history = [m.user("aW1n", "look"), m.assistant(""), m.user(null, "again")];
    const pieces = await collect(m.stream("be brief", history));
    assert.deepEqual(pieces, ["hi ", "again", { usage: { input: 15, cached: 80, output: 9 } }]);
    const { body, headers, path } = seen[seen.length - 1];
    assert.equal(path, "/v1/messages");
    assert.equal(headers["x-api-key"], "local");
    assert.equal(headers["anthropic-version"], "2023-06-01");
    assert.deepEqual(body.system, [{ type: "text", text: "be brief", cache_control: { type: "ephemeral" } }]);
    assert.equal(body.messages[0].content[0].type, "image");
    assert.equal(JSON.stringify(body.messages.slice(0, 2)).includes("cache_control"), false);
    assert.equal(body.messages[1].content, "(stopped)");
    assert.deepEqual(body.messages[2].content, [{ type: "text", text: "again", cache_control: { type: "ephemeral" } }]);
    // The history itself is not changed.
    assert.equal(JSON.stringify(history).includes("cache_control"), false);
  });

  test("Anthropic without caching sends plain instructions", async () => {
    const m = new Anthropic("claude-test", { apiKey: "local", baseUrl: base, cache: false });
    await collect(m.stream("plain", [m.user(null, "x")]));
    const { body } = seen[seen.length - 1];
    assert.equal(body.system, "plain");
    assert.equal(JSON.stringify(body).includes("cache_control"), false);
  });

  test("errors become ModelError, with the API's words", async () => {
    const o = new OpenAI("gpt-test", { apiKey: "local", baseUrl: base + "/v1" });
    await assert.rejects(collect(o.stream("s", [o.user(null, "boom")])), (e: Error) => e instanceof ModelError && /500 .*server broke/.test(e.message));
    const a = new Anthropic("claude-test", { apiKey: "local", baseUrl: base });
    await assert.rejects(collect(a.stream("s", [a.user(null, "boom")])), (e: Error) => e instanceof ModelError && /too busy/.test(e.message));
    const dead = new OpenAI("gpt-test", { apiKey: "local", baseUrl: "http://127.0.0.1:9/v1", timeout: 5 });
    await assert.rejects(collect(dead.stream("s", [dead.user(null, "x")])), (e: Error) => e instanceof ModelError && /could not reach/.test(e.message));
  });

  test("a quiet API times out", async () => {
    const m = new OpenAI("gpt-test", { apiKey: "local", baseUrl: base + "/v1", timeout: 0.3 });
    await assert.rejects(collect(m.stream("s", [m.user(null, "first")])), (e: Error) => e instanceof ModelError && /said nothing for 0.3 seconds/.test(e.message));
  });

  test("aborting stops the stream", async () => {
    const m = new OpenAI("gpt-test", { apiKey: "local", baseUrl: base + "/v1" });
    const ac = new AbortController();
    const got: unknown[] = [];
    await assert.rejects(
      (async () => {
        for await (const p of m.stream("s", [m.user(null, "first")], ac.signal)) {
          got.push(p);
          ac.abort();
        }
        throw new Error("the stream ended without being stopped");
      })().then(
        () => {},
        (e) => {
          if (e.name === "AbortError") throw e;
          throw e;
        },
      ),
      { name: "AbortError" },
    );
    assert.deepEqual(got, ["par"]);
  });
});

function computer(model: Model = new OpenAI("gpt-test", { apiKey: "local", baseUrl: base + "/v1" }), opts: Partial<ConstructorParameters<typeof Computer>[2]> = {}) {
  return new Computer(new Local(":99"), model, { agent: FAKE, remotePath: FAKE, ...opts });
}

describe("Computer with a fake agent", () => {
  test("runs a task: picture and text go to the model, the reply streams back, usage adds up", async () => {
    const events: Event[] = [];
    const pc = computer(undefined, { onEvent: (e) => void events.push(e), apps: ["Google-chrome"], strict: true, video: false, log: "/tmp/x.log" });
    assert.deepEqual(pc.args, ["--max-turns", "200", "--hold", "6", "--strict", "--apps", "Google-chrome", "--no-video", "--log", "/tmp/x.log"]);
    await pc.start();
    assert.deepEqual(pc.screen, [1280, 800]);
    assert.equal(pc.version, "fake");
    const r = await pc.run("echo:hello there", { timeout: 10 });
    assert.equal(r.status, "done");
    assert.ok(r.ok);
    const said = JSON.parse(r.text);
    assert.equal(said.said, "you said hello there");
    assert.equal(said.normal, true);
    assert.deepEqual(said.usage, { input: 60, cached: 40, output: 7 });
    assert.deepEqual(r.usage, { input: 60, cached: 40, output: 7 });
    assert.equal(r.calls, 1);
    assert.ok(r.seconds > 0 && r.seconds < 10);
    assert.deepEqual(
      r.events.map((e) => e.type),
      ["say", "action", "progress", "done"],
    );
    assert.deepEqual(r.events[1], { type: "action", at: [10, 20], label: "OK" });
    assert.deepEqual(r.events[2], { type: "progress", step: 1 });
    assert.equal(events.length, 4);
    const req = seen[seen.length - 1];
    assert.equal(req.body.messages[0].content, "You are a test.");
    assert.equal(req.body.messages[1].content[0].image_url.url, "data:image/jpeg;base64,aGVsbG8=");
    await pc.close();
    assert.equal((pc.stats as any).turns, 1);
  });

  test("interrupt stops the reply, keeps what was said, and sends model_end normal=false", async () => {
    const pc = computer();
    await pc.start();
    const r = await pc.run("interrupt", { timeout: 10 });
    await pc.close();
    assert.equal(r.status, "done");
    const { first, second } = JSON.parse(r.text);
    assert.equal(first.normal, false);
    assert.ok(first.said.startsWith("par"), first.said);
    assert.equal(second.normal, true);
    assert.equal(second.said, `before: ${first.said}`);
  });

  test("a model error sends model_dead and an event", async () => {
    const pc = computer();
    await pc.start();
    const r = await pc.run("dead", { timeout: 10 });
    await pc.close();
    const got = JSON.parse(r.text);
    assert.match(got.dead, /500 from the model API/);
    const err = r.events.find((e) => e.type === "model_error");
    assert.ok(err);
    assert.match(String(err.error), /server broke/);
  });

  test("Anthropic errors also end the conversation", async () => {
    const pc = computer(new Anthropic("claude-test", { apiKey: "local", baseUrl: base }));
    await pc.start();
    const r = await pc.run("dead", { timeout: 10 });
    await pc.close();
    assert.match(JSON.parse(r.text).dead, /too busy/);
  });

  test("messages in one conversation are answered one at a time, in order", async () => {
    const pc = computer();
    await pc.start();
    maxInflight = 0;
    const r = await pc.run("queue", { timeout: 10 });
    await pc.close();
    assert.deepEqual(JSON.parse(r.text), [
      { said: "you said one", normal: true },
      { said: "you said two", normal: true },
    ]);
    assert.equal(maxInflight, 1);
    assert.equal(r.calls, 2);
    assert.deepEqual(r.usage, { input: 120, cached: 80, output: 14 });
    // The second request carries the whole conversation so far.
    const last = seen[seen.length - 1].body.messages;
    assert.deepEqual(last.map((m: any) => m.role), ["system", "user", "assistant", "user"]);
  });

  test("a question returns 'asked', and steer + resume carries on", async () => {
    const pc = computer();
    await pc.start();
    const r = await pc.run("ask", { timeout: 10 });
    assert.equal(r.status, "asked");
    assert.equal(r.text, "Which one?");
    await pc.steer("the blue one");
    const r2 = await pc.resume({ timeout: 10 });
    await pc.close();
    assert.equal(r2.status, "done");
    assert.equal(r2.text, "steered: the blue one");
  });

  test("without onConfirm, approval requests return 'confirm'; approve() answers them", async () => {
    const pc = computer();
    await pc.start();
    const r = await pc.run("confirm", { timeout: 10 });
    assert.equal(r.status, "confirm");
    assert.equal(r.text, "Delete file");
    assert.deepEqual(r.events[0], { type: "confirm", id: 7, label: "Delete file" });
    await pc.approve(7, false);
    const r2 = await pc.resume({ timeout: 10 });
    await pc.close();
    assert.equal(r2.text, "no 7");
  });

  test("onConfirm answers approval requests by itself", async () => {
    const labels: string[] = [];
    const pc = computer(undefined, { onConfirm: async (l) => (labels.push(l), true) });
    await pc.start();
    const r = await pc.run("confirm", { timeout: 10 });
    await pc.close();
    assert.equal(r.text, "yes 7");
    assert.deepEqual(labels, ["Delete file"]);
  });

  test("a timeout stops the task", async () => {
    const pc = computer();
    await pc.start();
    const r = await pc.run("hang", { timeout: 0.3 });
    assert.equal(r.status, "timeout");
    // The stop reached the agent, which reports it.
    const r2 = await pc.resume({ timeout: 5 });
    assert.equal(r2.status, "stopped");
    await pc.close();
  });

  test("only one task at a time", async () => {
    const pc = computer();
    await pc.start();
    const first = pc.run("hang");
    await assert.rejects(pc.run("echo:x"), /already running/);
    await pc.stop();
    assert.equal((await first).status, "stopped");
    await pc.close();
  });

  test("run() starts, runs one task and closes", async () => {
    const r = await run("echo:once", new Local(":99"), new Anthropic("claude-test", { apiKey: "local", baseUrl: base }), {
      agent: FAKE,
      remotePath: FAKE,
      timeout: 10,
    });
    assert.equal(r.status, "done");
    assert.equal(JSON.parse(r.text).said, "hi once");
    assert.deepEqual(r.usage, { input: 15, cached: 80, output: 9 });
  });

  test("an agent that exits at once is reported", async () => {
    const pc = new Computer(new Local(":99"), new OpenAI("x", { apiKey: "local" }), { agent: BROKEN, remotePath: BROKEN });
    await assert.rejects(pc.start(), /the noground agent stopped: no picture of the screen/);
  });
});

describe("helpers", () => {
  test("agentPath prefers an explicit path, then NOGROUND_AGENT", async () => {
    assert.equal(await agentPath(FAKE), FAKE);
    await assert.rejects(agentPath("/no/such/agent"), /not found at \/no\/such\/agent/);
    const old = process.env.NOGROUND_AGENT;
    process.env.NOGROUND_AGENT = FAKE;
    try {
      assert.equal(await agentPath(), FAKE);
    } finally {
      if (old === undefined) delete process.env.NOGROUND_AGENT;
      else process.env.NOGROUND_AGENT = old;
    }
  });

  test("shellQuote keeps plain words and quotes the rest", () => {
    assert.equal(shellQuote("/tmp/noground-agent"), "/tmp/noground-agent");
    assert.equal(shellQuote("it's here"), `'it'"'"'s here'`);
    assert.equal(shellQuote(""), "''");
  });

  test("Docker over SSH quotes the whole docker command", () => {
    const d = new Docker("box", { host: "me@host", display: ":5" });
    assert.equal(d.display, ":5");
    assert.deepEqual((d as any).cmd("exec", "-i", "box", "sh", "-c", "cat > /tmp/a b"), [
      "ssh",
      "-T",
      "-o",
      "BatchMode=yes",
      "me@host",
      "docker exec -i box sh -c 'cat > /tmp/a b'",
    ]);
  });

  test("a downloaded agent that does not match the recorded SHA-256 is thrown away", async () => {
    const cache = await mkdtemp(join(tmpdir(), "ngcache-"));
    const saved = { fetch: globalThis.fetch, xdg: process.env.XDG_CACHE_HOME, agent: process.env.NOGROUND_AGENT };
    const urls: string[] = [];
    globalThis.fetch = (async (url: string) => {
      urls.push(String(url));
      return new Response(new Uint8Array([1, 2, 3]));
    }) as typeof fetch;
    process.env.XDG_CACHE_HOME = cache;
    delete process.env.NOGROUND_AGENT;
    try {
      await assert.rejects(agentPath(), /does not match this package \(sha256 039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81\); not using it/);
      assert.deepEqual(urls, ["https://github.com/tcmartin/noground/releases/download/v0.8.0/noground-x86_64-unknown-linux-musl"]);
      assert.deepEqual(await readdir(join(cache, "noground", "0.8.0")), []);
    } finally {
      globalThis.fetch = saved.fetch;
      if (saved.xdg === undefined) delete process.env.XDG_CACHE_HOME;
      else process.env.XDG_CACHE_HOME = saved.xdg;
      if (saved.agent !== undefined) process.env.NOGROUND_AGENT = saved.agent;
    }
  });

  test("E2B splits chunked output into lines and writes with sendStdin", async () => {
    let onStdout: (s: string) => void = () => {};
    let finish: () => void = () => {};
    const calls: unknown[] = [];
    const sbx = {
      display: ":7",
      files: { write: async (path: string, data: Uint8Array) => void calls.push(["write", path, data.length]) },
      commands: {
        run: async (cmd: string, opts?: any) => {
          calls.push(["run", cmd, opts && { ...opts, onStdout: typeof opts.onStdout }]);
          if (opts?.onStdout) onStdout = opts.onStdout;
          return { pid: 42, wait: () => new Promise<void>((r) => (finish = r)), kill: async () => true };
        },
        sendStdin: async (pid: number, data: string) => void calls.push(["stdin", pid, data]),
      },
    };
    const box = new E2B(sbx);
    await box.start();
    assert.equal(box.display, ":7");
    await box.put(FAKE, "/tmp/agent");
    const p = await box.spawn(["/tmp/agent", "serve", "--apps", "a b"], { RUST_BACKTRACE: "0" });
    onStdout('{"ev":"re');
    onStdout('ady"}\n{"ev":"show"}\n{"ev"');
    onStdout(':"exit"}');
    finish();
    const lines: string[] = [];
    for await (const l of p.lines()) lines.push(l);
    assert.deepEqual(lines, ['{"ev":"ready"}', '{"ev":"show"}', '{"ev":"exit"}']);
    await p.write('{"op":"quit"}');
    assert.deepEqual(calls.slice(1), [
      ["run", "chmod 755 /tmp/agent", undefined],
      ["run", "/tmp/agent serve --apps 'a b'", { background: true, stdin: true, envs: { RUST_BACKTRACE: "0", DISPLAY: ":7" }, onStdout: "function", timeoutMs: 0 }],
      ["stdin", 42, '{"op":"quit"}\n'],
    ]);
    assert.equal((calls[0] as unknown[])[0], "write");
  });
});

describe("endings", () => {
  test("a stuck ending is its own status, never done", async () => {
    const m = new OpenAI("x", { apiKey: "k", baseUrl: "http://127.0.0.1:9", fetch: (async () => new Response("data: [DONE]\n\n", { headers: { "content-type": "text/event-stream" } })) as typeof fetch });
    const dir = await mkdtemp(join(tmpdir(), "ng-"));
    const pc = new Computer(new Local(":0"), m, { agent: FAKE, remotePath: join(dir, "a") });
    await pc.start();
    try {
      const r = await pc.run("loop", { timeout: 10 });
      assert.equal(r.status, "stuck");
      assert.equal(r.ok, false);
      assert.match(r.text, /^the same actions/);
    } finally {
      await pc.close();
    }
  });
});

describe("warm-up", () => {
  test("a warm-up asked after ready is not billed to the first task", async () => {
    const dir = await mkdtemp(join(tmpdir(), "ng-"));
    const warm = join(dir, "fake-agent-warm.mjs");
    await copyFile(FAKE, warm);
    await chmod(warm, 0o755);
    const pc = computer(undefined, { agent: warm, remotePath: warm });
    await pc.start();
    try {
      const r = await pc.run("echo:hi", { timeout: 10 });
      assert.equal(r.status, "done");
      assert.deepEqual(r.usage, { input: 60, cached: 40, output: 7 });
      assert.equal(r.calls, 1);
      assert.deepEqual(pc.usage, { input: 120, cached: 80, output: 14 }, "the session total keeps the warm-up");
    } finally {
      await pc.close();
    }
  });
});

describe("stops", () => {
  test("a stop is never lost and never hits a later reply: before, during or after a reply", async () => {
    const { Conversation } = await import("../src/computer.js");
    for (const when of ["before", "during", "after"]) {
      const told: any[] = [];
      const host: any = {
        closing: false,
        model: {
          user: (_i: string | null, text: string) => ({ role: "user", content: [{ type: "text", text }] }),
          assistant: (text: string) => ({ role: "assistant", content: text }),
          async *stream(_s: string, _m: unknown[], signal: AbortSignal) {
            for (let i = 0; i < 5; i++) {
              await new Promise((r) => setTimeout(r, 20));
              if (signal.aborted) return;
              yield "x";
            }
            yield { usage: { input: 1, cached: 2, output: 3 } };
          },
        },
        tell: async (v: any) => { told.push(v); },
        used: () => {},
        event: () => {},
      };
      const c = new Conversation(host, 1, "S");
      c.send(null, "one");
      if (when === "during") await new Promise((r) => setTimeout(r, 30));
      if (when === "after") await new Promise((r) => setTimeout(r, 300));
      c.interrupt();
      c.send(null, "two");
      await new Promise((r) => setTimeout(r, 400));
      const ends = told.filter((v) => v.op === "model_end").map((v) => v.normal);
      assert.deepEqual(ends, when === "after" ? [true, true] : [false, true], when);
      assert.deepEqual(c.history.map((m: any) => m.role), ["user", "assistant", "user", "assistant"]);
      c.close();
    }
  });
});
