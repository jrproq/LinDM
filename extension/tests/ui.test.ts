import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { describe, test } from "node:test";
import { fileURLToPath } from "node:url";

import { handleExtensionMessage } from "../src/background.js";
import type { ExtensionMessage } from "../src/messaging.js";
import { initOptions } from "../src/options.js";
import { initPopup } from "../src/popup.js";
import { loadSessionState, loadSettings, saveSessionState, saveSettings } from "../src/storage.js";
import { createTestContext, jsonResponse } from "./helpers.js";

const extensionRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");

function extractHtmlIds(html: string): Set<string> {
  const ids = new Set<string>();
  for (const match of html.matchAll(/\bid="([^"]+)"/g)) {
    if (match[1]) {
      ids.add(match[1]);
    }
  }
  return ids;
}

function extractTsQueriedIds(source: string): string[] {
  const ids: string[] = [];
  const blockMatch = /queryRequiredIds<[\s\S]*?>\(\{([\s\S]*?)\}\)/.exec(source);
  if (blockMatch?.[1]) {
    for (const match of blockMatch[1].matchAll(/:\s*"([^"]+)"/g)) {
      if (match[1]) {
        ids.push(match[1]);
      }
    }
  }
  for (const match of source.matchAll(/getElementById\("([^"]+)"\)/g)) {
    if (match[1]) {
      ids.push(match[1]);
    }
  }
  return ids;
}

class StubClassList {
  private readonly classes = new Set<string>();
  add(...names: string[]): void {
    for (const n of names) this.classes.add(n);
  }
  remove(...names: string[]): void {
    for (const n of names) this.classes.delete(n);
  }
  toggle(name: string, force?: boolean): boolean {
    if (force === true) {
      this.classes.add(name);
      return true;
    }
    if (force === false) {
      this.classes.delete(name);
      return false;
    }
    if (this.classes.has(name)) {
      this.classes.delete(name);
      return false;
    }
    this.classes.add(name);
    return true;
  }
  contains(name: string): boolean {
    return this.classes.has(name);
  }
}

class StubElement {
  readonly tagName: string;
  id = "";
  className = "";
  private _textContent = "";
  textContentWrites = 0;
  title = "";
  type = "";
  value = "";
  checked = false;
  private _disabled = false;
  readonly dataset: Record<string, string> = {};
  readonly style: Record<string, string> = {};
  readonly classList = new StubClassList();
  readonly attributes = new Map<string, string>();
  readonly children: StubElement[] = [];
  parentNode: StubElement | null = null;
  private readonly listeners = new Map<string, Array<(event: unknown) => unknown>>();
  private readonly ownerDoc: StubDocument;

  constructor(tagName: string, ownerDoc: StubDocument, id = "") {
    this.tagName = tagName.toUpperCase();
    this.ownerDoc = ownerDoc;
    this.id = id;
  }

  get textContent(): string {
    return this._textContent;
  }

  set textContent(value: string) {
    this.textContentWrites += 1;
    this._textContent = String(value);
  }

  get disabled(): boolean {
    return this._disabled;
  }

  set disabled(value: boolean) {
    this._disabled = Boolean(value);
    if (this._disabled && this.ownerDoc.activeElement === this) {
      this.ownerDoc.activeElement = null;
    }
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, String(value));
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  removeAttribute(name: string): void {
    this.attributes.delete(name);
  }

  hasAttribute(name: string): boolean {
    return this.attributes.has(name);
  }

  append(...nodes: Array<StubElement | string>): void {
    for (const node of nodes) {
      if (typeof node === "string") {
        this.textContent += node;
      } else {
        if (node.parentNode) {
          node.remove();
        }
        node.parentNode = this;
        this.children.push(node);
      }
    }
  }

  insertBefore(node: StubElement, ref: StubElement | null): StubElement {
    if (node.parentNode) {
      node.remove();
    }
    node.parentNode = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx >= 0) {
      this.children.splice(idx, 0, node);
    } else {
      this.children.push(node);
    }
    return node;
  }

  remove(): void {
    if (!this.parentNode) return;
    const idx = this.parentNode.children.indexOf(this);
    if (idx >= 0) {
      this.parentNode.children.splice(idx, 1);
    }
    if (this.ownerDoc.activeElement === this || this.containsNode(this.ownerDoc.activeElement)) {
      this.ownerDoc.activeElement = null;
    }
    this.parentNode = null;
  }

  containsNode(target: StubElement | null): boolean {
    let cur = target;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }

  replaceChildren(...nodes: Array<StubElement | string>): void {
    for (const child of [...this.children]) {
      child.remove();
    }
    this.append(...nodes);
  }

  focus(): void {
    this.ownerDoc.activeElement = this;
  }

  addEventListener(type: string, listener: (event: unknown) => unknown): void {
    const list = this.listeners.get(type) ?? [];
    list.push(listener);
    this.listeners.set(type, list);
  }

  async dispatch(type: string, event: unknown = { preventDefault() {} }): Promise<void> {
    const list = this.listeners.get(type) ?? [];
    for (const fn of list) {
      await fn(event);
    }
  }

  findAll(predicate: (el: StubElement) => boolean): StubElement[] {
    const out: StubElement[] = [];
    for (const child of this.children) {
      if (predicate(child)) out.push(child);
      out.push(...child.findAll(predicate));
    }
    return out;
  }
}

class StubDocument {
  readonly byId = new Map<string, StubElement>();
  activeElement: StubElement | null = null;

  register(id: string, tag = "div", attrs?: Record<string, string>): StubElement {
    const node = new StubElement(tag, this, id);
    if (attrs) {
      for (const [k, v] of Object.entries(attrs)) {
        node.setAttribute(k, v);
      }
    }
    this.byId.set(id, node);
    return node;
  }

  getElementById(id: string): StubElement | null {
    return this.byId.get(id) ?? null;
  }

  createElement(tag: string): StubElement {
    return new StubElement(tag, this);
  }

  addEventListener(): void {}
}

class StubWindow {
  private readonly listeners = new Map<string, Array<() => void>>();
  addEventListener(type: string, cb: () => void): void {
    const list = this.listeners.get(type) ?? [];
    list.push(cb);
    this.listeners.set(type, list);
  }
  trigger(type: string): void {
    for (const cb of this.listeners.get(type) ?? []) {
      cb();
    }
  }
  open(): void {}
}

function withDomEnv(
  doc: StubDocument,
  win: StubWindow,
  browserApi: unknown,
  fn: () => Promise<void>
): Promise<void> {
  const g = globalThis as Record<string, unknown>;
  const prevDoc = g["document"];
  const prevWin = g["window"];
  const prevBrowser = g["browser"];
  const prevChrome = g["chrome"];
  g["document"] = doc;
  g["window"] = win;
  g["browser"] = browserApi;
  g["chrome"] = undefined;
  return fn().finally(() => {
    win.trigger("pagehide");
    win.trigger("unload");
    g["document"] = prevDoc;
    g["window"] = prevWin;
    g["browser"] = prevBrowser;
    g["chrome"] = prevChrome;
  });
}

describe("HTML vs TS DOM ID parity", () => {
  test("every ID queried by popup.ts and options.ts exists in popup.html and options.html", async () => {
    const [popupHtml, optionsHtml, popupTs, optionsTs] = await Promise.all([
      readFile(path.join(extensionRoot, "popup.html"), "utf8"),
      readFile(path.join(extensionRoot, "options.html"), "utf8"),
      readFile(path.join(extensionRoot, "src", "popup.ts"), "utf8"),
      readFile(path.join(extensionRoot, "src", "options.ts"), "utf8"),
    ]);

    const popupHtmlIds = extractHtmlIds(popupHtml);
    const popupTsIds = extractTsQueriedIds(popupTs);
    assert.ok(popupTsIds.length >= 20, "expected popup.ts to query >= 20 DOM IDs");
    for (const id of popupTsIds) {
      assert.ok(popupHtmlIds.has(id), `popup.html missing DOM ID "${id}" queried by popup.ts`);
    }

    const optionsHtmlIds = extractHtmlIds(optionsHtml);
    const optionsTsIds = extractTsQueriedIds(optionsTs);
    assert.ok(optionsTsIds.length >= 15, "expected options.ts to query >= 15 DOM IDs");
    for (const id of optionsTsIds) {
      assert.ok(optionsHtmlIds.has(id), `options.html missing DOM ID "${id}" queried by options.ts`);
    }

    // options.html Show/Hide toggle uses constant label + aria-pressed without label drift, and no inline style=
    const toggleTag = /<button\b[^>]*\bid="toggle-token-btn"[^>]*>/.exec(optionsHtml)?.[0] ?? "";
    assert.ok(toggleTag.length > 0, "options.html must define #toggle-token-btn");
    assert.ok(/\baria-label="Show connection token"/.test(toggleTag), "toggle must declare aria-label");
    assert.ok(/\baria-pressed="false"/.test(toggleTag), "toggle must declare aria-pressed=false");
    assert.equal(/\bstyle=/.test(optionsHtml), false, "options.html must not contain inline style attributes");
    assert.ok(
      /id="daemon-port"[\s\S]*?name="daemonPort"[\s\S]*?inputmode="numeric"/.test(optionsHtml),
      "daemon-port must declare name and inputmode=numeric"
    );
    assert.ok(
      /id="min-size-kb"[\s\S]*?name="minSizeKb"[\s\S]*?inputmode="numeric"/.test(optionsHtml),
      "min-size-kb must declare name and inputmode=numeric"
    );

    // popup.html capture checkbox matches native checkbox semantics without role="switch"
    const captureTag = /<input\b[^>]*\bid="toggle-enabled"[^>]*>/.exec(popupHtml)?.[0] ?? "";
    assert.ok(captureTag.length > 0, "popup.html must define #toggle-enabled");
    assert.equal(/\brole="switch"/.test(captureTag), false);

    // popup.html keeps diagnostic counters inside a collapsed <details> disclosure
    assert.ok(
      /<details\b[^>]*\bid="diagnostics-details"/.test(popupHtml),
      "popup.html must wrap diagnostic counters in #diagnostics-details"
    );
    assert.equal(
      /<details\b[^>]*\bid="diagnostics-details"[^>]*\bopen\b/.test(popupHtml),
      false,
      "#diagnostics-details must start collapsed"
    );

    // popup.html and styles.css fix intrinsic popup width on <html> and <body> so browsers do not overextend the right edge
    assert.ok(/<html\b[^>]*\bclass="popup-html"/.test(popupHtml), "popup.html must set class=popup-html on <html>");
    const stylesCss = await readFile(path.join(extensionRoot, "styles.css"), "utf8");
    assert.ok(
      /\.popup-html\s*\{[^}]*\bwidth:\s*356px;[^}]*\boverflow-x:\s*hidden;/s.test(stylesCss),
      "styles.css must constrain .popup-html width to 356px with overflow-x: hidden"
    );
    assert.ok(
      /\.popup-body\s*\{[^}]*\bwidth:\s*356px;[^}]*\bmax-width:\s*100%;/s.test(stylesCss),
      "styles.css must constrain .popup-body to 356px with max-width: 100%"
    );
  });
});

describe("Options page stability and accessibility", () => {
  function buildOptionsDom(): StubDocument {
    const doc = new StubDocument();
    for (const id of [
      "options-loading",
      "options-error",
      "options-form",
      "daemon-port",
      "endpoint-preview",
      "daemon-port-error",
      "test-daemon-btn",
      "daemon-test-status",
      "auth-token",
      "toggle-token-btn",
      "extensions",
      "reset-extensions-btn",
      "min-size-kb",
      "min-size-help",
      "min-size-prefix",
      "min-size-preview",
      "min-size-suffix",
      "min-size-error",
      "save-btn",
      "save-status",
    ]) {
      doc.register(id);
    }
    doc.getElementById("auth-token")!.type = "password";
    const toggleBtn = doc.getElementById("toggle-token-btn")!;
    toggleBtn.textContent = "Show";
    toggleBtn.setAttribute("aria-label", "Show connection token");
    toggleBtn.setAttribute("aria-pressed", "false");
    return doc;
  }

  test("preserves stored enabled and authToken when saving options without editing token, and clears error/pairing on explicit token save", async () => {
    const rt = await createTestContext({
      install: true,
      settings: { enabled: true, authToken: "", minSizeBytes: 1024 * 1024 },
    });
    const doc = buildOptionsDom();
    const win = new StubWindow();
    const browserApi = {
      runtime: {
        sendMessage: (msg: ExtensionMessage) => handleExtensionMessage(rt.deps, msg),
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initOptions();

      // Simulate user toggling enabled=false and pairing via popup while options tab stayed open
      const current = await loadSettings(rt.storage);
      await saveSettings(rt.storage, { ...current, enabled: false, authToken: "paired-via-popup" });

      // Now user edits min-size-kb in the stale options tab and saves
      const minSizeInput = doc.getElementById("min-size-kb")!;
      minSizeInput.value = "512";
      await doc.getElementById("options-form")!.dispatch("submit");

      const afterStaleSave = await loadSettings(rt.storage);
      assert.equal(afterStaleSave.enabled, false, "saving options must preserve stored enabled flag");
      assert.equal(
        afterStaleSave.authToken,
        "paired-via-popup",
        "saving options without editing token must not silently unpair"
      );
      assert.equal(afterStaleSave.minSizeBytes, 512 * 1024);

      // Now set stale session error & pending pairing, edit token explicitly, and save
      const session = await loadSessionState(rt.storage);
      await saveSessionState(rt.storage, {
        ...session,
        lastError: "Old 401 error",
        pendingPairing: { requestId: "req-old", code: "123456", expiresAtMs: Date.now() + 60_000 },
      });
      const tokenInput = doc.getElementById("auth-token")!;
      tokenInput.value = "manual-new-token";
      await tokenInput.dispatch("input");
      await doc.getElementById("options-form")!.dispatch("submit");

      const afterTokenSave = await loadSettings(rt.storage);
      assert.equal(afterTokenSave.authToken, "manual-new-token");
      const cleanedSession = await loadSessionState(rt.storage);
      assert.equal(cleanedSession.lastError, null);
      assert.equal(cleanedSession.pendingPairing, null);

      // Verify aria-invalid + focus on first invalid field, and Show toggle aria-pressed without label drift
      const portInput = doc.getElementById("daemon-port")!;
      portInput.value = "99999";
      minSizeInput.value = "-5";
      await doc.getElementById("options-form")!.dispatch("submit");
      assert.equal(portInput.getAttribute("aria-invalid"), "true");
      assert.equal(minSizeInput.getAttribute("aria-invalid"), "true");
      assert.equal(doc.activeElement, portInput, "submit error must focus first invalid field");
      portInput.value = "47291";
      await portInput.dispatch("input");
      assert.equal(portInput.getAttribute("aria-invalid"), null);

      await doc.getElementById("options-form")!.dispatch("submit");
      assert.equal(doc.activeElement, minSizeInput, "submit error must focus min-size-kb when port is valid");

      // Blank "" and non-integer "1.5" must both be rejected without coercing to 0 or saving.
      for (const badKb of ["", "   ", "1.5"]) {
        minSizeInput.value = badKb;
        await minSizeInput.dispatch("input");
        assert.equal(doc.getElementById("min-size-preview")!.textContent, "Invalid");
        assert.equal(doc.getElementById("min-size-prefix")!.textContent, "Threshold: ");
        await doc.getElementById("options-form")!.dispatch("submit");
        assert.equal(minSizeInput.getAttribute("aria-invalid"), "true", `expected invalid for "${badKb}"`);
        assert.equal((await loadSettings(rt.storage)).minSizeBytes, 512 * 1024);
      }

      minSizeInput.value = "0";
      await minSizeInput.dispatch("input");
      assert.equal(doc.getElementById("min-size-prefix")!.textContent, "Catching all file sizes (");
      assert.equal(doc.getElementById("min-size-preview")!.textContent, "0 KB");
      assert.equal(doc.getElementById("min-size-suffix")!.textContent, " minimum).");

      minSizeInput.value = "512";
      await minSizeInput.dispatch("input");
      assert.equal(minSizeInput.getAttribute("aria-invalid"), null);

      const toggleBtn = doc.getElementById("toggle-token-btn")!;
      await toggleBtn.dispatch("click");
      assert.equal(tokenInput.type, "text");
      assert.equal(toggleBtn.textContent, "Show");
      assert.equal(toggleBtn.getAttribute("aria-pressed"), "true");
      await toggleBtn.dispatch("click");
      assert.equal(tokenInput.type, "password");
      assert.equal(toggleBtn.getAttribute("aria-pressed"), "false");
    });
  });

  test("distinguishes invalid port, unreachable daemon, auth failure, missing token, and unsaved-change state without logging tokens", async () => {
    const rt = await createTestContext({
      install: true,
      settings: { enabled: true, daemonPort: 47291, authToken: "super-secret-token", minSizeBytes: 1024 * 1024 },
    });
    const doc = buildOptionsDom();
    const win = new StubWindow();
    const browserApi = {
      runtime: {
        sendMessage: (msg: ExtensionMessage) => handleExtensionMessage(rt.deps, msg),
      },
    };

    let fetchMode: "ok" | "offline" | "auth_401" = "ok";
    const logged: string[] = [];
    const origLog = console.log;
    const origWarn = console.warn;
    const origError = console.error;
    console.log = (...args: unknown[]) => logged.push(args.map(String).join(" "));
    console.warn = (...args: unknown[]) => logged.push(args.map(String).join(" "));
    console.error = (...args: unknown[]) => logged.push(args.map(String).join(" "));
    const prevFetch = globalThis.fetch;
    globalThis.fetch = (async (url: string | URL | Request) => {
      const s = String(url);
      if (fetchMode === "offline") {
        throw new Error("ECONNREFUSED");
      }
      if (s.endsWith("/health")) {
        return jsonResponse({ status: "ok", version: "1.0.0" });
      }
      if (fetchMode === "auth_401") {
        return jsonResponse({ error: "unauthorized" }, 401);
      }
      return jsonResponse([]);
    }) as typeof fetch;

    try {
      await withDomEnv(doc, win, browserApi, async () => {
        await initOptions();
        const portInput = doc.getElementById("daemon-port")!;
        const tokenInput = doc.getElementById("auth-token")!;
        const testBtn = doc.getElementById("test-daemon-btn")!;
        const testStatus = doc.getElementById("daemon-test-status")!;
        const saveStatus = doc.getElementById("save-status")!;
        const extInput = doc.getElementById("extensions")!;
        const resetBtn = doc.getElementById("reset-extensions-btn")!;

        // Authenticated success
        await testBtn.dispatch("click");
        assert.equal(testStatus.dataset["tone"], "ok");
        assert.ok(/Connected to rustdownload v1\.0\.0/.test(testStatus.textContent));

        // Auth failure (401)
        fetchMode = "auth_401";
        await testBtn.dispatch("click");
        assert.equal(testStatus.dataset["tone"], "error");
        assert.ok(/token was rejected/i.test(testStatus.textContent));

        // Unreachable daemon
        fetchMode = "offline";
        await testBtn.dispatch("click");
        assert.equal(testStatus.dataset["tone"], "error");
        assert.ok(/Could not reach rustdownload/.test(testStatus.textContent));

        // Missing token warning when daemon is reachable
        fetchMode = "ok";
        tokenInput.value = "";
        await tokenInput.dispatch("input");
        assert.equal(saveStatus.dataset["tone"], "warn");
        assert.ok(/Unsaved changes/.test(saveStatus.textContent));
        await testBtn.dispatch("click");
        assert.equal(testStatus.dataset["tone"], "warn");
        assert.ok(/no connection token/i.test(testStatus.textContent));

        // Invalid port
        portInput.value = "70000";
        await portInput.dispatch("input");
        await testBtn.dispatch("click");
        assert.equal(portInput.getAttribute("aria-invalid"), "true");
        assert.equal(testStatus.classList.contains("hidden"), true);

        // Reset defaults marks unsaved changes when list was edited
        portInput.value = "47291";
        await portInput.dispatch("input");
        extInput.value = "zip";
        await extInput.dispatch("input");
        await resetBtn.dispatch("click");
        assert.ok(/mp4/.test(extInput.value));

        assert.equal(
          logged.some((line) => line.includes("super-secret-token")),
          false,
          "token must never be logged to console"
        );
      });
    } finally {
      globalThis.fetch = prevFetch;
      console.log = origLog;
      console.warn = origWarn;
      console.error = origError;
    }
  });
});

describe("Popup stability, in-place DOM updates, and accessibility", () => {
  function buildPopupDom(): StubDocument {
    const doc = new StubDocument();
    for (const id of [
      "pair-panel",
      "pair-btn",
      "pair-pending",
      "pair-code",
      "pair-status-note",
      "daemon-status",
      "toggle-enabled",
      "refresh-btn",
      "open-options-btn",
      "error-banner",
      "offline-panel",
      "downloads-panel",
      "downloads-count",
      "downloads-empty",
      "downloads-list",
      "media-loading",
      "media-empty",
      "media-error",
      "media-connect-note",
      "media-list",
      "media-count",
      "handoff-count",
      "filter-summary",
      "desktop-update-notice",
      "action-status",
      "status-recovery",
      "retry-connect-btn",
      "status-settings-btn",
    ]) {
      doc.register(id);
    }
    return doc;
  }

  test("updates download rows in place preserving focus, adds ARIA labels/progressbar, preserves Sent state and transient error, and clears stale lists on error", async () => {
    let failState = false;
    let progressBytes = 25;
    let downloadStatus = "downloading";

    const doc = buildPopupDom();
    const win = new StubWindow();
    const browserApi = {
      tabs: {
        query: async () => [{ id: 7, url: "https://video.example/watch" }],
      },
      runtime: {
        getManifest: () => ({ version: "1.0.0" }),
        sendMessage: async (msg: ExtensionMessage) => {
          if (msg.kind === "get_popup_state") {
            if (failState) {
              throw new Error("Background disconnected");
            }
            return {
              settings: {
                enabled: true,
                daemonPort: 47291,
                authToken: "tok",
                extensions: ["zip", "mp4"],
                minSizeBytes: 1024,
              },
              session: {
                daemonReachable: true,
                daemonVersion: "1.0.0",
                lastCheckedAtIso: "2026-12-16T00:00:00.000Z",
                lastError: null,
                activeHandoffs: [],
                pendingPairing: null,
              },
              tabId: 7,
              media: [
                {
                  url: "https://cdn.example/clip.mp4",
                  mimeType: "video/mp4",
                  kind: "video",
                  filename: "clip.mp4",
                  sizeBytes: 2048,
                  detectedAtIso: "2026-12-16T00:00:00.000Z",
                },
              ],
              downloads: [
                {
                  id: "dl-1",
                  url: "https://cdn.example/archive.zip",
                  filename: "archive.zip",
                  status: downloadStatus,
                  downloaded_bytes: progressBytes,
                  total_bytes: 100,
                  speed_bps: 1024,
                },
                {
                  id: "dl-2",
                  url: "https://cdn.example/stream.bin",
                  filename: "stream.bin",
                  status: "downloading",
                  downloaded_bytes: 4096,
                  total_bytes: null,
                  speed_bps: 512,
                },
              ],
              authValid: true,
            };
          }
          if (msg.kind === "download_media") {
            return { ok: true, downloadId: "dl-media-1" };
          }
          if (msg.kind === "control_download") {
            return { ok: false, error: "Temporary pause error" };
          }
          return { ok: false, error: "unexpected" };
        },
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initPopup();

      const dlList = doc.getElementById("downloads-list")!;
      assert.equal(dlList.children.length, 2);
      const firstRow = dlList.children[0]!;
      const pauseBtn = firstRow.findAll((el) => el.tagName === "BUTTON")[0]!;
      const progress = firstRow.findAll((el) => el.tagName === "PROGRESS")[0]!;

      assert.equal(pauseBtn.getAttribute("aria-label"), "Pause archive.zip");
      assert.equal(progress.getAttribute("max"), "100");
      assert.equal(progress.getAttribute("value"), "25");
      assert.equal(progress.getAttribute("aria-label"), "Progress for archive.zip");

      // Unknown total size omits value for native indeterminate <progress>
      const indeterminateProgress = dlList.children[1]!.findAll((el) => el.tagName === "PROGRESS")[0]!;
      assert.equal(indeterminateProgress.hasAttribute("value"), false);

      // Click media download button -> "Sent to rustdownload"
      const mediaConnectNote = doc.getElementById("media-connect-note")!;
      assert.equal(mediaConnectNote.classList.contains("hidden"), true);
      const mediaList = doc.getElementById("media-list")!;
      const mediaBtn = mediaList.children[0]!.findAll((el) => el.tagName === "BUTTON")[0]!;
      assert.equal(mediaBtn.getAttribute("aria-label"), "Download clip.mp4");
      assert.equal(mediaBtn.title, "");
      await mediaBtn.dispatch("click");
      assert.equal(mediaBtn.textContent, "Sent to rustdownload");
      assert.equal(mediaBtn.classList.contains("btn-sent"), true);
      assert.equal(mediaBtn.getAttribute("aria-label"), "Sent clip.mp4 to rustdownload");
      assert.equal(doc.getElementById("action-status")!.textContent, "Sent clip.mp4 to rustdownload");

      // Focus the pause button and trigger a transient control error
      pauseBtn.focus();
      await pauseBtn.dispatch("click");
      const errorBanner = doc.getElementById("error-banner")!;
      assert.equal(errorBanner.textContent, "Temporary pause error");
      assert.equal(errorBanner.classList.contains("hidden"), false);

      // Simulate a background refresh tick (after 1s) by updating progress and waiting for chained setTimeout
      progressBytes = 60;
      downloadStatus = "paused";
      await new Promise((resolve) => setTimeout(resolve, 1100));

      // Verify in-place DOM update: SAME row and SAME pause/resume button node survived!
      assert.equal(dlList.children[0], firstRow, "download row must be updated in place");
      assert.equal(doc.activeElement, pauseBtn, "keyboard focus must survive background refresh");
      assert.equal(pauseBtn.textContent, "Resume");
      assert.equal(pauseBtn.getAttribute("aria-label"), "Resume archive.zip");
      assert.equal(progress.getAttribute("value"), "60");
      assert.equal(progress.classList.contains("dl-progress-paused"), true);
      assert.equal(progress.dataset["status"], "paused");

      // "Sent to rustdownload" state and transient error banner must survive background refresh!
      assert.equal(mediaBtn.textContent, "Sent to rustdownload");
      assert.equal(mediaBtn.classList.contains("btn-sent"), true);
      assert.equal(mediaBtn.getAttribute("aria-label"), "Sent clip.mp4 to rustdownload");
      assert.equal(mediaBtn.disabled, true);
      assert.equal(errorBanner.textContent, "Temporary pause error");
      assert.equal(errorBanner.classList.contains("hidden"), false);

      // Now trigger an error during refresh -> stale lists must be cleared
      failState = true;
      await doc.getElementById("refresh-btn")!.dispatch("click");
      await new Promise((resolve) => setTimeout(resolve, 20));
      assert.equal(dlList.children.length, 0, "stale downloads list must be cleared on error");
      assert.equal(mediaList.children.length, 0, "stale media list must be cleared on error");
      assert.equal(doc.getElementById("downloads-panel")!.classList.contains("hidden"), true);
    });
  });

  test("shows visible inline helper note instead of title tooltip when media cannot be sent", async () => {
    const doc = buildPopupDom();
    const win = new StubWindow();
    const browserApi = {
      tabs: { query: async () => [{ id: 9, url: "https://video.example/watch" }] },
      runtime: {
        getManifest: () => ({ version: "1.0.0" }),
        sendMessage: async () => ({
          settings: {
            enabled: true,
            daemonPort: 47291,
            authToken: "",
            extensions: ["mp4"],
            minSizeBytes: 1024,
          },
          session: {
            daemonReachable: true,
            daemonVersion: "1.0.0",
            lastCheckedAtIso: "2026-12-16T00:00:00.000Z",
            lastError: null,
            activeHandoffs: [],
            pendingPairing: null,
          },
          tabId: 9,
          media: [
            {
              url: "https://cdn.example/clip.mp4",
              mimeType: "video/mp4",
              kind: "video",
              filename: "clip.mp4",
              sizeBytes: 2048,
              detectedAtIso: "2026-12-16T00:00:00.000Z",
            },
          ],
          downloads: [],
          authValid: false,
        }),
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initPopup();
      const connectNote = doc.getElementById("media-connect-note")!;
      assert.equal(connectNote.classList.contains("hidden"), false);
      const mediaBtn = doc.getElementById("media-list")!.children[0]!.findAll((el) => el.tagName === "BUTTON")[0]!;
      assert.equal(mediaBtn.disabled, true);
      assert.equal(mediaBtn.title, "");
      assert.equal(mediaBtn.getAttribute("aria-describedby"), "media-connect-note");
    });
  });

  test("keeps polling on queued downloads, refreshes after media click, and formats unknown-size paused/queued rows cleanly", async () => {
    let stateLoads = 0;
    let handoffCount = 0;
    let downloads = [
      {
        id: "dl-queued",
        url: "https://cdn.example/queued.bin",
        filename: "queued.bin",
        status: "queued",
        downloaded_bytes: 0,
        total_bytes: null as number | null,
        speed_bps: 0,
      },
      {
        id: "dl-paused-unknown",
        url: "https://cdn.example/stream.bin",
        filename: "stream.bin",
        status: "paused",
        downloaded_bytes: 4096,
        total_bytes: null as number | null,
        speed_bps: 0,
      },
    ];

    const doc = buildPopupDom();
    const win = new StubWindow();
    const browserApi = {
      tabs: { query: async () => [{ id: 15, url: "https://video.example/watch" }] },
      runtime: {
        getManifest: () => ({ version: "1.0.0" }),
        sendMessage: async (msg: ExtensionMessage) => {
          if (msg.kind === "get_popup_state") {
            stateLoads += 1;
            return {
              settings: {
                enabled: true,
                daemonPort: 47291,
                authToken: "tok",
                extensions: ["mp4"],
                minSizeBytes: 1024,
              },
              session: {
                daemonReachable: true,
                daemonVersion: "1.0.0",
                lastCheckedAtIso: "2026-12-23T00:00:00.000Z",
                lastError: null,
                activeHandoffs: Array.from({ length: handoffCount }, (_, i) => ({
                  downloadId: `dl-${i}`,
                  url: "https://cdn.example/clip.mp4",
                  filename: "clip.mp4",
                  createdAtIso: "2026-12-23T00:00:00.000Z",
                })),
                pendingPairing: null,
              },
              tabId: 15,
              media: [
                {
                  url: "https://cdn.example/clip.mp4",
                  mimeType: "video/mp4",
                  kind: "video",
                  filename: "clip.mp4",
                  sizeBytes: 2048,
                  detectedAtIso: "2026-12-23T00:00:00.000Z",
                },
              ],
              downloads,
              authValid: true,
            };
          }
          if (msg.kind === "download_media") {
            handoffCount += 1;
            downloads = [
              ...downloads,
              {
                id: "dl-clip",
                url: "https://cdn.example/clip.mp4",
                filename: "clip.mp4",
                status: "queued",
                downloaded_bytes: 0,
                total_bytes: 2048,
                speed_bps: 0,
              },
            ];
            return { ok: true, downloadId: "dl-clip" };
          }
          return { ok: false, error: "unexpected" };
        },
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initPopup();
      assert.equal(stateLoads, 1);

      // F-12: queued shows "Queued", unknown-size paused shows byte count + "Paused" (not "Paused Paused").
      const dlList = doc.getElementById("downloads-list")!;
      const queuedSpans = dlList.children[0]!.findAll((el) => el.tagName === "SPAN").map((s) => s.textContent);
      assert.deepEqual(queuedSpans, ["0 B", "Queued"]);
      const pausedSpans = dlList.children[1]!.findAll((el) => el.tagName === "SPAN").map((s) => s.textContent);
      assert.deepEqual(pausedSpans, ["4.0 KB", "Paused"]);

      // F-01: clicking "Download with rustdownload" triggers immediate popup refresh updating Sent & Active count.
      const mediaBtn = doc.getElementById("media-list")!.children[0]!.findAll((el) => el.tagName === "BUTTON")[0]!;
      await mediaBtn.dispatch("click");
      await new Promise((resolve) => setTimeout(resolve, 20));
      assert.equal(stateLoads, 2);
      assert.equal(doc.getElementById("handoff-count")!.textContent, "1");
      assert.equal(doc.getElementById("downloads-count")!.textContent, "3 active");

      // F-01: queued downloads keep background polling alive.
      await new Promise((resolve) => setTimeout(resolve, 1100));
      assert.ok(stateLoads >= 3, `expected queued download polling to refresh state, got ${stateLoads}`);
    });
  });

  test("toggle_during_in_flight_load_never_deadlocks_polling_or_refresh", async () => {
    let stateLoads = 0;
    let enabled = true;
    let releaseBlockedLoad: (() => void) | null = null;
    const makeSnapshot = () => ({
      settings: {
        enabled,
        daemonPort: 47291,
        authToken: "tok",
        extensions: ["zip"],
        minSizeBytes: 1024,
      },
      session: {
        daemonReachable: true,
        daemonVersion: "1.0.0",
        lastCheckedAtIso: "2026-12-24T00:00:00.000Z",
        lastError: null,
        activeHandoffs: [],
        pendingPairing: null,
      },
      tabId: 11,
      media: [],
      downloads: [
        {
          id: "dl-1",
          url: "https://cdn.example/big.iso",
          filename: "big.iso",
          status: "downloading",
          downloaded_bytes: 50,
          total_bytes: 100,
          speed_bps: 1024,
        },
      ],
      authValid: true,
    });

    const doc = buildPopupDom();
    const win = new StubWindow();
    const browserApi = {
      tabs: { query: async () => [{ id: 11, url: "https://example.com" }] },
      runtime: {
        getManifest: () => ({ version: "1.0.0" }),
        sendMessage: async (msg: ExtensionMessage) => {
          if (msg.kind === "get_popup_state") {
            stateLoads += 1;
            if (stateLoads === 2) {
              await new Promise<void>((resolve) => {
                releaseBlockedLoad = resolve;
              });
            }
            return makeSnapshot();
          }
          if (msg.kind === "set_enabled") {
            enabled = msg.enabled;
            return makeSnapshot();
          }
          return { ok: false, error: "unexpected" };
        },
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initPopup();
      assert.equal(stateLoads, 1);
      assert.equal(doc.getElementById("filter-summary")!.textContent, "1 file type");

      const refreshBtn = doc.getElementById("refresh-btn")!;
      const toggleEl = doc.getElementById("toggle-enabled")!;

      // Start an explicit Refresh load that stays in flight
      void refreshBtn.dispatch("click");
      await new Promise((resolve) => setTimeout(resolve, 20));
      assert.equal(stateLoads, 2);
      assert.ok(
        refreshBtn.disabled || refreshBtn.getAttribute("aria-disabled") === "true",
        "refresh button should indicate busy while load is in flight"
      );

      // Toggle "Catch browser downloads" mid-load, incrementing stateLoadSeq
      toggleEl.checked = false;
      await toggleEl.dispatch("change");

      // Now let the earlier in-flight refresh load finish
      releaseBlockedLoad?.();
      await new Promise((resolve) => setTimeout(resolve, 20));

      // Refresh must be re-enabled and 1s polling must NOT be deadlocked
      assert.equal(refreshBtn.disabled, false);
      assert.equal(refreshBtn.getAttribute("aria-disabled"), null);

      await new Promise((resolve) => setTimeout(resolve, 1150));
      assert.ok(stateLoads >= 3, `expected 1s polling to continue after mid-load toggle, got ${stateLoads}`);
    });
  });

  test("syncListOrder_and_async_buttons_preserve_keyboard_focus", async () => {
    let reversed = false;
    let paired = true;
    let releaseControl: (() => void) | null = null;
    let releaseRefresh: (() => void) | null = null;
    let loadCount = 0;

    const dl1 = {
      id: "dl-1",
      url: "https://cdn.example/one.zip",
      filename: "one.zip",
      status: "downloading",
      downloaded_bytes: 20,
      total_bytes: 100,
      speed_bps: 100,
    };
    const dl2 = {
      id: "dl-2",
      url: "https://cdn.example/two.zip",
      filename: "two.zip",
      status: "downloading",
      downloaded_bytes: 40,
      total_bytes: 100,
      speed_bps: 200,
    };

    const doc = buildPopupDom();
    const win = new StubWindow();
    const browserApi = {
      tabs: { query: async () => [{ id: 12, url: "https://example.com" }] },
      runtime: {
        getManifest: () => ({ version: "1.0.0" }),
        sendMessage: async (msg: ExtensionMessage) => {
          if (msg.kind === "get_popup_state") {
            loadCount += 1;
            if (loadCount === 3) {
              await new Promise<void>((resolve) => {
                releaseRefresh = resolve;
              });
            }
            return {
              settings: {
                enabled: true,
                daemonPort: 47291,
                authToken: paired ? "tok" : "",
                extensions: ["zip", "mp4"],
                minSizeBytes: 1024,
              },
              session: {
                daemonReachable: true,
                daemonVersion: "1.0.0",
                lastCheckedAtIso: "2026-12-24T00:00:00.000Z",
                lastError: null,
                activeHandoffs: [],
                pendingPairing: null,
              },
              tabId: 12,
              media: [
                {
                  url: "https://cdn.example/clip.mp4",
                  mimeType: "video/mp4",
                  kind: "video",
                  filename: "clip.mp4",
                  sizeBytes: 2048,
                  detectedAtIso: "2026-12-24T00:00:00.000Z",
                },
              ],
              downloads: paired ? (reversed ? [dl2, dl1] : [dl1, dl2]) : [],
              authValid: paired,
            };
          }
          if (msg.kind === "control_download") {
            await new Promise<void>((resolve) => {
              releaseControl = resolve;
            });
            return { ok: true };
          }
          if (msg.kind === "set_enabled") {
            return {
              settings: {
                enabled: msg.enabled,
                daemonPort: 47291,
                authToken: "tok",
                extensions: ["zip", "mp4"],
                minSizeBytes: 1024,
              },
              session: {
                daemonReachable: true,
                daemonVersion: "1.0.0",
                lastCheckedAtIso: "2026-12-24T00:00:00.000Z",
                lastError: null,
                activeHandoffs: [],
                pendingPairing: null,
              },
              tabId: 12,
              media: [],
              downloads: [],
              authValid: true,
            };
          }
          if (msg.kind === "start_pairing") {
            return { ok: true, status: "pending", code: "654321" };
          }
          if (msg.kind === "poll_pairing") {
            return { ok: true, status: "pending" };
          }
          return { ok: false, error: "unexpected" };
        },
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initPopup();

      const dlList = doc.getElementById("downloads-list")!;
      const mediaList = doc.getElementById("media-list")!;
      const row2 = dlList.children[1]!;
      const pauseBtn2 = row2.findAll((el) => el.tagName === "BUTTON")[0]!;

      // Async pause/resume button keeps focus in flight and across syncListOrder reorder
      pauseBtn2.focus();
      const clickPromise = pauseBtn2.dispatch("click");
      await new Promise((resolve) => setTimeout(resolve, 10));
      assert.equal(doc.activeElement, pauseBtn2, "in-flight pause button must not drop focus");
      reversed = true;
      releaseControl?.();
      await clickPromise;
      await new Promise((resolve) => setTimeout(resolve, 20));
      assert.equal(dlList.children[0], row2, "dl-2 should reorder to top");
      assert.equal(doc.activeElement, pauseBtn2, "syncListOrder must preserve keyboard focus on moved row");

      // Refresh button keeps focus in flight and does not hide existing media list
      const refreshBtn = doc.getElementById("refresh-btn")!;
      refreshBtn.focus();
      void refreshBtn.dispatch("click");
      await new Promise((resolve) => setTimeout(resolve, 10));
      assert.equal(doc.activeElement, refreshBtn, "refresh button must not drop focus while loading");
      assert.equal(mediaList.classList.contains("hidden"), false, "refresh must not flash-hide existing media list");
      releaseRefresh?.();
      await new Promise((resolve) => setTimeout(resolve, 20));
      assert.equal(doc.activeElement, refreshBtn);

      // Toggle checkbox keeps focus
      const toggleEl = doc.getElementById("toggle-enabled")!;
      toggleEl.focus();
      toggleEl.checked = false;
      await toggleEl.dispatch("change");
      assert.equal(doc.activeElement, toggleEl, "toggle checkbox must keep focus after async update");

      // Hiding #pair-btn moves focus to #pair-pending
      paired = false;
      await refreshBtn.dispatch("click");
      await new Promise((resolve) => setTimeout(resolve, 20));
      const pairBtn = doc.getElementById("pair-btn")!;
      const pairPending = doc.getElementById("pair-pending")!;
      pairBtn.focus();
      await pairBtn.dispatch("click");
      assert.equal(pairBtn.classList.contains("hidden"), true);
      assert.equal(doc.activeElement, pairPending, "hiding #pair-btn must focus #pair-pending");
    });

    // Options page async buttons (Test connection & Save settings) also preserve focus
    const rt = await createTestContext({
      install: true,
      settings: { enabled: true, authToken: "tok", minSizeBytes: 1024 * 1024 },
    });
    const optDoc = new StubDocument();
    for (const id of [
      "options-loading",
      "options-error",
      "options-form",
      "daemon-port",
      "endpoint-preview",
      "daemon-port-error",
      "test-daemon-btn",
      "daemon-test-status",
      "auth-token",
      "toggle-token-btn",
      "extensions",
      "reset-extensions-btn",
      "min-size-kb",
      "min-size-help",
      "min-size-prefix",
      "min-size-preview",
      "min-size-suffix",
      "min-size-error",
      "save-btn",
      "save-status",
    ]) {
      optDoc.register(id);
    }
    const optWin = new StubWindow();
    const optBrowserApi = {
      runtime: {
        sendMessage: (msg: ExtensionMessage) => handleExtensionMessage(rt.deps, msg),
      },
    };
    const prevFetch = globalThis.fetch;
    globalThis.fetch = (async () => jsonResponse({ status: "ok", version: "1.0.0" })) as typeof fetch;
    try {
      await withDomEnv(optDoc, optWin, optBrowserApi, async () => {
        await initOptions();
        const testBtn = optDoc.getElementById("test-daemon-btn")!;
        testBtn.focus();
        await testBtn.dispatch("click");
        assert.equal(optDoc.activeElement, testBtn, "test connection button must preserve focus");

        // Editing port clears stale test connection status
        const portInput = optDoc.getElementById("daemon-port")!;
        portInput.value = "47292";
        await portInput.dispatch("input");
        assert.equal(optDoc.getElementById("daemon-test-status")!.classList.contains("hidden"), true);
        assert.equal(optDoc.getElementById("daemon-test-status")!.textContent, "");

        const saveBtn = optDoc.getElementById("save-btn")!;
        saveBtn.focus();
        await optDoc.getElementById("options-form")!.dispatch("submit");
        assert.equal(optDoc.activeElement, saveBtn, "save button must preserve focus");
      });
    } finally {
      globalThis.fetch = prevFetch;
    }
  });

  test("live_regions_do_not_rewrite_identical_text_on_1s_poll", async () => {
    let lastError: string | null = null;
    const doc = buildPopupDom();
    const win = new StubWindow();
    const browserApi = {
      tabs: { query: async () => [{ id: 13, url: "https://example.com" }] },
      runtime: {
        getManifest: () => ({ version: "1.0.0" }),
        sendMessage: async (msg: ExtensionMessage) => {
          if (msg.kind === "get_popup_state") {
            return {
              settings: {
                enabled: true,
                daemonPort: 47291,
                authToken: "tok",
                extensions: ["zip", "mp4"],
                minSizeBytes: 1024,
              },
              session: {
                daemonReachable: true,
                daemonVersion: "1.0.0",
                lastCheckedAtIso: "2026-12-24T00:00:00.000Z",
                lastError,
                activeHandoffs: [],
                pendingPairing: null,
              },
              tabId: 13,
              media: [],
              downloads: [
                {
                  id: "dl-1",
                  url: "https://cdn.example/file.bin",
                  filename: "file.bin",
                  status: "downloading",
                  downloaded_bytes: 50,
                  total_bytes: 100,
                  speed_bps: 1024,
                },
              ],
              authValid: true,
            };
          }
          return { ok: false, error: "unexpected" };
        },
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initPopup();

      const statusEl = doc.getElementById("daemon-status")!;
      const errorBanner = doc.getElementById("error-banner")!;
      const mediaError = doc.getElementById("media-error")!;

      const statusWritesAfterInit = statusEl.textContentWrites;
      const errorWritesAfterInit = errorBanner.textContentWrites;
      const mediaErrorWritesAfterInit = mediaError.textContentWrites;

      // Let 1s poll tick with identical status and no errors
      await new Promise((resolve) => setTimeout(resolve, 1150));

      assert.equal(
        statusEl.textContentWrites,
        statusWritesAfterInit,
        "daemon-status live region must not rewrite identical text on 1s poll"
      );
      assert.equal(
        errorBanner.textContentWrites,
        errorWritesAfterInit,
        "error-banner live region must not rewrite identical text on 1s poll"
      );
      assert.equal(
        mediaError.textContentWrites,
        mediaErrorWritesAfterInit,
        "media-error live region must not rewrite identical text on 1s poll"
      );

      // Show an error on one poll, then clear it on the next -> errorBanner.textContent must be cleared to ""
      lastError = "Daemon returned 503";
      await new Promise((resolve) => setTimeout(resolve, 1100));
      assert.equal(errorBanner.textContent, "Daemon returned 503");
      assert.equal(errorBanner.classList.contains("hidden"), false);

      lastError = null;
      await new Promise((resolve) => setTimeout(resolve, 1100));
      assert.equal(errorBanner.classList.contains("hidden"), true);
      assert.equal(errorBanner.textContent, "", "error-banner textContent must be cleared on hide");
    });
  });

  test("shows disconnected inline recovery actions and wires Retry and Settings buttons", async () => {
    let loads = 0;
    let openedOptions = 0;
    let reachable = false;
    const doc = buildPopupDom();
    const win = new StubWindow();
    const browserApi = {
      tabs: { query: async () => [{ id: 16, url: "https://example.com" }] },
      runtime: {
        getManifest: () => ({ version: "1.0.0" }),
        openOptionsPage: async () => {
          openedOptions += 1;
        },
        sendMessage: async (msg: ExtensionMessage) => {
          if (msg.kind === "get_popup_state") {
            loads += 1;
            return {
              settings: {
                enabled: true,
                daemonPort: 47291,
                authToken: "tok",
                extensions: ["zip"],
                minSizeBytes: 1024,
              },
              session: {
                daemonReachable: reachable,
                daemonVersion: reachable ? "1.0.0" : null,
                lastCheckedAtIso: "2026-12-29T00:00:00.000Z",
                lastError: null,
                activeHandoffs: [],
                pendingPairing: null,
              },
              tabId: 16,
              media: [],
              downloads: [],
              authValid: reachable,
            };
          }
          return { ok: false, error: "unexpected" };
        },
      },
    };

    await withDomEnv(doc, win, browserApi, async () => {
      await initPopup();
      assert.equal(doc.getElementById("daemon-status")!.dataset["state"], "offline");
      assert.equal(doc.getElementById("daemon-status")!.textContent, "Disconnected");
      assert.equal(doc.getElementById("status-recovery")!.classList.contains("hidden"), false);

      await doc.getElementById("status-settings-btn")!.dispatch("click");
      assert.equal(openedOptions, 1);

      reachable = true;
      await doc.getElementById("retry-connect-btn")!.dispatch("click");
      await new Promise((resolve) => setTimeout(resolve, 20));
      assert.equal(loads, 2);
      assert.equal(doc.getElementById("daemon-status")!.dataset["state"], "connected");
      assert.equal(doc.getElementById("daemon-status")!.textContent, "Connected");
      assert.equal(doc.getElementById("status-recovery")!.classList.contains("hidden"), true);
    });
  });
});
