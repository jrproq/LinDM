import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  clearInterceptTracking,
  filterCookiesForRequest,
  handleBlockingHeadersReceived,
  handleDownloadCreated,
  handleDownloadDeterminingFilename,
  isSameSite,
  markTabNavigated,
  shouldAttachBlockingHeaderListener,
  shouldDeferCreatedToDeterminingFilename,
} from "../src/background.js";
import {
  cleanBrowserDuplicateFilename,
  detectDownloadFromHeaders,
  filenameFromContentDisposition,
  isLoopbackUrl,
  matchesExtensionWhitelist,
} from "../src/messaging.js";
import { DEFAULT_SETTINGS } from "../src/storage.js";
import { createTestContext, jsonResponse, type RouteValue } from "./helpers.js";

const HEALTHY_DAEMON_ROUTES: Record<string, RouteValue> = {
  "GET /health": jsonResponse({ status: "ok", version: "0.5.1" }),
  "POST /api/v1/downloads": jsonResponse(
    { id: "dl-1", url: "https://example.com/file.exe", filename: "file.exe", status: "queued" },
    201
  ),
};

const DEFAULT_INTERCEPT_COOKIES = {
  "https://example.com/downloads/setup.exe": [{ name: "sid", value: "abc123" }],
};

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

  test("returns null when extensions whitelist is empty and enforces whitelist on extractable attachment extensions", () => {
    const emptyWhitelist = detectDownloadFromHeaders(
      "https://example.com/download?id=99",
      [{ name: "Content-Disposition", value: 'attachment; filename="setup.exe"' }],
      []
    );
    assert.equal(emptyWhitelist, null);

    const excludedAttachment = detectDownloadFromHeaders(
      "https://example.com/export?id=1",
      [
        { name: "Content-Disposition", value: 'attachment; filename="report.csv"' },
        { name: "Content-Type", value: "text/csv" },
      ],
      ["zip", "exe"]
    );
    assert.equal(excludedAttachment, null);

    const extensionlessAttachment = detectDownloadFromHeaders(
      "https://example.com/download?id=42",
      [
        { name: "Content-Disposition", value: 'attachment; filename="README"' },
        { name: "Content-Type", value: "application/octet-stream" },
      ],
      ["zip", "exe"]
    );
    assert.equal(extensionlessAttachment, null);
    assert.equal(
      matchesExtensionWhitelist(["zip", "exe"], "README", "https://example.com/download?id=42"),
      false
    );
    assert.equal(
      matchesExtensionWhitelist(["zip", "exe"], "setup.exe", "https://example.com/download?id=99"),
      true
    );
  });

  test("isLoopbackUrl matches loopback IPv4/localhost/IPv6 without blocking 127.example.com", () => {
    assert.equal(isLoopbackUrl("http://localhost:8080/file.zip"), true);
    assert.equal(isLoopbackUrl("http://sub.localhost/file.zip"), true);
    assert.equal(isLoopbackUrl("http://127.0.0.1:47291/file.zip"), true);
    assert.equal(isLoopbackUrl("http://127.0.0.2/file.zip"), true);
    assert.equal(isLoopbackUrl("http://[::1]:8080/file.zip"), true);
    assert.equal(isLoopbackUrl("https://127.example.com/file.zip"), false);
    assert.equal(isLoopbackUrl("https://127.0.0.1.example.com/file.zip"), false);
  });

  test("ignores loopback URLs in handleDownloadCreated", async () => {
    clearInterceptTracking();
    const harness = await createTestContext({
      settings: { authToken: "test-token", extensions: ["zip", "iso"], minSizeBytes: 0 },
      routes: HEALTHY_DAEMON_ROUTES,
    });

    for (const url of [
      "http://localhost:8080/archive.zip",
      "http://127.0.0.1:9000/image.iso",
    ]) {
      const outcome = await handleDownloadCreated(harness.deps, {
        id: 88,
        url,
        fileSize: 5 * 1024 * 1024,
      });
      assert.deepEqual(outcome, { intercepted: false, reason: "unsupported_url" });
    }
    assert.equal(harness.submittedPayloads.length, 0);
  });

  test("ignores non-GET requests, non-200 responses, and loopback URLs in blocking listener", async () => {
    clearInterceptTracking();
    const harness = await createTestContext({
      settings: { authToken: "test-token" },
      routes: HEALTHY_DAEMON_ROUTES,
    });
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
    const harness = await createTestContext({
      settings: { authToken: "test-token" },
      routes: HEALTHY_DAEMON_ROUTES,
      cookies: DEFAULT_INTERCEPT_COOKIES,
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
    const offlineHarness = await createTestContext({
      settings: { authToken: "test-token" },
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

    const rejectHarness = await createTestContext({
      settings: { authToken: "test-token" },
      routes: {
        "GET /health": jsonResponse({ status: "ok", version: "0.5.1" }),
        "POST /api/v1/downloads": jsonResponse({ error: "disk full" }, 500),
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
    const harness = await createTestContext({
      settings: { authToken: "test-token" },
      routes: HEALTHY_DAEMON_ROUTES,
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

  test("defers Chrome onCreated when filename is empty and intercepts extensionless Content-Disposition downloads in onDeterminingFilename", async () => {
    clearInterceptTracking();
    assert.equal(shouldDeferCreatedToDeterminingFilename(true, ""), true);
    assert.equal(shouldDeferCreatedToDeterminingFilename(true, undefined), true);
    assert.equal(shouldDeferCreatedToDeterminingFilename(true, "setup.exe"), false);
    assert.equal(shouldDeferCreatedToDeterminingFilename(false, ""), false);

    const harness = await createTestContext({
      settings: { authToken: "test-token", extensions: ["exe", "zip"], minSizeBytes: 0 },
      routes: HEALTHY_DAEMON_ROUTES,
    });

    let suggestCalls = 0;
    const outcome = await handleDownloadDeterminingFilename(
      harness.deps,
      {
        id: 51,
        url: "https://example.com/download?id=123",
        filename: "installer.exe",
        fileSize: 2 * 1024 * 1024,
      },
      () => {
        suggestCalls += 1;
      }
    );
    assert.equal(outcome.intercepted, true);
    assert.equal(suggestCalls, 1);
    assert.equal(harness.submittedPayloads.length, 1);
    assert.equal(harness.submittedPayloads[0]?.["filename"], "installer.exe");
    assert.deepEqual(harness.cancelledIds, [51]);

    // Non-matching extension still calls suggest() so Chrome never hangs.
    const skipped = await handleDownloadDeterminingFilename(
      harness.deps,
      {
        id: 52,
        url: "https://example.com/download?id=124",
        filename: "notes.txt",
        fileSize: 2 * 1024 * 1024,
      },
      () => {
        suggestCalls += 1;
      }
    );
    assert.deepEqual(skipped, { intercepted: false, reason: "extension_filtered" });
    assert.equal(suggestCalls, 2);
  });

  test("attaches Firefox MV2 blocking listener only when target is firefox and <all_urls> is present", () => {
    assert.equal(shouldAttachBlockingHeaderListener("firefox", true), true);
    assert.equal(shouldAttachBlockingHeaderListener("firefox", false), false);
    assert.equal(shouldAttachBlockingHeaderListener("chrome", true), false);
    assert.equal(shouldAttachBlockingHeaderListener("chrome", false), false);
    assert.equal(shouldAttachBlockingHeaderListener(undefined, true), false);
  });

  test("treats sibling tenants on multi-tenant hosting suffixes as cross-site for SameSite=Strict cookies", () => {
    const tenantPairs: Array<[string, string]> = [
      ["https://alice.github.io/page", "https://bob.github.io/file.zip"],
      ["https://alice.gitlab.io/page", "https://bob.gitlab.io/file.zip"],
      ["https://bucket-a.s3.amazonaws.com/page", "https://bucket-b.s3.amazonaws.com/file.zip"],
      ["https://bucket-a.s3.us-east-1.amazonaws.com/page", "https://bucket-b.s3.us-east-1.amazonaws.com/file.zip"],
      ["https://bucket-a.s3-eu-west-1.amazonaws.com/page", "https://bucket-b.s3-eu-west-1.amazonaws.com/file.zip"],
      ["https://d111.cloudfront.net/page", "https://d222.cloudfront.net/file.zip"],
      ["https://app-a.herokuapp.com/page", "https://app-b.herokuapp.com/file.zip"],
      ["https://app-a.azurewebsites.net/page", "https://app-b.azurewebsites.net/file.zip"],
      ["https://pub-a.r2.dev/page", "https://pub-b.r2.dev/file.zip"],
      ["https://site-a.pages.dev/page", "https://site-b.pages.dev/file.zip"],
      ["https://app-a.vercel.app/page", "https://app-b.vercel.app/file.zip"],
      ["https://app-a.netlify.app/page", "https://app-b.netlify.app/file.zip"],
    ];

    const cookies = [
      { name: "strict_tok", value: "secret", sameSite: "strict" },
      { name: "lax_tok", value: "ok", sameSite: "lax" },
    ];

    for (const [referer, target] of tenantPairs) {
      assert.equal(isSameSite(referer, target), false, `expected cross-site: ${referer} -> ${target}`);
      const filtered = filterCookiesForRequest(cookies, referer, target);
      assert.deepEqual(
        filtered.map((c) => c.name),
        ["lax_tok"],
        `SameSite=Strict cookie must be stripped for ${referer} -> ${target}`
      );
    }

    assert.equal(
      isSameSite("https://sub.alice.github.io/page", "https://alice.github.io/file.zip"),
      true
    );
    assert.equal(
      isSameSite("https://cdn.bucket-a.s3.amazonaws.com/page", "https://bucket-a.s3.amazonaws.com/file.zip"),
      true
    );
    assert.equal(
      isSameSite(
        "https://sub.bucket-a.s3.us-east-1.amazonaws.com/page",
        "https://bucket-a.s3.us-east-1.amazonaws.com/file.zip"
      ),
      true
    );
  });

  test("cleanBrowserDuplicateFilename strips duplicate counters without stripping 4-digit years", () => {
    assert.equal(
      cleanBrowserDuplicateFilename("/tmp/report (1).pdf", "https://example.com/download"),
      "report.pdf"
    );
    assert.equal(
      cleanBrowserDuplicateFilename("/tmp/archive (12).tar.gz", "https://example.com/download"),
      "archive.tar.gz"
    );
    assert.equal(
      cleanBrowserDuplicateFilename("/tmp/report (2026).pdf", "https://example.com/download"),
      "report (2026).pdf"
    );
    assert.equal(
      cleanBrowserDuplicateFilename("/tmp/movie (1999).mkv", "https://example.com/download"),
      "movie (1999).mkv"
    );
  });

  test("Firefox webRequestBlocking deduplicates repeated clicks within recent intercept TTL", async () => {
    clearInterceptTracking();
    const ctx = await createTestContext({
      settings: { authToken: "test-token" },
      routes: HEALTHY_DAEMON_ROUTES,
      cookies: DEFAULT_INTERCEPT_COOKIES,
    });
    const details = {
      url: "https://example.com/downloads/setup.exe",
      method: "GET",
      statusCode: 200,
      tabId: 1,
      responseHeaders: [
        { name: "Content-Disposition", value: 'attachment; filename="setup.exe"' },
        { name: "Content-Length", value: "2097152" },
      ],
    };

    const first = await handleBlockingHeadersReceived(ctx.deps, details);
    const second = await handleBlockingHeadersReceived(ctx.deps, details);
    assert.deepEqual(first, { cancel: true });
    assert.deepEqual(second, { cancel: true });
    const postCalls = ctx.requests.filter(
      (r) => (r.init?.method ?? "GET") === "POST" && r.url.endsWith("/api/v1/downloads")
    );
    assert.equal(postCalls.length, 1, "duplicate click within TTL must only enqueue once");
  });
});
