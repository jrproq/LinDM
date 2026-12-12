import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  BackgroundDependencies,
  CONTEXT_MENU_ID,
  CookieStoreInfo,
  ExtensionCookie,
  handleContextMenuClick,
  handleDownloadCreated,
  handleExtensionMessage,
  handleHeadersReceived,
  handleInstalled,
  handlePingDaemon,
  handlePollPairing,
  handleRuntimeMessage,
  handleStartPairing,
  handleTabCleared,
  isTrustedExtensionSender,
  PAIRING_POLL_ALARM,
  PopupStateSnapshot,
  resumePendingPairingIfPresent,
} from "../src/background.js";
import type { FetchLike } from "../src/messaging.js";
import { isRestrictedMediaUrl, NATIVE_HOST_NAME, requestNativeToken } from "../src/messaging.js";
import { isExtensionNewerThanDaemon, parseSemver } from "../src/popup.js";
import {
  addTabMedia,
  clearTabMedia,
  DEFAULT_DAEMON_PORT,
  DEFAULT_SESSION_STATE,
  DEFAULT_SETTINGS,
  ExtensionStorageBackend,
  loadSessionState,
  loadSettings,
  loadTabMedia,
  normalizeExtensions,
  saveSessionState,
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
  pausedIds: number[];
  resumedIds: number[];
  cancelledIds: number[];
  erasedIds: number[];
  cookieQueries: Array<{ url: string; storeId?: string }>;
  createdAlarms: Array<{ name: string; delayInMinutes: number }>;
  clearedAlarms: string[];
  badges: Array<{ tabId: number; count: number }>;
  requests: Array<{ url: string; init?: RequestInit }>;
}

interface MockCookieOptions {
  byUrl?: Record<string, ExtensionCookie[]>;
  byStore?: Record<string, Record<string, ExtensionCookie[]>>;
  stores?: CookieStoreInfo[];
}

function createMockRuntime(
  storage: ExtensionStorageBackend,
  handler: FetchLike,
  cookiesInput: Record<string, ExtensionCookie[]> | MockCookieOptions = {}
): MockRuntime {
  const isOptions =
    "byUrl" in cookiesInput || "byStore" in cookiesInput || "stores" in cookiesInput;
  const cookieOpts: MockCookieOptions = isOptions
    ? (cookiesInput as MockCookieOptions)
    : { byUrl: cookiesInput as Record<string, ExtensionCookie[]> };

  const pausedIds: number[] = [];
  const resumedIds: number[] = [];
  const cancelledIds: number[] = [];
  const erasedIds: number[] = [];
  const cookieQueries: Array<{ url: string; storeId?: string }> = [];
  const createdAlarms: Array<{ name: string; delayInMinutes: number }> = [];
  const clearedAlarms: string[] = [];
  const badges: Array<{ tabId: number; count: number }> = [];
  const requests: Array<{ url: string; init?: RequestInit }> = [];

  const deps: BackgroundDependencies = {
    storage,
    fetchFn: async (input, init) => {
      requests.push(init !== undefined ? { url: input, init } : { url: input });
      return handler(input, init);
    },
    cookies: {
      async getAll(url, storeId) {
        cookieQueries.push(storeId !== undefined ? { url, storeId } : { url });
        if (storeId !== undefined && cookieOpts.byStore?.[storeId]) {
          return cookieOpts.byStore[storeId]?.[url] ?? [];
        }
        return cookieOpts.byUrl?.[url] ?? [];
      },
      ...(cookieOpts.stores !== undefined
        ? {
            async getAllCookieStores() {
              return cookieOpts.stores ?? [];
            },
          }
        : {}),
    },
    downloads: {
      async pause(id) {
        pausedIds.push(id);
      },
      async resume(id) {
        resumedIds.push(id);
      },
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
    alarms: {
      create(name, delayInMinutes) {
        createdAlarms.push({ name, delayInMinutes });
      },
      clear(name) {
        clearedAlarms.push(name);
      },
    },
    userAgent: "LinDM-Test-Browser/1.0",
    now: () => new Date("2026-12-08T00:00:00.000Z"),
  };

  return {
    deps,
    pausedIds,
    resumedIds,
    cancelledIds,
    erasedIds,
    cookieQueries,
    createdAlarms,
    clearedAlarms,
    badges,
    requests,
  };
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
    assert.deepEqual(rt.pausedIds, [99]);
    assert.deepEqual(rt.resumedIds, []);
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
    const extraHeaders = parsedBody["headers"] as Record<string, string> | undefined;
    assert.equal(extraHeaders, undefined);
    assert.equal(extraHeaders?.["Cookie"], undefined);
    assert.equal(extraHeaders?.["Referer"], undefined);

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
    await saveSettings(storage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "paired-token",
      extensions: ["zip", "iso"],
      minSizeBytes: 1024 * 1024,
    });
    const outcome = await handleDownloadCreated(rt.deps, {
      id: 101,
      url: "https://example.org/archive.zip",
      fileSize: 5 * 1024 * 1024,
    });

    assert.equal(outcome.intercepted, false);
    if (!outcome.intercepted) {
      assert.equal(outcome.reason, "daemon_offline");
    }
    assert.deepEqual(rt.pausedIds, []);
    assert.deepEqual(rt.cancelledIds, []);
  });

  test("skips interception immediately when unpaired (empty authToken)", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async () => jsonResponse({ status: "ok", version: "0.1.0" }));
    await handleInstalled(rt.deps);

    const outcome = await handleDownloadCreated(rt.deps, {
      id: 200,
      url: "https://example.org/archive.iso",
      fileSize: 10 * 1024 * 1024,
    });
    assert.deepEqual(outcome, { intercepted: false, reason: "unpaired" });
    assert.equal(rt.requests.length, 0);
    assert.deepEqual(rt.pausedIds, []);
    assert.deepEqual(rt.cancelledIds, []);
    assert.deepEqual(rt.resumedIds, []);
  });

  test("pauses then resumes browser download without cancelling when daemon returns 401 or 502", async () => {
    for (const rejectStatus of [401, 502]) {
      const storage: ExtensionStorageBackend = {
        local: new InMemoryStorageArea(),
        session: new InMemoryStorageArea(),
      };
      const rt = createMockRuntime(storage, async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.1.0" });
        }
        if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
          return jsonResponse({ error: `HTTP ${rejectStatus}` }, rejectStatus);
        }
        return jsonResponse({ error: "unexpected" }, 500);
      });

      await handleInstalled(rt.deps);
      await saveSettings(storage, {
        enabled: true,
        daemonPort: DEFAULT_DAEMON_PORT,
        authToken: "stale-token",
        extensions: ["iso"],
        minSizeBytes: 0,
      });

      const outcome = await handleDownloadCreated(rt.deps, {
        id: 300 + rejectStatus,
        url: "https://example.org/file.iso",
        fileSize: 5 * 1024 * 1024,
      });
      assert.equal(outcome.intercepted, true);
      assert.equal(outcome.result.ok, false);
      if (!outcome.result.ok) {
        assert.equal(outcome.result.status, rejectStatus);
      }
      assert.deepEqual(rt.pausedIds, [300 + rejectStatus]);
      assert.deepEqual(rt.resumedIds, [300 + rejectStatus]);
      assert.deepEqual(rt.cancelledIds, []);
      assert.deepEqual(rt.erasedIds, []);
    }
  });

  test("scopes cookie lookups by storeId for Firefox containers, Private/Incognito, context menu, and media", async () => {
    const targetUrl = "https://private.example.org/archive.iso";
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const postedBodies: Array<Record<string, unknown>> = [];
    const rt = createMockRuntime(
      storage,
      async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.1.0" });
        }
        if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
          postedBodies.push(JSON.parse(String(init.body)) as Record<string, unknown>);
          return jsonResponse({ id: "dl-scoped", url: targetUrl, filename: "archive.iso", status: "downloading" }, 201);
        }
        return jsonResponse({ error: "not found" }, 404);
      },
      {
        stores: [
          { id: "firefox-container-2", tabIds: [9], incognito: false },
          { id: "0", tabIds: [1], incognito: false },
          { id: "1", tabIds: [2], incognito: true },
        ],
        byUrl: {
          [targetUrl]: [{ name: "regular", value: "must-not-leak" }],
        },
        byStore: {
          "0": { [targetUrl]: [{ name: "regular", value: "default-cookie" }] },
          "1": { [targetUrl]: [{ name: "priv", value: "incognito-cookie" }] },
          "firefox-container-2": { [targetUrl]: [{ name: "work", value: "container-cookie" }] },
        },
      }
    );

    await handleInstalled(rt.deps);
    await saveSettings(storage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "paired-token",
      extensions: ["iso"],
      minSizeBytes: 0,
    });

    await handleDownloadCreated(rt.deps, {
      id: 401,
      url: targetUrl,
      fileSize: 2 * 1024 * 1024,
      cookieStoreId: "firefox-container-2",
    });
    assert.deepEqual(rt.cookieQueries[0], { url: targetUrl, storeId: "firefox-container-2" });
    assert.equal(postedBodies[0]?.["cookies"], "work=container-cookie");

    await handleDownloadCreated(rt.deps, {
      id: 402,
      url: targetUrl,
      fileSize: 2 * 1024 * 1024,
      incognito: true,
    });
    assert.deepEqual(rt.cookieQueries[1], { url: targetUrl, storeId: "1" });
    assert.equal(postedBodies[1]?.["cookies"], "priv=incognito-cookie");

    await handleContextMenuClick(rt.deps, {
      menuItemId: CONTEXT_MENU_ID,
      linkUrl: targetUrl,
      cookieStoreId: "firefox-container-2",
    });
    assert.deepEqual(rt.cookieQueries[2], { url: targetUrl, storeId: "firefox-container-2" });
    assert.equal(postedBodies[2]?.["cookies"], "work=container-cookie");

    await handleExtensionMessage(rt.deps, {
      kind: "download_media",
      url: targetUrl,
      cookieStoreId: "1",
    });
    assert.deepEqual(rt.cookieQueries[3], { url: targetUrl, storeId: "1" });
    assert.equal(postedBodies[3]?.["cookies"], "priv=incognito-cookie");

    await handleDownloadCreated(rt.deps, {
      id: 404,
      url: targetUrl,
      fileSize: 2 * 1024 * 1024,
      incognito: false,
    });
    assert.deepEqual(rt.cookieQueries[4], { url: targetUrl, storeId: "0" });
    assert.equal(postedBodies[4]?.["cookies"], "regular=default-cookie");

    const noPrivBodies: Array<Record<string, unknown>> = [];
    const noPrivRt = createMockRuntime(
      storage,
      async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.1.0" });
        }
        if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
          noPrivBodies.push(JSON.parse(String(init.body)) as Record<string, unknown>);
          return jsonResponse({ id: "dl-nopriv", url: targetUrl, filename: "archive.iso", status: "downloading" }, 201);
        }
        return jsonResponse({ error: "not found" }, 404);
      },
      {
        stores: [{ id: "0", tabIds: [1], incognito: false }],
        byUrl: { [targetUrl]: [{ name: "regular", value: "must-not-leak" }] },
        byStore: { "0": { [targetUrl]: [{ name: "regular", value: "must-not-leak" }] } },
      }
    );

    await handleDownloadCreated(noPrivRt.deps, {
      id: 403,
      url: targetUrl,
      fileSize: 2 * 1024 * 1024,
      incognito: true,
    });
    assert.equal(noPrivRt.cookieQueries.length, 0);
    assert.equal(noPrivBodies[0]?.["cookies"], undefined);

    const containerOnlyBodies: Array<Record<string, unknown>> = [];
    const containerOnlyRt = createMockRuntime(
      storage,
      async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.3.0" });
        }
        if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
          containerOnlyBodies.push(JSON.parse(String(init.body)) as Record<string, unknown>);
          return jsonResponse({ id: "dl-cont", url: targetUrl, filename: "archive.iso", status: "downloading" }, 201);
        }
        return jsonResponse({ error: "not found" }, 404);
      },
      {
        stores: [
          { id: "firefox-default", tabIds: [1] },
          { id: "firefox-container-1", tabIds: [2] },
        ],
        byStore: {
          "firefox-container-1": { [targetUrl]: [{ name: "work", value: "must-not-leak" }] },
        },
      }
    );
    await handleDownloadCreated(containerOnlyRt.deps, {
      id: 405,
      url: targetUrl,
      fileSize: 2 * 1024 * 1024,
      incognito: true,
    });
    assert.equal(containerOnlyRt.cookieQueries.length, 0);
    assert.equal(containerOnlyBodies[0]?.["cookies"], undefined);

    const unpairedStorage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const unpairedRt = createMockRuntime(
      unpairedStorage,
      async () => jsonResponse({ status: "ok", version: "0.3.0" }),
      { [targetUrl]: [{ name: "sid", value: "must-not-leak" }] }
    );
    await handleInstalled(unpairedRt.deps);
    const unpairedCtx = await handleContextMenuClick(unpairedRt.deps, {
      menuItemId: CONTEXT_MENU_ID,
      linkUrl: targetUrl,
    });
    assert.ok(unpairedCtx && !unpairedCtx.ok && unpairedCtx.status === 401);
    assert.equal(unpairedRt.cookieQueries.length, 0);
    assert.equal(unpairedRt.requests.length, 0);
  });

  test("respects enabled flag, minSizeBytes threshold, and extension whitelist", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async () => jsonResponse({ status: "ok", version: "0.1.0" }));
    await handleInstalled(rt.deps);
    await saveSettings(storage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "paired-token",
      extensions: ["zip", "iso"],
      minSizeBytes: 1024 * 1024,
    });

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

    let localGets = 0;
    const origGet = storage.local.get.bind(storage.local);
    storage.local.get = async (keys) => {
      localGets += 1;
      return origGet(keys);
    };
    const htmlIgnored = await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://cdn.example.net/watch",
      responseHeaders: [{ name: "Content-Type", value: "text/html; charset=utf-8" }],
    });
    assert.equal(htmlIgnored, null);
    assert.equal(localGets, 0);

    const loopbackIgnored = await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: `http://127.0.0.1:${DEFAULT_DAEMON_PORT}/stream.mp4`,
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    });
    assert.equal(loopbackIgnored, null);
    assert.equal(localGets, 1);
    storage.local.get = origGet;

    await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://cdn.example.net/clip.mp4",
      responseHeaders: [
        { name: "Content-Type", value: "video/mp4" },
        { name: "Content-Length", value: "2097152" },
      ],
    });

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

  test("excludes restricted YouTube and googlevideo URLs from sniffing, context menu, and media handoff", async () => {
    const blockedUrls = [
      "https://www.youtube.com/watch?v=abc",
      "https://youtube.com/watch?v=abc",
      "https://rr1---sn.googlevideo.com/videoplayback",
      "https://googlevideo.com/videoplayback",
      "https://youtu.be/xyz",
      "https://www.youtube-nocookie.com/embed/1",
      "https://YOUTUBE.COM./watch?v=abc",
    ];
    for (const url of blockedUrls) {
      assert.equal(isRestrictedMediaUrl(url), true, `expected restricted: ${url}`);
    }

    const allowedUrls = [
      "https://notyoutube.com/file.mp4",
      "https://example.com/youtube.com/file.mp4",
      "https://cdn.example.net/clip.mp4",
      "not-a-valid-url",
    ];
    for (const url of allowedUrls) {
      assert.equal(isRestrictedMediaUrl(url), false, `expected allowed: ${url}`);
    }

    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async (url, init) => {
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.4.1" });
      }
      if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
        return jsonResponse({ id: "dl-ok", url: "https://notyoutube.com/file.mp4", filename: "file.mp4", status: "downloading" }, 201);
      }
      return jsonResponse({ error: "unexpected" }, 500);
    });
    await handleInstalled(rt.deps);
    await saveSettings(storage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "paired-token",
      extensions: ["mp4"],
      minSizeBytes: 0,
    });

    const sniffed = await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://rr1---sn.googlevideo.com/videoplayback?mime=video/mp4",
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    });
    assert.equal(sniffed, null);
    assert.deepEqual(rt.badges, []);
    assert.deepEqual(await loadTabMedia(storage, 7), []);

    const ctxRes = await handleContextMenuClick(rt.deps, {
      menuItemId: CONTEXT_MENU_ID,
      linkUrl: "https://www.youtube.com/watch?v=abc",
      pageUrl: "https://www.youtube.com/",
    });
    assert.equal(ctxRes, null);

    const mediaRes = await handleExtensionMessage(rt.deps, {
      kind: "download_media",
      url: "https://www.youtube-nocookie.com/embed/1",
    });
    assert.deepEqual(mediaRes, { ok: false, error: "Unsupported media URL." });
    assert.equal(rt.requests.length, 0);
    assert.equal(rt.cookieQueries.length, 0);

    const allowedSniff = await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://notyoutube.com/file.mp4",
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    });
    assert.equal(allowedSniff?.length, 1);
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
    assert.deepEqual(rt.createdAlarms, [{ name: PAIRING_POLL_ALARM, delayInMinutes: 0.5 }]);

    const firstPoll = await handlePollPairing(rt.deps);
    assert.deepEqual(firstPoll, { ok: true, status: "pending", code: "482910", requestId: "req-1" });

    const resumed = await resumePendingPairingIfPresent(rt.deps);
    assert.deepEqual(resumed, { ok: true, status: "approved" });
    assert.deepEqual(rt.clearedAlarms, [PAIRING_POLL_ALARM]);

    const saved = await loadSettings(storage);
    assert.equal(saved.authToken, "paired-token-xyz");
  });

  test("zero-click native bootstrap persists extension token without HTTP pairing", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async () => jsonResponse({ error: "unexpected" }, 500));
    const sent: Array<{ app: string; message: object }> = [];
    rt.deps.sendNativeMessage = async (app, message) => {
      sent.push({ app, message });
      return { ok: true, token: " native-ext-token " };
    };

    await handleInstalled(rt.deps);
    assert.equal((await loadSettings(storage)).authToken, "native-ext-token");
    assert.deepEqual(sent, [{ app: NATIVE_HOST_NAME, message: { type: "get_token" } }]);

    await handleInstalled(rt.deps);
    assert.equal(sent.length, 1);

    await saveSessionState(storage, {
      ...(await loadSessionState(storage)),
      lastError: "Daemon rejected token (HTTP 401).",
      pendingPairing: { requestId: "old", code: "000000", expiresAtMs: Date.now() + 60_000 },
    });
    assert.deepEqual(await handleStartPairing(rt.deps), { ok: true, status: "approved" });
    assert.equal(rt.requests.length, 0);
    const cleanedSession = await loadSessionState(storage);
    assert.equal(cleanedSession.lastError, null);
    assert.equal(cleanedSession.pendingPairing, null);
  });

  test("native bootstrap failures fall back silently to manual HTTP pairing", async () => {
    const failures: Array<NonNullable<BackgroundDependencies["sendNativeMessage"]> | undefined> = [
      undefined,
      () => {
        throw new Error("sendNativeMessage unavailable");
      },
      async () => {
        throw new Error("Specified native messaging host not found.");
      },
      async () => ({ ok: false, error: "unsupported native message request" }),
      async () => ({ ok: true, token: "  " }),
      async () => undefined,
    ];
    for (const failure of failures) {
      const storage: ExtensionStorageBackend = {
        local: new InMemoryStorageArea(),
        session: new InMemoryStorageArea(),
      };
      const rt = createMockRuntime(storage, async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.1.0" });
        }
        if (url.endsWith("/api/v1/pair/request") && init?.method === "POST") {
          return jsonResponse({ request_id: "req-9", code: "123456" });
        }
        return jsonResponse({ error: "not found" }, 404);
      });
      if (failure) {
        rt.deps.sendNativeMessage = failure;
      }

      await handleInstalled(rt.deps);
      assert.equal((await loadSettings(storage)).authToken, "");
      assert.equal((await loadSessionState(storage)).lastError, null);
      const started = await handleStartPairing(rt.deps);
      assert.deepEqual(started, { ok: true, status: "pending", code: "123456", requestId: "req-9" });
    }
  });

  test("native token request times out to null when the host never answers", async () => {
    const startedAt = Date.now();
    let rejectLate: ((err: Error) => void) | undefined;
    const token = await requestNativeToken(
      () =>
        new Promise<unknown>((_resolve, reject) => {
          rejectLate = reject;
        }),
      20
    );
    assert.equal(token, null);
    assert.ok(Date.now() - startedAt < 1000);
    rejectLate?.(new Error("late native host exit"));
    await new Promise((resolve) => setTimeout(resolve, 10));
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
      enabled: false,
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

  test("popup state includes queued downloads ahead of paused and behind downloading", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(storage, async (url, init) => {
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.1.1" });
      }
      if (url.endsWith("/api/v1/downloads") && init?.method === "GET") {
        return jsonResponse([
          { id: "p-1", url: "https://e.org/p", filename: "p.iso", status: "paused", downloaded_bytes: 10, total_bytes: 100, speed_bps: 0 },
          { id: "q-1", url: "https://e.org/q", filename: "q.iso", status: "queued", downloaded_bytes: 0, total_bytes: null, speed_bps: 0 },
          { id: "d-1", url: "https://e.org/d", filename: "d.iso", status: "downloading", downloaded_bytes: 20, total_bytes: 100, speed_bps: 5000 },
          { id: "done-1", url: "https://e.org/c", filename: "c.iso", status: "completed", downloaded_bytes: 100, total_bytes: 100, speed_bps: 0 },
        ]);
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
    assert.deepEqual(
      snapshot.downloads.map((d) => [d.id, d.status]),
      [
        ["d-1", "downloading"],
        ["q-1", "queued"],
        ["p-1", "paused"],
      ]
    );
  });

  test("omits SameSite=Strict cookies on missing or cross-site referers while preserving lax and no_restriction", async () => {
    const storage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: new InMemoryStorageArea(),
    };
    const postedCookies: Array<unknown> = [];
    const targetUrl = "https://cdn.example.org/release.iso";
    const ukUrl = "https://bank.co.uk/statement.iso";
    const cookies: ExtensionCookie[] = [
      { name: "strict_tok", value: "s1", sameSite: "strict" },
      { name: "lax_tok", value: "l1", sameSite: "lax" },
      { name: "none_tok", value: "n1", sameSite: "no_restriction" },
    ];
    const rt = createMockRuntime(
      storage,
      async (url, init) => {
        if (url.endsWith("/health")) {
          return jsonResponse({ status: "ok", version: "0.3.0" });
        }
        if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
          const parsed = JSON.parse(String(init.body)) as Record<string, unknown>;
          postedCookies.push(parsed["cookies"]);
          return jsonResponse({ id: "dl-ss", url: targetUrl, filename: "release.iso", status: "downloading" }, 201);
        }
        return jsonResponse({ error: "not found" }, 404);
      },
      { [targetUrl]: cookies, [ukUrl]: cookies }
    );

    await handleInstalled(rt.deps);
    await saveSettings(storage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "ext-token",
      extensions: ["iso"],
      minSizeBytes: 0,
    });

    await handleDownloadCreated(rt.deps, { id: 501, url: targetUrl, fileSize: 2 * 1024 * 1024 });

    await handleDownloadCreated(rt.deps, { id: 502, url: targetUrl, referrer: "https://evil.net/page", fileSize: 2 * 1024 * 1024 });

    await handleDownloadCreated(rt.deps, { id: 503, url: targetUrl, referrer: "http://cdn.example.org/page", fileSize: 2 * 1024 * 1024 });

    await handleDownloadCreated(rt.deps, { id: 504, url: ukUrl, referrer: "https://evil.co.uk/page", fileSize: 2 * 1024 * 1024 });

    await handleDownloadCreated(rt.deps, { id: 505, url: targetUrl, referrer: "https://www.example.org/dl", fileSize: 2 * 1024 * 1024 });

    assert.deepEqual(postedCookies, [
      "lax_tok=l1; none_tok=n1",
      "lax_tok=l1; none_tok=n1",
      "lax_tok=l1; none_tok=n1",
      "lax_tok=l1; none_tok=n1",
      "strict_tok=s1; lax_tok=l1; none_tok=n1",
    ]);
  });
});

describe("Storage error resilience and runtime.onMessage rejection handling", () => {
  test("falls back to safe defaults on storage read errors and survives storage write errors", async () => {
    const failingArea: StorageAreaLike = {
      async get() {
        throw new Error("storage read failed");
      },
      async set() {
        throw new Error("QuotaExceededError");
      },
      async remove() {
        throw new Error("storage remove failed");
      },
    };
    const failingStorage: ExtensionStorageBackend = {
      local: failingArea,
      session: failingArea,
    };

    assert.deepEqual(await loadSettings(failingStorage), DEFAULT_SETTINGS);
    assert.deepEqual(await loadSessionState(failingStorage), DEFAULT_SESSION_STATE);
    assert.deepEqual(await loadTabMedia(failingStorage, 7), []);

    const saved = await saveSettings(failingStorage, DEFAULT_SETTINGS);
    assert.deepEqual(saved, DEFAULT_SETTINGS);
    let strictSaveFailed = false;
    try {
      await saveSettings(failingStorage, DEFAULT_SETTINGS, true);
    } catch (err) {
      strictSaveFailed = err instanceof Error && /QuotaExceededError/.test(err.message);
    }
    assert.equal(strictSaveFailed, true);
    await saveSessionState(failingStorage, DEFAULT_SESSION_STATE);
    assert.deepEqual(
      await addTabMedia(failingStorage, 7, {
        url: "https://cdn.example.net/clip.mp4",
        mimeType: "video/mp4",
        kind: "video",
        filename: "clip.mp4",
        sizeBytes: 1024,
        detectedAtIso: "2026-12-08T00:00:00.000Z",
      }),
      []
    );
    await clearTabMedia(failingStorage, 7);

    const readOkWriteFailStorage: ExtensionStorageBackend = {
      local: new InMemoryStorageArea(),
      session: {
        async get() {
          return {};
        },
        async set() {
          throw new Error("QuotaExceededError");
        },
        async remove() {
          throw new Error("storage remove failed");
        },
      },
    };
    await saveSettings(readOkWriteFailStorage, {
      enabled: true,
      daemonPort: DEFAULT_DAEMON_PORT,
      authToken: "paired-token",
      extensions: ["iso"],
      minSizeBytes: 0,
    });
    const rt = createMockRuntime(readOkWriteFailStorage, async (url, init) => {
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.3.0" });
      }
      if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
        return jsonResponse({ id: "dl-99", url: "https://example.org/a.iso", filename: "a.iso", status: "downloading" }, 201);
      }
      return jsonResponse({ error: "not found" }, 404);
    });

    const dlOutcome = await handleDownloadCreated(rt.deps, {
      id: 601,
      url: "https://example.org/a.iso",
      fileSize: 2 * 1024 * 1024,
    });
    assert.equal(dlOutcome.intercepted, true);

    const mediaOutcome = await handleHeadersReceived(rt.deps, {
      tabId: 7,
      url: "https://cdn.example.net/clip.mp4",
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    });
    assert.deepEqual(mediaOutcome, []);
  });

  test("handleRuntimeMessage responds with { ok: false, error } when message handling throws", async () => {
    const failingStorage: ExtensionStorageBackend = {
      local: {
        async get() {
          return {};
        },
        async set() {
          throw new Error("QuotaExceededError");
        },
        async remove() {
          return;
        },
      },
      session: new InMemoryStorageArea(),
    };
    const rt = createMockRuntime(failingStorage, async () => jsonResponse({ status: "ok", version: "0.3.0" }));

    assert.equal(handleRuntimeMessage(rt.deps, null, () => {}), false);

    const response = await new Promise<unknown>((resolve) => {
      const keepOpen = handleRuntimeMessage(
        rt.deps,
        { kind: "save_settings", settings: DEFAULT_SETTINGS },
        (res) => resolve(res)
      );
      assert.equal(keepOpen, true);
    });
    assert.deepEqual(response, { ok: false, error: "QuotaExceededError" });

    const nonErrorRt = createMockRuntime(
      { local: new InMemoryStorageArea(), session: new InMemoryStorageArea() },
      async () => jsonResponse({ status: "ok", version: "0.3.0" })
    );
    nonErrorRt.deps.tabs = {
      async getActiveTabId() {
        throw "raw-failure";
      },
    };
    const fallbackResponse = await new Promise<unknown>((resolve) => {
      const keepOpen = handleRuntimeMessage(
        nonErrorRt.deps,
        { kind: "get_popup_state" },
        (res) => resolve(res)
      );
      assert.equal(keepOpen, true);
    });
    assert.deepEqual(fallbackResponse, { ok: false, error: "Internal error" });
  });

  test("isTrustedExtensionSender accepts popup and options tab and rejects missing id or web tabs", () => {
    const extId = "abcdefghijklmnopabcdefghijklmnop";
    const extOrigin = `chrome-extension://${extId}/`;

    assert.equal(isTrustedExtensionSender({ id: extId }, extId, extOrigin), true);
    assert.equal(
      isTrustedExtensionSender({ id: extId, url: `${extOrigin}popup.html` }, extId, extOrigin),
      true
    );
    assert.equal(
      isTrustedExtensionSender(
        { id: extId, tab: { id: 1 }, url: `${extOrigin}options.html` },
        extId,
        extOrigin
      ),
      true
    );

    assert.equal(isTrustedExtensionSender(undefined, extId, extOrigin), false);
    assert.equal(isTrustedExtensionSender({}, extId, extOrigin), false);
    assert.equal(
      isTrustedExtensionSender(
        { tab: { id: 1 }, url: `${extOrigin}options.html` },
        extId,
        extOrigin
      ),
      false
    );
    assert.equal(isTrustedExtensionSender({ id: "other-extension-id" }, extId, extOrigin), false);
    assert.equal(
      isTrustedExtensionSender(
        { id: extId, tab: { id: 2 }, url: "https://evil.example/" },
        extId,
        extOrigin
      ),
      false
    );
    assert.equal(
      isTrustedExtensionSender({ id: extId, tab: { id: 3 } }, extId, extOrigin),
      false
    );
    assert.equal(
      isTrustedExtensionSender({ id: extId, url: "https://evil.example/" }, extId, extOrigin),
      false
    );
  });

  test("handlePollPairing serializes concurrent polls and keeps pendingPairing on transient 403/network errors", async () => {
    const storage = { local: new InMemoryStorageArea(), session: new InMemoryStorageArea() };
    await saveSettings(storage, { ...DEFAULT_SETTINGS, authToken: "" });
    await saveSessionState(storage, {
      ...DEFAULT_SESSION_STATE,
      daemonReachable: true,
      pendingPairing: {
        requestId: "req-single-flight",
        code: "123456",
        expiresAtMs: Date.now() + 60_000,
      },
    });

    let pollFetchCount = 0;
    let releaseFirstFetch!: () => void;
    const firstFetchGate = new Promise<void>((resolve) => {
      releaseFirstFetch = resolve;
    });

    const rt = createMockRuntime(storage, async () => {
      pollFetchCount += 1;
      await firstFetchGate;
      return jsonResponse({ status: "approved", token: "fresh-ext-token" });
    });

    const p1 = handlePollPairing(rt.deps);
    const p2 = handlePollPairing(rt.deps);
    releaseFirstFetch();
    const [r1, r2] = await Promise.all([p1, p2]);
    assert.equal(pollFetchCount, 1);
    assert.deepEqual(r1, { ok: true, status: "approved" });
    assert.deepEqual(r2, { ok: true, status: "approved" });

    const r3 = await handlePollPairing(rt.deps);
    assert.deepEqual(r3, { ok: true, status: "approved" });

    const storage403 = { local: new InMemoryStorageArea(), session: new InMemoryStorageArea() };
    await saveSettings(storage403, { ...DEFAULT_SETTINGS, authToken: "" });
    await saveSessionState(storage403, {
      ...DEFAULT_SESSION_STATE,
      daemonReachable: true,
      pendingPairing: {
        requestId: "req-403",
        code: "654321",
        expiresAtMs: Date.now() + 60_000,
      },
    });
    const rt403 = createMockRuntime(storage403, async () =>
      jsonResponse({ error: "forbidden" }, 403)
    );
    const res403 = await handlePollPairing(rt403.deps);
    assert.equal(res403.ok, false);
    const sessionAfter403 = await loadSessionState(storage403);
    assert.equal(sessionAfter403.pendingPairing?.requestId, "req-403");
  });

  test("handleDownloadCreated skips restricted YouTube URLs even when extension matches", async () => {
    const storage = { local: new InMemoryStorageArea(), session: new InMemoryStorageArea() };
    await saveSettings(storage, {
      ...DEFAULT_SETTINGS,
      enabled: true,
      authToken: "valid-token",
    });
    let fetched = 0;
    const rt = createMockRuntime(storage, async () => {
      fetched += 1;
      return jsonResponse({ status: "ok", version: "0.3.0" });
    });

    const res = await handleDownloadCreated(rt.deps, {
      id: 42,
      url: "https://www.youtube.com/watch.mp4",
      filename: "video.mp4",
      fileSize: 5_000_000,
    });
    assert.deepEqual(res, { intercepted: false, reason: "unsupported_url" });
    assert.equal(fetched, 0);
  });

  test("401 responses trigger native token refresh retry and clear stale token when refresh fails", async () => {
    const storage = { local: new InMemoryStorageArea(), session: new InMemoryStorageArea() };
    await saveSettings(storage, { ...DEFAULT_SETTINGS, authToken: "stale-token" });

    let postAttempts = 0;
    const rt = createMockRuntime(storage, async (input, init) => {
      const url = String(input);
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.3.0" });
      }
      if (url.endsWith("/api/v1/downloads") && init?.method === "POST") {
        postAttempts += 1;
        const auth = (init.headers as Record<string, string>)["Authorization"];
        if (auth === "Bearer stale-token") {
          return jsonResponse({ error: "unauthorized" }, 401);
        }
        if (auth === "Bearer rotated-token") {
          return jsonResponse({
            id: "dl-rotated",
            filename: "file.zip",
            status: "downloading",
            downloaded_bytes: 0,
            total_bytes: 100,
            speed_bps: 0,
          });
        }
      }
      return jsonResponse({ error: "unexpected" }, 500);
    });
    rt.deps.sendNativeMessage = async () => ({ ok: true, token: "rotated-token" });

    const downloadRes = await handleExtensionMessage(rt.deps, {
      kind: "download_media",
      url: "https://example.com/file.zip",
    });
    assert.deepEqual(downloadRes, { ok: true, downloadId: "dl-rotated" });
    assert.equal(postAttempts, 2);
    const updatedSettings = await loadSettings(storage);
    assert.equal(updatedSettings.authToken, "rotated-token");

    const storageFail = { local: new InMemoryStorageArea(), session: new InMemoryStorageArea() };
    await saveSettings(storageFail, { ...DEFAULT_SETTINGS, authToken: "dead-token" });
    const rtFail = createMockRuntime(storageFail, async (input) => {
      const url = String(input);
      if (url.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "0.3.0" });
      }
      return jsonResponse({ error: "unauthorized" }, 401);
    });
    const snap = (await handleExtensionMessage(rtFail.deps, {
      kind: "get_popup_state",
    })) as PopupStateSnapshot;
    assert.equal(snap.authValid, false);
    assert.equal(snap.settings.authToken, "");
    const clearedSettings = await loadSettings(storageFail);
    assert.equal(clearedSettings.authToken, "");
  });

  test("desktop update notice only triggers when extension version is strictly newer than daemon version", () => {
    assert.deepEqual(parseSemver("0.4.2"), [0, 4, 2]);
    assert.deepEqual(parseSemver("v1.2.3"), [1, 2, 3]);
    assert.equal(parseSemver("1.2.3-beta.1"), null);
    assert.equal(parseSemver("1.2"), null);

    assert.equal(isExtensionNewerThanDaemon("0.4.0", "0.3.9"), true);
    assert.equal(isExtensionNewerThanDaemon("1.0.0", "0.9.9"), true);
    assert.equal(isExtensionNewerThanDaemon("0.4.0", "0.4.0"), false);
    assert.equal(isExtensionNewerThanDaemon("0.3.0", "0.4.0"), false);
    assert.equal(isExtensionNewerThanDaemon("0.4.0-rc.1", "0.3.0"), false);
    assert.equal(isExtensionNewerThanDaemon("0.4.0", null), false);
    assert.equal(isExtensionNewerThanDaemon(null, "0.3.0"), false);
  });
});
