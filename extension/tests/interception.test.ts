import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  BackgroundDependencies,
  clearInterceptTracking,
  handleBlockingHeadersReceived,
  handleDownloadCreated,
  markTabNavigated,
} from "../src/background.js";
import {
  cleanBrowserDuplicateFilename,
  detectDownloadFromHeaders,
  filenameFromContentDisposition,
  type FetchLike,
} from "../src/messaging.js";
import {
  DEFAULT_SETTINGS,
  ExtensionStorageBackend,
  saveSettings,
  StorageAreaLike,
} from "../src/storage.js";

class MemoryArea implements StorageAreaLike {
  private readonly store = new Map<string, unknown>();

  async get(keys?: string | string[] | Record<string, unknown> | null): Promise<Record<string, unknown>> {
    if (typeof keys === "string") {
      return this.store.has(keys) ? { [keys]: this.store.get(keys) } : {};
    }
    return Object.fromEntries(this.store.entries());
  }

  async set(items: Record<string, unknown>): Promise<void> {
    for (const [key, value] of Object.entries(items)) {
      this.store.set(key, structuredClone(value));
    }
  }

  async remove(keys: string | string[]): Promise<void> {
    for (const key of Array.isArray(keys) ? keys : [keys]) {
      this.store.delete(key);
    }
  }
}

interface TestHarness {
  deps: BackgroundDependencies;
  submittedPayloads: Array<Record<string, unknown>>;
  cancelledIds: number[];
  removedFileIds: number[];
  erasedIds: number[];
  closedTabIds: number[];
}

async function createHarness(options: {
  fetchHandler: FetchLike;
  tabsById?: Record<number, { url?: string }>;
  removeFileThrows?: boolean;
  nowMs?: () => number;
  settings?: Partial<typeof DEFAULT_SETTINGS>;
}): Promise<TestHarness> {
  const storage: ExtensionStorageBackend = {
    local: new MemoryArea(),
    session: new MemoryArea(),
  };
  await saveSettings(storage, {
    ...DEFAULT_SETTINGS,
    authToken: "test-token",
    ...options.settings,
  });

  const submittedPayloads: Array<Record<string, unknown>> = [];
  const cancelledIds: number[] = [];
  const removedFileIds: number[] = [];
  const erasedIds: number[] = [];
  const closedTabIds: number[] = [];

  const deps: BackgroundDependencies = {
    storage,
    fetchFn: async (input, init) => {
      if (input.endsWith("/api/v1/downloads") && init?.method === "POST" && typeof init.body === "string") {
        submittedPayloads.push(JSON.parse(init.body) as Record<string, unknown>);
      }
      return options.fetchHandler(input, init);
    },
    cookies: {
      async getAll() {
        return [{ name: "sid", value: "abc123" }];
      },
    },
    downloads: {
      async pause() {},
      async resume() {},
      async cancel(id) {
        cancelledIds.push(id);
      },
      async removeFile(id) {
        removedFileIds.push(id);
        if (options.removeFileThrows) {
          throw new Error("file does not exist");
        }
      },
      async erase(id) {
        erasedIds.push(id);
      },
    },
    action: {
      async setBadge() {},
    },
    tabs: {
      async getActiveTabId() {
        return 1;
      },
      async get(tabId) {
        return options.tabsById?.[tabId] ?? null;
      },
      async remove(tabId) {
        closedTabIds.push(tabId);
      },
    },
    ...(options.nowMs ? { now: () => new Date(options.nowMs!()) } : {}),
  };

  return { deps, submittedPayloads, cancelledIds, removedFileIds, erasedIds, closedTabIds };
}

function healthyDaemonFetch(): FetchLike {
  return async (url) => {
    if (url.endsWith("/health")) {
      return new Response(JSON.stringify({ status: "ok", version: "0.4.5" }), { status: 200 });
    }
    return new Response(
      JSON.stringify({
        id: "dl-1",
        url: "https://example.com/file.exe",
        filename: "file.exe",
        status: "queued",
      }),
      { status: 201 }
    );
  };
}

describe("Content-Disposition and header download detection", () => {
  test("parses quoted filename, RFC 5987 filename*, and falls back to URL basename", () => {
    clearInterceptTracking();
    assert.equal(
      filenameFromContentDisposition('attachment; filename="installer-v2.exe"'),
      "installer-v2.exe"
    );
    assert.equal(
      filenameFromContentDisposition(
        "attachment; filename=\"fallback.zip\"; filename*=UTF-8''release%20notes%20(final).zip"
      ),
      "release notes (final).zip"
    );
    assert.equal(
      filenameFromContentDisposition("attachment; filename=archive.tar.gz"),
      "archive.tar.gz"
    );

    const detectedFallback = detectDownloadFromHeaders(
      "https://cdn.example.com/releases/app-linux.tar.gz?token=abc",
      [{ name: "Content-Disposition", value: "attachment" }],
      DEFAULT_SETTINGS.extensions
    );
    assert.deepEqual(detectedFallback, {
      filename: "app-linux.tar.gz",
      sizeBytes: null,
    });
  });

  test("detects attachment and filtered binary files while rejecting text/html web pages", () => {
    const attachment = detectDownloadFromHeaders(
      "https://example.com/download?id=99",
      [
        { name: "Content-Disposition", value: 'attachment; filename="setup.exe"' },
        { name: "Content-Type", value: "application/octet-stream" },
        { name: "Content-Length", value: "4194304" },
      ],
      DEFAULT_SETTINGS.extensions
    );
    assert.deepEqual(attachment, { filename: "setup.exe", sizeBytes: 4194304 });

    const filteredExt = detectDownloadFromHeaders(
      "https://example.com/files/ubuntu.iso",
      [{ name: "Content-Type", value: "application/octet-stream" }],
      DEFAULT_SETTINGS.extensions
    );
    assert.deepEqual(filteredExt, { filename: "ubuntu.iso", sizeBytes: null });

    const htmlPage = detectDownloadFromHeaders(
      "https://example.com/files/readme.zip",
      [{ name: "Content-Type", value: "text/html; charset=utf-8" }],
      DEFAULT_SETTINGS.extensions
    );
    assert.equal(htmlPage, null);
  });

  test("ignores non-GET requests, non-200 responses, and loopback URLs in blocking listener", async () => {
    clearInterceptTracking();
    const harness = await createHarness({ fetchHandler: healthyDaemonFetch() });
    const headers = [{ name: "Content-Disposition", value: 'attachment; filename="app.exe"' }];

    const postRes = await handleBlockingHeadersReceived(harness.deps, {
      url: "https://example.com/app.exe",
      tabId: 1,
      method: "POST",
      statusCode: 200,
      responseHeaders: headers,
    });
    assert.deepEqual(postRes, {});

    const redirectRes = await handleBlockingHeadersReceived(harness.deps, {
      url: "https://example.com/app.exe",
      tabId: 1,
      method: "GET",
      statusCode: 302,
      responseHeaders: headers,
    });
    assert.deepEqual(redirectRes, {});

    const loopbackRes = await handleBlockingHeadersReceived(harness.deps, {
      url: "http://127.0.0.1:8080/app.exe",
      tabId: 1,
      method: "GET",
      statusCode: 200,
      responseHeaders: headers,
    });
    assert.deepEqual(loopbackRes, {});
    assert.equal(harness.submittedPayloads.length, 0);
  });

  test("returns { cancel: true }, closes stray blank tab, and prevents downloads.onCreated double-submit", async () => {
    clearInterceptTracking();
    let now = 1_700_000_000_000;
    const harness = await createHarness({
      fetchHandler: healthyDaemonFetch(),
      tabsById: {
        10: { url: "about:blank" },
        20: { url: "https://example.com/releases" },
      },
      nowMs: () => now,
    });

    markTabNavigated(20);

    const res = await handleBlockingHeadersReceived(harness.deps, {
      url: "https://example.com/downloads/setup.exe",
      tabId: 10,
      method: "GET",
      statusCode: 200,
      type: "main_frame",
      originUrl: "https://example.com/releases",
      responseHeaders: [
        { name: "Content-Disposition", value: 'attachment; filename="setup.exe"' },
        { name: "Content-Length", value: "5242880" },
      ],
    });
    assert.deepEqual(res, { cancel: true });
    assert.deepEqual(harness.closedTabIds, [10]);
    assert.equal(harness.submittedPayloads.length, 1);
    assert.equal(harness.submittedPayloads[0]?.["filename"], "setup.exe");
    assert.equal(harness.submittedPayloads[0]?.["referer"], "https://example.com/releases");
    assert.equal(harness.submittedPayloads[0]?.["cookies"], "sid=abc123");

    // Same URL arriving in downloads.onCreated within TTL must not double-submit.
    now += 1_000;
    const dupResult = await handleDownloadCreated(harness.deps, {
      id: 77,
      url: "https://example.com/downloads/setup.exe",
      filename: "/home/user/Downloads/setup.exe",
      fileSize: 5242880,
    });
    assert.deepEqual(dupResult, { intercepted: false, reason: "recently_intercepted" });
    assert.equal(harness.submittedPayloads.length, 1);

    // Already-navigated tab must not be closed.
    now += 6_000;
    const resNavigated = await handleBlockingHeadersReceived(harness.deps, {
      url: "https://example.com/downloads/other.zip",
      tabId: 20,
      method: "GET",
      statusCode: 200,
      type: "main_frame",
      responseHeaders: [{ name: "Content-Disposition", value: 'attachment; filename="other.zip"' }],
    });
    assert.deepEqual(resNavigated, { cancel: true });
    assert.deepEqual(harness.closedTabIds, [10]);
  });

  test("falls back to {} when daemon is offline or rejects the request", async () => {
    clearInterceptTracking();
    const offlineHarness = await createHarness({
      fetchHandler: async () => {
        throw new Error("ECONNREFUSED");
      },
    });
    const offlineRes = await handleBlockingHeadersReceived(offlineHarness.deps, {
      url: "https://example.com/setup.exe",
      tabId: 5,
      method: "GET",
      statusCode: 200,
      responseHeaders: [{ name: "Content-Disposition", value: 'attachment; filename="setup.exe"' }],
    });
    assert.deepEqual(offlineRes, {});
    assert.deepEqual(offlineHarness.closedTabIds, []);

    const rejectHarness = await createHarness({
      fetchHandler: async (url) => {
        if (url.endsWith("/health")) {
          return new Response(JSON.stringify({ status: "ok", version: "0.4.5" }), { status: 200 });
        }
        return new Response(JSON.stringify({ error: "disk full" }), { status: 500 });
      },
    });
    const rejectRes = await handleBlockingHeadersReceived(rejectHarness.deps, {
      url: "https://example.com/setup.exe",
      tabId: 6,
      method: "GET",
      statusCode: 200,
      responseHeaders: [{ name: "Content-Disposition", value: 'attachment; filename="setup.exe"' }],
    });
    assert.deepEqual(rejectRes, {});
    assert.deepEqual(rejectHarness.closedTabIds, []);
  });
});

describe("Browser duplicate-suffix cleanup in downloads.onCreated", () => {
  test("strips browser collision suffixes while preserving legitimate filenames", () => {
    clearInterceptTracking();
    assert.equal(
      cleanBrowserDuplicateFilename("/home/user/Downloads/file(1).exe", "https://example.com/file.exe"),
      "file.exe"
    );
    assert.equal(
      cleanBrowserDuplicateFilename("C:\\Users\\me\\Downloads\\file (1).exe", "https://example.com/dl?id=1"),
      "file.exe"
    );
    assert.equal(
      cleanBrowserDuplicateFilename(
        "/home/user/Downloads/archive (2).tar.gz",
        "https://example.com/releases/archive.tar.gz"
      ),
      "archive.tar.gz"
    );
    assert.equal(
      cleanBrowserDuplicateFilename(
        "/home/user/Downloads/report_2026.pdf",
        "https://example.com/report_2026.pdf"
      ),
      "report_2026.pdf"
    );
    assert.equal(
      cleanBrowserDuplicateFilename(
        "/home/user/Downloads/my-app (beta).zip",
        "https://example.com/dl"
      ),
      "my-app (beta).zip"
    );
  });

  test("forwards clean filename and runs cancel, removeFile, erase in downloads.onCreated", async () => {
    clearInterceptTracking();
    const harness = await createHarness({
      fetchHandler: healthyDaemonFetch(),
      removeFileThrows: true,
    });

    const outcome = await handleDownloadCreated(harness.deps, {
      id: 42,
      url: "https://example.com/files/installer.exe",
      filename: "/home/user/Downloads/installer(1).exe",
      fileSize: 2 * 1024 * 1024,
    });

    assert.equal(outcome.intercepted, true);
    assert.equal(harness.submittedPayloads.length, 1);
    assert.equal(harness.submittedPayloads[0]?.["filename"], "installer.exe");
    assert.deepEqual(harness.cancelledIds, [42]);
    assert.deepEqual(harness.removedFileIds, [42]);
    assert.deepEqual(harness.erasedIds, [42]);
  });
});
