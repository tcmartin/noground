/** Finds the noground agent: the Linux program that runs inside the sandbox, next to the screen. */

import { createHash } from "node:crypto";
import { createWriteStream, existsSync, statSync } from "node:fs";
import { chmod, mkdir, rename, rm } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";

import { SHA256 } from "./agentHash.js";

export { SHA256 };

export const VERSION = "0.8.0";
export const ASSET = "noground-x86_64-unknown-linux-musl";
const REPO = "tcmartin/noground";

function isFile(p: string): boolean {
  try {
    return statSync(p).isFile();
  } catch {
    return false;
  }
}

/**
 * The agent binary to put into sandboxes.
 *
 * In order: `path`, the NOGROUND_AGENT environment variable, a cached download, then a fresh download of the
 * release that matches this package from GitHub, checked against the SHA-256 recorded in this package.
 * The binary is static, so it runs on any x86-64 Linux.
 */
export async function agentPath(path?: string): Promise<string> {
  for (const p of [path, process.env.NOGROUND_AGENT]) {
    if (p) {
      if (!isFile(p)) throw new Error(`noground agent not found at ${p}`);
      return p;
    }
  }
  const cacheRoot = process.env.XDG_CACHE_HOME || join(homedir(), ".cache");
  const dir = join(cacheRoot, "noground", VERSION);
  const cache = join(dir, ASSET);
  if (isFile(cache)) return cache;
  await mkdir(dir, { recursive: true });
  const url = `https://github.com/${REPO}/releases/download/v${VERSION}/${ASSET}`;
  const resp = await fetch(url, { signal: AbortSignal.timeout(120_000) });
  if (!resp.ok || !resp.body) throw new Error(`could not download the noground agent from ${url}: ${resp.status}`);
  const tmp = cache + ".part";
  try {
    const h = createHash("sha256");
    const body = Readable.fromWeb(resp.body as any);
    body.on("data", (chunk: Buffer) => h.update(chunk));
    await pipeline(body, createWriteStream(tmp));
    const got = h.digest("hex");
    if (!SHA256 || got !== SHA256) {
      throw new Error(`the downloaded noground agent does not match this package (sha256 ${got}); not using it`);
    }
    await chmod(tmp, 0o755);
    await rename(tmp, cache);
  } catch (e) {
    if (existsSync(tmp)) await rm(tmp, { force: true });
    throw e;
  }
  return cache;
}
