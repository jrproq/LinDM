import {
  basenameFromPath,
  BrowserCookie,
  CreateDownloadRequest,
  DaemonPostResult,
  detectMediaFromResponse,
  FetchLike,
  filenameFromUrl,
  formatCookieHeader,
  HEALTH_TIMEOUT_MS,
  HttpHeader,
  isLoopbackDaemonUrl,
  isSupportedDownloadUrl,
  matchesExtensionWhitelist,
  pingDaemonHealth,
  postDaemonDownload,
  ExtensionMessage,
} from "./messaging.js";
import {
  addTabMedia,
  clearTabMedia,
  DEFAULT_SESSION_STATE,
  DEFAULT_SETTINGS,
  DetectedMediaItem,
  ExtensionStorageBackend,
  loadSessionState,
  loadSettings,
  loadTabMedia,
  PersistedSettings,
  recordHandoff,
  saveSessionState,
  saveSettings,
  SessionState,
} from "./storage.js";

export interface DownloadCreatedItem {
  id: number;
  url: string;
  finalUrl?: string;
  filename?: string;
  referrer?: string;
  fileSize?: number;
  totalBytes?: number;
}

export interface HeadersReceivedDetails {
  url: string;
  tabId: number;
  responseHeaders?: HttpHeader[];
}

export interface BackgroundDependencies {
  storage: ExtensionStorageBackend;
  fetchFn: FetchLike;
  cookies: {
    getAll(url: string): Promise<BrowserCookie[]>;
  };
  downloads: {
    cancel(downloadId: number): Promise<void>;
    erase?(downloadId: number): Promise<void>;
  };
  action: {
    setBadge(tabId: number, count: number): Promise<void>;
  };
  tabs?: {
    getActiveTabId(): Promise<number | null>;
  };
  userAgent?: string;
  now?: () => Date;
}

export interface PopupStateSnapshot {
  settings: PersistedSettings;
  session: SessionState;
  tabId: number | null;
  media: DetectedMediaItem[];
}

export type InterceptionResult =
  | { intercepted: false; reason: "disabled" | "unsupported_url" | "below_min_size" | "extension_filtered" | "daemon_offline" }
  | { intercepted: true; result: DaemonPostResult };

export type ExtensionMessageResponse =
  | PopupStateSnapshot
  | PersistedSettings
  | { ok: true; downloadId: string }
  | { ok: false; error: string };

const BADGE_BG_COLOR = "#1D4ED8";

export async function handleInstalled(deps: BackgroundDependencies): Promise<void> {
  const existing = await loadSettings(deps.storage);
  await saveSettings(deps.storage, { ...DEFAULT_SETTINGS, ...existing });
  const session = await loadSessionState(deps.storage);
  await saveSessionState(deps.storage, { ...DEFAULT_SESSION_STATE, ...session });
}

export async function handlePingDaemon(deps: BackgroundDependencies): Promise<SessionState> {
  const settings = await loadSettings(deps.storage);
  const session = await loadSessionState(deps.storage);
  const timestamp = (deps.now ? deps.now() : new Date()).toISOString();
  const health = await pingDaemonHealth(deps.fetchFn, settings.daemonPort, HEALTH_TIMEOUT_MS);

  const next: SessionState = {
    ...session,
    daemonReachable: health.ok,
    daemonVersion: health.version,
    lastCheckedAtIso: timestamp,
    lastError: health.ok ? session.lastError : null,
  };
  await saveSessionState(deps.storage, next);
  return next;
}

async function submitToDaemon(
  deps: BackgroundDependencies,
  settings: PersistedSettings,
  input: { url: string; filename?: string; referer?: string }
): Promise<DaemonPostResult> {
  let cookieHeader: string | undefined;
  try {
    const cookies = await deps.cookies.getAll(input.url);
    cookieHeader = formatCookieHeader(cookies);
  } catch {
    cookieHeader = undefined;
  }

  const extraHeaders: Record<string, string> = {};
  if (cookieHeader) {
    extraHeaders["Cookie"] = cookieHeader;
  }
  if (input.referer) {
    extraHeaders["Referer"] = input.referer;
  }
  if (deps.userAgent) {
    extraHeaders["User-Agent"] = deps.userAgent;
  }

  const baseFilename = basenameFromPath(input.filename);
  const payload: CreateDownloadRequest = {
    url: input.url,
    ...(baseFilename ? { filename: baseFilename } : {}),
    ...(cookieHeader ? { cookies: cookieHeader } : {}),
    ...(input.referer ? { referer: input.referer } : {}),
    ...(deps.userAgent ? { user_agent: deps.userAgent } : {}),
    ...(Object.keys(extraHeaders).length > 0 ? { headers: extraHeaders } : {}),
  };

  const result = await postDaemonDownload(
    deps.fetchFn,
    settings.daemonPort,
    settings.authToken,
    payload
  );

  if (result.ok) {
    const createdAtIso = (deps.now ? deps.now() : new Date()).toISOString();
    await recordHandoff(deps.storage, {
      downloadId: result.item.id,
      url: input.url,
      filename: result.item.filename || baseFilename || filenameFromUrl(input.url),
      createdAtIso,
    });
  } else {
    const session = await loadSessionState(deps.storage);
    const errorMessage =
      result.status === 401
        ? "Daemon rejected token (HTTP 401). Paste ~/.config/lindm/auth.token in Options."
        : `Daemon handoff failed: ${result.error}`;
    await saveSessionState(deps.storage, { ...session, lastError: errorMessage });
  }

  return result;
}

export async function handleDownloadCreated(
  deps: BackgroundDependencies,
  item: DownloadCreatedItem
): Promise<InterceptionResult> {
  const settings = await loadSettings(deps.storage);
  if (!settings.enabled) {
    return { intercepted: false, reason: "disabled" };
  }

  const targetUrl = item.finalUrl && isSupportedDownloadUrl(item.finalUrl) ? item.finalUrl : item.url;
  if (!isSupportedDownloadUrl(targetUrl)) {
    return { intercepted: false, reason: "unsupported_url" };
  }

  const knownSize =
    typeof item.fileSize === "number" && item.fileSize >= 0
      ? item.fileSize
      : typeof item.totalBytes === "number" && item.totalBytes >= 0
        ? item.totalBytes
        : -1;
  if (knownSize >= 0 && knownSize < settings.minSizeBytes) {
    return { intercepted: false, reason: "below_min_size" };
  }

  if (!matchesExtensionWhitelist(settings.extensions, item.filename, targetUrl)) {
    return { intercepted: false, reason: "extension_filtered" };
  }

  const session = await handlePingDaemon(deps);
  if (!session.daemonReachable) {
    return { intercepted: false, reason: "daemon_offline" };
  }

  // Cancel before POST so the browser does not run a duplicate transfer alongside LinDM.
  try {
    await deps.downloads.cancel(item.id);
    if (deps.downloads.erase) {
      await deps.downloads.erase(item.id);
    }
  } catch {
    // Download may have already finished or been cancelled by the browser.
  }

  const result = await submitToDaemon(deps, settings, {
    url: targetUrl,
    ...(item.filename ? { filename: item.filename } : {}),
    ...(item.referrer ? { referer: item.referrer } : {}),
  });
  return { intercepted: true, result };
}

export async function handleHeadersReceived(
  deps: BackgroundDependencies,
  details: HeadersReceivedDetails
): Promise<DetectedMediaItem[] | null> {
  if (details.tabId < 0) {
    return null;
  }

  const settings = await loadSettings(deps.storage);
  if (isLoopbackDaemonUrl(details.url, settings.daemonPort)) {
    return null;
  }

  const detected = detectMediaFromResponse(details.url, details.responseHeaders);
  if (!detected) {
    return null;
  }

  const mediaItem: DetectedMediaItem = {
    ...detected,
    detectedAtIso: (deps.now ? deps.now() : new Date()).toISOString(),
  };
  const updated = await addTabMedia(deps.storage, details.tabId, mediaItem);
  await deps.action.setBadge(details.tabId, updated.length);
  return updated;
}

export async function handleTabCleared(deps: BackgroundDependencies, tabId: number): Promise<void> {
  if (tabId < 0) {
    return;
  }
  await clearTabMedia(deps.storage, tabId);
  await deps.action.setBadge(tabId, 0);
}

export async function handleExtensionMessage(
  deps: BackgroundDependencies,
  message: ExtensionMessage
): Promise<ExtensionMessageResponse> {
  switch (message.kind) {
    case "get_popup_state": {
      const [settings, session] = await Promise.all([
        loadSettings(deps.storage),
        handlePingDaemon(deps),
      ]);
      const tabId =
        typeof message.tabId === "number"
          ? message.tabId
          : deps.tabs
            ? await deps.tabs.getActiveTabId()
            : null;
      const media = tabId !== null && tabId >= 0 ? await loadTabMedia(deps.storage, tabId) : [];
      return { settings, session, tabId, media };
    }
    case "set_enabled": {
      const current = await loadSettings(deps.storage);
      const updated = await saveSettings(deps.storage, { ...current, enabled: message.enabled });
      const session = await loadSessionState(deps.storage);
      const tabId = deps.tabs ? await deps.tabs.getActiveTabId() : null;
      const media = tabId !== null && tabId >= 0 ? await loadTabMedia(deps.storage, tabId) : [];
      return { settings: updated, session, tabId, media };
    }
    case "ping_daemon": {
      const [settings, session] = await Promise.all([
        loadSettings(deps.storage),
        handlePingDaemon(deps),
      ]);
      const tabId = deps.tabs ? await deps.tabs.getActiveTabId() : null;
      const media = tabId !== null && tabId >= 0 ? await loadTabMedia(deps.storage, tabId) : [];
      return { settings, session, tabId, media };
    }
    case "download_media": {
      if (!isSupportedDownloadUrl(message.url)) {
        return { ok: false, error: "Unsupported media URL." };
      }
      const settings = await loadSettings(deps.storage);
      const session = await handlePingDaemon(deps);
      if (!session.daemonReachable) {
        return {
          ok: false,
          error: `LinDM daemon offline on 127.0.0.1:${settings.daemonPort}.`,
        };
      }
      const result = await submitToDaemon(deps, settings, {
        url: message.url,
        ...(message.filename ? { filename: message.filename } : {}),
        ...(message.referer ? { referer: message.referer } : {}),
      });
      if (!result.ok) {
        return {
          ok: false,
          error:
            result.status === 401
              ? "Unauthorized: paste ~/.config/lindm/auth.token in Options."
              : result.error,
        };
      }
      return { ok: true, downloadId: result.item.id };
    }
    case "get_settings": {
      return loadSettings(deps.storage);
    }
    case "save_settings": {
      return saveSettings(deps.storage, message.settings);
    }
  }
}

function getExtensionApi(): typeof chrome | undefined {
  const g = globalThis as typeof globalThis & { browser?: typeof chrome; chrome?: typeof chrome };
  return g.browser ?? g.chrome;
}

function getRuntimeDependencies(): BackgroundDependencies {
  const api = getExtensionApi()!;
  return {
    storage: {
      local: api.storage.local,
      session: api.storage.session,
    },
    fetchFn: (input, init) => fetch(input, init),
    cookies: {
      async getAll(url: string): Promise<BrowserCookie[]> {
        if (!api.cookies?.getAll) {
          return [];
        }
        const raw = await api.cookies.getAll({ url });
        return raw.map((c) => ({ name: c.name, value: c.value }));
      },
    },
    downloads: {
      async cancel(downloadId: number): Promise<void> {
        await api.downloads.cancel(downloadId);
      },
      async erase(downloadId: number): Promise<void> {
        await api.downloads.erase({ id: downloadId });
      },
    },
    action: {
      async setBadge(tabId: number, count: number): Promise<void> {
        if (!api.action?.setBadgeText) {
          return;
        }
        const text = count > 0 ? String(count) : "";
        await api.action.setBadgeText({ tabId, text });
        if (count > 0 && api.action.setBadgeBackgroundColor) {
          await api.action.setBadgeBackgroundColor({ tabId, color: BADGE_BG_COLOR });
        }
      },
    },
    tabs: {
      async getActiveTabId(): Promise<number | null> {
        if (!api.tabs?.query) {
          return null;
        }
        const activeTabs = await api.tabs.query({ active: true, currentWindow: true });
        const id = activeTabs[0]?.id;
        return typeof id === "number" ? id : null;
      },
    },
    ...(typeof navigator !== "undefined" && navigator.userAgent
      ? { userAgent: navigator.userAgent }
      : {}),
  };
}

// Register MV3 listeners only inside a browser extension runtime, never during Node tests.
const runtimeApi = getExtensionApi();
if (runtimeApi?.runtime && runtimeApi.storage) {
  runtimeApi.runtime.onInstalled.addListener(() => {
    void handleInstalled(getRuntimeDependencies());
  });

  runtimeApi.downloads?.onCreated.addListener((downloadItem) => {
    const item: DownloadCreatedItem = {
      id: downloadItem.id,
      url: downloadItem.url,
      ...(downloadItem.finalUrl !== undefined ? { finalUrl: downloadItem.finalUrl } : {}),
      ...(downloadItem.filename !== undefined ? { filename: downloadItem.filename } : {}),
      ...(downloadItem.referrer !== undefined ? { referrer: downloadItem.referrer } : {}),
      ...(downloadItem.fileSize !== undefined ? { fileSize: downloadItem.fileSize } : {}),
      ...(downloadItem.totalBytes !== undefined ? { totalBytes: downloadItem.totalBytes } : {}),
    };
    void handleDownloadCreated(getRuntimeDependencies(), item);
  });

  runtimeApi.webRequest?.onHeadersReceived.addListener(
    (details) => {
      const payload: HeadersReceivedDetails = {
        url: details.url,
        tabId: details.tabId,
        ...(details.responseHeaders !== undefined
          ? {
              responseHeaders: details.responseHeaders.map((h) => ({
                name: h.name,
                ...(h.value !== undefined ? { value: h.value } : {}),
              })),
            }
          : {}),
      };
      void handleHeadersReceived(getRuntimeDependencies(), payload);
    },
    { urls: ["<all_urls>"] },
    ["responseHeaders"]
  );

  runtimeApi.tabs?.onRemoved.addListener((tabId) => {
    void handleTabCleared(getRuntimeDependencies(), tabId);
  });

  runtimeApi.tabs?.onUpdated.addListener((tabId, changeInfo) => {
    if (changeInfo.status === "loading" && changeInfo.url) {
      void handleTabCleared(getRuntimeDependencies(), tabId);
    }
  });

  runtimeApi.runtime.onMessage.addListener((rawMessage, _sender, sendResponse) => {
    if (typeof rawMessage !== "object" || rawMessage === null || !("kind" in rawMessage)) {
      return false;
    }

    void handleExtensionMessage(getRuntimeDependencies(), rawMessage as ExtensionMessage).then(
      (response) => sendResponse(response)
    );
    return true;
  });
}
