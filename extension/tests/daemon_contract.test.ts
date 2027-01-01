import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { access, mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, test } from "node:test";
import { fileURLToPath } from "node:url";

import {
  daemonBaseUrl,
  fetchDaemonDownloads,
  type FetchLike,
  pingDaemonHealth,
  pollDaemonPairingStatus,
  requestDaemonPairing,
} from "../src/messaging.js";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..");

async function findDaemonBinary(): Promise<string | null> {
  const exe = process.platform === "win32" ? ".exe" : "";
  const candidates = [
    process.env["RUSTDOWNLOAD_DAEMON_BIN"],
    path.join(repoRoot, "target", "debug", `rustdownload-daemon${exe}`),
    path.join(repoRoot, "target", "release", `rustdownload-daemon${exe}`),
  ].filter((p): p is string => typeof p === "string" && p.length > 0);

  for (const candidate of candidates) {
    try {
      await access(candidate);
      return candidate;
    } catch {}
  }
  return null;
}

describe("Live rustdownload-daemon HTTP/CORS/pairing contract", () => {
  test("verifies health, CORS preflight, pairing approval, one-time consumption, and authenticated downloads against real rustdownload-daemon", async (t) => {
    const daemonBin = await findDaemonBinary();
    if (!daemonBin) {
      if (process.env["CI"] === "true") {
        throw new Error(
          "rustdownload-daemon binary not built in CI; build rustdownload-daemon before running extension tests"
        );
      }
      t.skip("rustdownload-daemon binary not built; run cargo build -p rustdownload-daemon to enable");
      return;
    }

    const configDir = await mkdtemp(path.join(tmpdir(), "rustdownload-ext-contract-"));
    const child = spawn(daemonBin, ["--port", "0", "--config-dir", configDir], {
      stdio: ["ignore", "pipe", "pipe"],
    });

    let port: number | null = null;
    try {
      port = await new Promise<number>((resolve, reject) => {
        let stdoutBuf = "";
        let stderrBuf = "";
        const timeout = setTimeout(() => {
          reject(new Error(`Timed out waiting for rustdownload-daemon startup. stderr: ${stderrBuf}`));
        }, 10_000);

        child.stdout?.on("data", (chunk) => {
          stdoutBuf += chunk.toString("utf8");
          const match = /rustdownload-daemon listening on http:\/\/127\.0\.0\.1:(\d+)/.exec(stdoutBuf);
          if (match?.[1]) {
            clearTimeout(timeout);
            resolve(Number(match[1]));
          }
        });
        child.stderr?.on("data", (chunk) => {
          stderrBuf += chunk.toString("utf8");
        });
        child.on("error", (err) => {
          clearTimeout(timeout);
          reject(err);
        });
        child.on("exit", (code, signal) => {
          clearTimeout(timeout);
          reject(
            new Error(
              `rustdownload-daemon exited early (code=${String(code)}, signal=${String(signal)}): ${stderrBuf}`
            )
          );
        });
      });

      const liveFetch: FetchLike = (input, init) => fetch(input, init);
      const extOrigin = "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
      let lastCorsOrigin: string | null = null;
      const extensionFetch: FetchLike = async (input, init) => {
        const headers = new Headers(init?.headers);
        headers.set("Origin", extOrigin);
        const resp = await fetch(input, { ...init, headers });
        lastCorsOrigin = resp.headers.get("access-control-allow-origin");
        return resp;
      };

      // 1. Live /health check via messaging.ts
      const health = await pingDaemonHealth(liveFetch, port, 2000);
      assert.equal(health.ok, true, "real daemon /health must succeed");
      assert.ok(typeof health.version === "string" && health.version.length > 0);

      // 2. Live CORS preflight for extension Origin
      const preflight = await fetch(`${daemonBaseUrl(port)}/api/v1/pair/request`, {
        method: "OPTIONS",
        headers: { Origin: extOrigin },
      });
      assert.equal(preflight.status, 204);
      assert.equal(preflight.headers.get("access-control-allow-origin"), extOrigin);

      // 3. Pairing request via messaging.ts
      const pairReq = await requestDaemonPairing(extensionFetch, port, "Chrome Extension", 2000);
      assert.equal(pairReq.ok, true);
      if (!pairReq.ok) return;
      assert.equal(lastCorsOrigin, extOrigin);
      assert.ok(pairReq.request_id.length > 0);
      assert.ok(/^\d{6}$/.test(pairReq.code));

      // 4. Pairing status starts pending
      const pending = await pollDaemonPairingStatus(extensionFetch, port, pairReq.request_id, 2000);
      assert.deepEqual(pending, { ok: true, status: "pending" });
      assert.equal(lastCorsOrigin, extOrigin);

      // 5. Desktop approves pairing using daemon auth.token
      const adminToken = (await readFile(path.join(configDir, "auth.token"), "utf8")).trim();
      const approveRes = await fetch(
        `${daemonBaseUrl(port)}/api/v1/pair/approve/${encodeURIComponent(pairReq.request_id)}`,
        {
          method: "POST",
          headers: { Authorization: `Bearer ${adminToken}` },
        }
      );
      assert.equal(approveRes.status, 200);

      // 6. Pairing status returns approved token once, then 404 on replay
      const approved = await pollDaemonPairingStatus(extensionFetch, port, pairReq.request_id, 2000);
      assert.equal(approved.ok, true);
      if (!approved.ok || approved.status !== "approved") {
        assert.ok(false, "expected approved pairing status with token");
        return;
      }
      assert.ok(approved.token.length > 0);

      const replayed = await pollDaemonPairingStatus(extensionFetch, port, pairReq.request_id, 2000);
      assert.equal(replayed.ok, false);
      if (!replayed.ok) {
        assert.equal(replayed.status, 404);
      }

      // 7. Authenticated downloads list using paired extension token
      const listRes = await fetchDaemonDownloads(liveFetch, port, approved.token, 2000);
      assert.deepEqual(listRes, { ok: true, items: [] });

      // 8. Graceful shutdown
      await fetch(`${daemonBaseUrl(port)}/api/v1/shutdown`, {
        method: "POST",
        headers: { Authorization: `Bearer ${adminToken}` },
      });
    } finally {
      if (child.exitCode === null) {
        const exited = new Promise<void>((resolve) => {
          const timer = setTimeout(resolve, 2000);
          child.on("exit", () => {
            clearTimeout(timer);
            resolve();
          });
        });
        if (!child.killed) {
          child.kill("SIGTERM");
        }
        await exited;
      }
      await rm(configDir, { recursive: true, force: true });
    }
  });
});
