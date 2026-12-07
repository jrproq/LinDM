import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  BackgroundDependencies,
  CONTEXT_MENU_ID,
  handleContextMenuClick,
  handleDownloadCreated,
  handleExtensionMessage,
  handleHeadersReceived,
  handleInstalled,
  handlePingDaemon,
  handlePollPairing,
  handleStartPairing,
  handleTabCleared,
  PopupStateSnapshot,
} from "../src/background.js";
import type { BrowserCookie, FetchLike } from "../src/messaging.js";
import {
  DEFAULT_DAEMON_PORT,
  ExtensionStorageBackend,
  loadSettings,
  normalizeExtensions,
  saveSettings,
  StorageAreaLike,
} from "../src/storage.js";

class InMemoryStorageArea implements StorageAreaLike {
  private readonly store = new Map<string, unknown>();

  async get(
    keys?: string | string[] | Record<string, unknown> | null
  ): Promise<Record<string, unknown>> {
    if (keys === undefined || keys === null) {
      return Object.fromEntries(this.store.entries());
    }
    if (typeof keys === "string") {
      return this.store.has(keys) ? { [keys]: this.store.get(keys) } : {};
    }
    if (Array.isArray(keys)) {
      const out: Record<string, unknown> = {};
      for (const key of keys) {
        if (this.store.has(key)) {
          out[key] = this.store.get(key);
        }
      }
      return out;
    }
    const out: Record<string, unknown> = { ...keys };
    for (const key of Object.keys(keys)) {
      if (this.store.has(key)) {
        out[key] = this.store.get(key);
      }
    }
    return out;
  }

  async set(items: Record<string, unknown>): Promise<void> {
    for (const [key, value] of Object.entries(items)) {
      this.store.set(key, structuredClone(value));
    }
  }

  async remove(keys: string | string[]): Promise<void> {
    const list = Array.isArray(keys) ? keys : [keys];
    for (const key of list) {
      this.store.delete(key);
    }
  }
}

interface MockRuntime {
  deps: BackgroundDependencies;
  cancelledIds: number[];
  erasedIds: number[];
  badges: Array<{ tabId: number; count: number }>;
  requests: Array<{ url: string; init?: RequestInit }>;
}

function createMockRuntime(
  storage: ExtensionStorageBackend,
  handler: FetchLike,
  cookiesByUrl: Record<string, BrowserCookie[]> = {}
): MockRuntime {
  const cancelledIds: number[] = [];
  const erasedIds: number[] = [];
  const badges: Array<{ tabId: number; count: number }> = [];
  const requests: Array<{ url: string; init?: RequestInit }> = [];

  const deps: BackgroundDependencies = {
    storage,
    fetchFn: async (input, init) => {
      requests.push(init !== undefined ? { url: input, init } : { url: input });
      return handler(input, init);
    },
    cookies: {
      async getAll(url) {
        return cookiesByUrl[url] ?? [];
      },
    },
    downloads: {
      async cancel(id) {
        cancelledIds.push(id);
      },
      async erase(id) {
        erasedIds.push(id);
      },
    },
    action: {
      async setBadge(tabId, count) {
        badges.push({ tabId, count });
      },
    },
    tabs: {
      async getActiveTabId() {
        return 7;
      },
    },
    userAgent: "LinDM-Test-Browser/1.0",
    now: () => new Date("2026-12-08T00:00:00.000Z"),
  };

  return { deps, cancelledIds, erasedIds, badges, requests };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("MV3 download interception", () => {
  test("intercepts matching download when daemon is healthy, cancels browser download, and forwards cookies + headers", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };

    const targetUrl = "https://releases.example.org/files/zorin-os.iso";
    const rt = createMockRuntime(
      storage,
      async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.1.0" });
        }
        if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
          return jsonResponse({ id: "dl-42", url: targetUrl, filename: "zorin-os.iso", status: "downloading" }, 201);
        }
        return jsonResponse({ error: "not found" }, 404);
      },
      {
        [targetUrl]: [
          { name: "sid", value: "abc123" },
          { name: "region", value: "eu" },
        ],
      }
    );

    await handleInstalled(rt.deps);
    await saveSettings(storage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "secret-token-hex",
      extensions: ["iso", "zip"],
      minSizeBytes: 1024 * 1024,
    });

    const outcome = await handleDownloadCreated(rt.deps, {
      id: 99,
      url: targetUrl,
      filename: "/home/user/Downloads/zorin-os.iso",
      referrer: "https://releases.example.org/",
      fileSize: 4 * 1024 * 1024,
    });

    assert.equal(outcome.intercepted, true);
    assert.equal(outcome.result.ok, true);
    assert.deepEqual(rt.cancelledIds, [99]);
    assert.deepEqual(rt.erasedIds, [99]);

    const postReq = rt.requests.find((r) => r.url.endsWith("/api/v1/downloads"));
    assert.ok(postReq);
    const reqHeaders = postReq.init?.headers as Record<string, string>;
    assert.equal(reqHeaders["Authorization"], "Bearer secret-token-hex");

    const parsedBody = JSON.parse(String(postReq.init?.body)) as Record<string, unknown>;
    assert.equal(parsedBody["url"], targetUrl);
    assert.equal(parsedBody["filename"], "zorin-os.iso");
    assert.equal(parsedBody["cookies"], "sid=abc123; region=eu");
    assert.equal(parsedBody["referer"], "https://releases.example.org/");
    assert.equal(parsedBody["user_agent"], "LinDM-Test-Browser/1.0");

    // Verify handoff state survives a fresh service worker restart.
    const swRestart = createMockRuntime(storage, async () => jsonResponse({ status: "ok", version: "0.1.0" }));
    const snapshot = (await handleExtensionMessage(swRestart.deps, {
      kind: "get_popup_state",
      tabId: 7,
    })) as PopupStateSnapshot;
    assert.equal(snapshot.session.daemonReachable, true);
    assert.equal(snapshot.session.activeHandoffs.length, 1);
    assert.equal(snapshot.session.activeHandoffs[0]?.downloadId, "dl-42");
  });

  test("allows browser download uninterrupted when daemon is offline or times out at 150ms", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };

    const rt = createMockRuntime(storage, async (_url, init) => {
      return await new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener("abort", () => reject(new Error("aborted")));
      });
    });

    await handleInstalled(rt.deps);
    const outcome = await handleDownloadCreated(rt.deps, {
      id: 101,
      url: "https://example.org/archive.zip",
      fileSize: 5 * 1024 * 1024,
    });

    assert.equal(outcome.intercepted, false);
    if (!outcome.intercepted) {
      assert.equal(outcome.reason, "daemon_offline");
    }
    assert.deepEqual(rt.cancelledIds, []);
  });

  test("respects enabled flag, minSizeBytes threshold, and extension whitelist", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async () => jsonResponse({ status: "ok", version: "0.1.0" }));
    await handleInstalled(rt.deps);

    const tooSmall = await handleDownloadCreated(rt.deps, {
      id: 1,
      url: "https://example.org/small.zip",
      fileSize: 512,
    });
    assert.deepEqual(tooSmall, { intercepted: false, reason: "below_min_size" });

    const nonWhitelisted = await handleDownloadCreated(rt.deps, {
      id: 2,
      url: "https://example.org/notes.txt",
      fileSize: 10 * 1024 * 1024,
    });
    assert.deepEqual(nonWhitelisted, { intercepted: false, reason: "extension_filtered" });

    await handleExtensionMessage(rt.deps, { kind: "set_enabled", enabled: false });
    const disabled = await handleDownloadCreated(rt.deps, {
      id: 3,
      url: "https://example.org/big.iso",
      fileSize: 10 * 1024 * 1024,
    });
    assert.deepEqual(disabled, { intercepted: false, reason: "disabled" });
    assert.equal(rt.requests.length, 0);
  });
});

describe("Passive media sniffer and popup actions", () => {
  test("detects video, audio, and .m3u8 streams, persists in storage.session, updates badge, and clears on navigation", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async (url, init) => {
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.1.0" });
      }
      if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
        return jsonResponse({ id: "dl-hls", url: "https://cdn.example.net/master.m3u8", filename: "master.m3u8", status: "downloading" }, 201);
      }
      return jsonResponse({ error: "unexpected" }, 500);
    });
    await handleInstalled(rt.deps);

    // Non-media request ignored
    const htmlIgnored = await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://cdn.example.net/watch",
      responseHeaders: [{ name: "Content-Type", value: "text/html; charset=utf-8" }],
    });
    assert.equal(htmlIgnored, null);

    // Video MIME detected
    await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://cdn.example.net/clip.mp4",
      responseHeaders: [
        { name: "Content-Type", value: "video/mp4" },
        { name: "Content-Length", value: "2097152" },
      ],
    });

    // .m3u8 URL detected even with text/plain header
    const afterM3u8 = await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://cdn.example.net/master.m3u8?token=xyz",
      responseHeaders: [{ name: "Content-Type", value: "text/plain" }],
    });
    assert.equal(afterM3u8?.length, 2);
    assert.equal(afterM3u8?.[0]?.kind, "hls");
    assert.deepEqual(rt.badges, [
      { tabId: 7, count: 1 },
      { tabId: 7, count: 2 },
    ]);

    // Simulated restart: popup queries detected media and triggers one-click download
    const fresh = createMockRuntime(storage, rt.deps.fetchFn);
    const popup = (await handleExtensionMessage(fresh.deps, {
      kind: "get_popup_state",
      tabId: 7,
    })) as PopupStateSnapshot;
    assert.equal(popup.media.length, 2);

    const downloadRes = await handleExtensionMessage(fresh.deps, {
      kind: "download_media",
      url: "https://cdn.example.net/master.m3u8?token=xyz",
      filename: "master.m3u8",
      referer: "https://cdn.example.net/watch",
    });
    assert.deepEqual(downloadRes, { ok: true, downloadId: "dl-hls" });

    // Tab navigation clears media and badge
    await handleTabCleared(fresh.deps, 7);
    const afterClear = (await handleExtensionMessage(fresh.deps, {
      kind: "get_popup_state",
      tabId: 7,
    })) as PopupStateSnapshot;
    assert.equal(afterClear.media.length, 0);
    assert.deepEqual(fresh.badges, [{ tabId: 7, count: 0 }]);
  });

  test("normalizes extension lists and handles daemon ping failures cleanly", async () => {
    assert.deepEqual(normalizeExtensions(" .ISO, zip;  MP4 , .iso , bad!ext "), ["iso", "zip", "mp4"]);

    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async () => {
      throw new Error("ECONNREFUSED");
    });
    const session = await handlePingDaemon(rt.deps);
    assert.equal(session.daemonReachable, false);
  });
});

describe("Pairing, context menu, and active downloads", () => {
  test("pairs via request + poll and persists returned token into storage.local", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    let pollCount = 0;
    const rt = createMockRuntime(storage, async (url, init) => {
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.1.0" });
      }
      if (url.endsWith("/api/v1/pair/request") && init?.method === "POST") {
        return jsonResponse({ request_id: "req-1", code: "482910" });
      }
      if (url.endsWith("/api/v1/pair/status/req-1") && init?.method === "GET") {
        pollCount += 1;
        if (pollCount === 1) {
          return jsonResponse({ status: "pending" });
        }
        return jsonResponse({ status: "approved", token: "paired-token-xyz" });
      }
      return jsonResponse({ error: "not found" }, 404);
    });

    await handleInstalled(rt.deps);
    const started = await handleStartPairing(rt.deps);
    assert.deepEqual(started, { ok: true, status: "pending", code: "482910", requestId: "req-1" });

    const firstPoll = await handlePollPairing(rt.deps);
    assert.deepEqual(firstPoll, { ok: true, status: "pending", code: "482910", requestId: "req-1" });

    const secondPoll = await handlePollPairing(rt.deps);
    assert.deepEqual(secondPoll, { ok: true, status: "approved" });

    const saved = await loadSettings(storage);
    assert.equal(saved.authToken, "paired-token-xyz");
  });

  test("context menu sends link or media URL with cookies and referer directly to daemon", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const pdfUrl = "https://docs.example.org/manual.pdf";
    const rt = createMockRuntime(
      storage,
      async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.1.0" });
        }
        if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
          return jsonResponse({ id: "dl-pdf", url: pdfUrl, filename: "manual.pdf", status: "downloading" }, 201);
        }
        return jsonResponse({ error: "unexpected" }, 500);
      },
      { [pdfUrl]: [{ name: "auth", value: "tok1" }] }
    );

    await handleInstalled(rt.deps);
    await saveSettings(storage, {
      enabled: false, // Context menu must work even when automatic interception is paused.
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "paired-token-xyz",
      extensions: ["zip"],
      minSizeBytes: 1024 * 1024,
    });

    const res = await handleContextMenuClick(rt.deps, {
      menuItemId: CONTEXT_MENU_ID,
      linkUrl: pdfUrl,
      pageUrl: "https://docs.example.org/index.html",
    });

    assert.ok(res && res.ok);
    const postReq = rt.requests.find((r) => r.url.endsWith("/api/v1/downloads"));
    assert.ok(postReq);
    const parsed = JSON.parse(String(postReq.init?.body)) as Record<string, unknown>;
    assert.equal(parsed["url"], pdfUrl);
    assert.equal(parsed["cookies"], "auth=tok1");
    assert.equal(parsed["referer"], "https://docs.example.org/index.html");
    assert.equal(parsed["user_agent"], "LinDM-Test-Browser/1.0");
  });

  test("popup state caps active downloads to 5 and supports inline pause/resume", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async (url, init) => {
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.1.0" });
      }
      if (url.endsWith("/api/v1/downloads") && init?.method === "GET") {
        return jsonResponse([
          { id: "done-1", url: "https://e.org/0", filename: "done.zip", status: "completed", downloaded_bytes: 100, total_bytes: 100, speed_bps: 0 },
          { id: "p-1", url: "https://e.org/1", filename: "p1.iso", status: "paused", downloaded_bytes: 50, total_bytes: 100, speed_bps: 0 },
          { id: "d-1", url: "https://e.org/2", filename: "d1.iso", status: "downloading", downloaded_bytes: 20, total_bytes: 100, speed_bps: 5000 },
          { id: "d-2", url: "https://e.org/3", filename: "d2.iso", status: "downloading", downloaded_bytes: 30, total_bytes: 100, speed_bps: 6000 },
          { id: "d-3", url: "https://e.org/4", filename: "d3.iso", status: "downloading", downloaded_bytes: 40, total_bytes: 100, speed_bps: 7000 },
          { id: "d-4", url: "https://e.org/5", filename: "d4.iso", status: "downloading", downloaded_bytes: 50, total_bytes: 100, speed_bps: 8000 },
          { id: "d-5", url: "https://e.org/6", filename: "d5.iso", status: "downloading", downloaded_bytes: 60, total_bytes: 100, speed_bps: 9000 },
        ]);
      }
      if (url.endsWith("/api/v1/downloads/d-1/pause") && init?.method === "POST") {
        return jsonResponse({ id: "d-1", url: "https://e.org/2", filename: "d1.iso", status: "paused" });
      }
      return jsonResponse({ error: "not found" }, 404);
    });

    await handleInstalled(rt.deps);
    await saveSettings(storage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "valid-token",
      extensions: ["iso"],
      minSizeBytes: 0,
    });

    const snapshot = (await handleExtensionMessage(rt.deps, {
      kind: "get_popup_state",
      tabId: 7,
    })) as PopupStateSnapshot;
    assert.equal(snapshot.authValid, true);
    assert.equal(snapshot.downloads.length, 5);
    assert.equal(snapshot.downloads.every((d) => d.status === "downloading"), true);

    const paused = await handleExtensionMessage(rt.deps, {
      kind: "control_download",
      id: "d-1",
      action: "pause",
    });
    assert.ok("ok" in paused && paused.ok);
  });
});
