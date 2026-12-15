import {
  basenameFromPath,
  BrowserCookie,
  cleanBrowserDuplicateFilename,
  controlDaemonDownload,
  CreateDownloadRequest,
  DaemonPostResult,
  detectDownloadFromHeaders,
  detectMediaFromResponse,
  DownloadItemResponse,
  ExtensionMessage,
  fetchDaemonDownloads,
  FetchLike,
  filenameFromUrl,
  formatCookieHeader,
  getExtensionApi,
  HEALTH_TIMEOUT_MS,
  HttpHeader,
  isLoopbackDaemonUrl,
  isLoopbackUrl,
  isRestrictedMediaUrl,
  isSupportedDownloadUrl,
  matchesExtensionWhitelist,
  pingDaemonHealth,
  pollDaemonPairingStatus,
  postDaemonDownload,
  requestDaemonPairing,
  requestNativeToken,
  SendNativeMessageLike,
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
  incognito?: boolean;
  cookieStoreId?: string;
}

export interface HeadersReceivedDetails {
  url: string;
  tabId: number;
  responseHeaders?: HttpHeader[];
}

export interface BlockingHeadersReceivedDetails extends HeadersReceivedDetails {
  method: string;
  statusCode: number;
  type?: string;
  originUrl?: string;
  documentUrl?: string;
  cookieStoreId?: string;
  incognito?: boolean;
}

export interface BlockingResponse {
  cancel?: boolean;
}

export interface CookieStoreInfo {
  id: string;
  tabIds: number[];
  incognito?: boolean;
}

export interface ExtensionCookie extends BrowserCookie {
  sameSite?: string;
}

export interface BackgroundDependencies {
  storage: ExtensionStorageBackend;
  fetchFn: FetchLike;
  cookies: {
    getAll(url: string, storeId?: string): Promise<ExtensionCookie[]>;
    getAllCookieStores?(): Promise<CookieStoreInfo[]>;
  };
  downloads: {
    pause(downloadId: number): Promise<void>;
    resume(downloadId: number): Promise<void>;
    cancel(downloadId: number): Promise<void>;
    removeFile?(downloadId: number): Promise<void>;
    erase?(downloadId: number): Promise<void>;
  };
  action: {
    setBadge(tabId: number, count: number): Promise<void>;
  };
  tabs?: {
    getActiveTabId(): Promise<number | null>;
    get?(tabId: number): Promise<{ url?: string } | null>;
    remove?(tabId: number): Promise<void>;
  };
  alarms?: {
    create(name: string, delayInMinutes: number): Promise<void> | void;
    clear(name: string): Promise<void> | void;
  };
  userAgent?: string;
  now?: () => Date;
  sendNativeMessage?: SendNativeMessageLike;
}

export interface PopupStateSnapshot {
  settings: PersistedSettings;
  session: SessionState;
  tabId: number | null;
  media: DetectedMediaItem[];
  downloads: DownloadItemResponse[];
  authValid: boolean;
}

export interface ContextMenuClickInfo {
  menuItemId: string | number;
  linkUrl?: string;
  srcUrl?: string;
  pageUrl?: string;
  frameUrl?: string;
  tabId?: number;
  cookieStoreId?: string;
  incognito?: boolean;
}

export type PairingPollOutcome =
  | { ok: true; status: "pending"; code: string; requestId: string }
  | { ok: true; status: "approved" | "denied" | "expired" }
  | { ok: false; error: string };

export type InterceptionResult =
  | {
      intercepted: false;
      reason:
        | "disabled"
        | "unpaired"
        | "unsupported_url"
        | "below_min_size"
        | "extension_filtered"
        | "daemon_offline"
        | "recently_intercepted";
    }
  | { intercepted: true; result: DaemonPostResult };

export type ExtensionMessageResponse =
  | PopupStateSnapshot
  | PersistedSettings
  | PairingPollOutcome
  | { ok: true; downloadId: string }
  | { ok: true; item: DownloadItemResponse }
  | { ok: false; error: string };

export const CONTEXT_MENU_ID = "lindm-download-target";
export const PAIRING_POLL_ALARM = "lindm-pairing-poll";
const BADGE_BG_COLOR = "#1D4ED8";
const PAIRING_TTL_MS = 120_000;
const PAIRING_POLL_INTERVAL_MS = 1_000;
const PAIRING_ALARM_DELAY_MINUTES = 0.5;
const MAX_POPUP_DOWNLOADS = 5;
const RECENT_INTERCEPT_TTL_MS = 5_000;
const ALL_URLS_PERMISSION = { origins: ["<all_urls>"] };

let activePairingPollTimer: ReturnType<typeof setTimeout> | null = null;
let inFlightPairingPoll: Promise<PairingPollOutcome> | null = null;
const recentlyInterceptedUrls = new Map<string, number>();
const navigatedTabs = new Set<number>();

function pruneRecentlyInterceptedUrls(nowMs: number): void {
  for (const [url, expiresAt] of recentlyInterceptedUrls) {
    if (expiresAt <= nowMs) {
      recentlyInterceptedUrls.delete(url);
    }
  }
}

export function markUrlRecentlyIntercepted(url: string, nowMs: number = Date.now()): void {
  pruneRecentlyInterceptedUrls(nowMs);
  recentlyInterceptedUrls.set(url, nowMs + RECENT_INTERCEPT_TTL_MS);
}

export function isUrlRecentlyIntercepted(url: string, nowMs: number = Date.now()): boolean {
  pruneRecentlyInterceptedUrls(nowMs);
  const expiresAt = recentlyInterceptedUrls.get(url);
  return expiresAt !== undefined && expiresAt > nowMs;
}

export function clearInterceptTracking(): void {
  recentlyInterceptedUrls.clear();
  navigatedTabs.clear();
}

export function markTabNavigated(tabId: number): void {
  if (tabId >= 0) {
    navigatedTabs.add(tabId);
  }
}

export function clearTabNavigated(tabId: number): void {
  navigatedTabs.delete(tabId);
}

export async function handleInstalled(deps: BackgroundDependencies): Promise<void> {
  const existing = await loadSettings(deps.storage);
  await saveSettings(deps.storage, { ...DEFAULT_SETTINGS, ...existing });
  const session = await loadSessionState(deps.storage);
  await saveSessionState(deps.storage, { ...DEFAULT_SESSION_STATE, ...session });
  await bootstrapNativeTokenIfUnpaired(deps);
}

export async function tryNativeTokenBootstrap(deps: BackgroundDependencies): Promise<boolean> {
  if (!deps.sendNativeMessage) {
    return false;
  }
  const token = await requestNativeToken(deps.sendNativeMessage);
  if (!token) {
    return false;
  }
  const [settings, session] = await Promise.all([
    loadSettings(deps.storage),
    loadSessionState(deps.storage),
  ]);
  await saveSettings(deps.storage, { ...settings, authToken: token });
  if (session.lastError !== null || session.pendingPairing !== null) {
    await saveSessionState(deps.storage, {
      ...session,
      lastError: null,
      pendingPairing: null,
    });
    await deps.alarms?.clear(PAIRING_POLL_ALARM);
  }
  return true;
}

export async function bootstrapNativeTokenIfUnpaired(deps: BackgroundDependencies): Promise<boolean> {
  const settings = await loadSettings(deps.storage);
  return settings.authToken.length === 0 && tryNativeTokenBootstrap(deps);
}

async function refreshTokenAfterUnauthorized(
  deps: BackgroundDependencies,
  rejectedToken: string
): Promise<string | null> {
  const [settings, session] = await Promise.all([
    loadSettings(deps.storage),
    loadSessionState(deps.storage),
  ]);
  if (deps.sendNativeMessage) {
    const fresh = await requestNativeToken(deps.sendNativeMessage);
    if (fresh && fresh !== rejectedToken) {
      await saveSettings(deps.storage, { ...settings, authToken: fresh });
      if (session.lastError !== null || session.pendingPairing !== null) {
        await saveSessionState(deps.storage, {
          ...session,
          lastError: null,
          pendingPairing: null,
        });
        await deps.alarms?.clear(PAIRING_POLL_ALARM);
      }
      return fresh;
    }
  }
  if (settings.authToken === rejectedToken && settings.authToken.length > 0) {
    await saveSettings(deps.storage, { ...settings, authToken: "" });
  }
  return null;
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

async function resolveCookieStore(
  deps: BackgroundDependencies,
  hint: { cookieStoreId?: string; tabId?: number; incognito?: boolean }
): Promise<{ skip: boolean; storeId?: string }> {
  if (hint.cookieStoreId && hint.cookieStoreId.length > 0) {
    return { skip: false, storeId: hint.cookieStoreId };
  }

  if (hint.tabId === undefined && hint.incognito === undefined) {
    return { skip: false };
  }

  let stores: CookieStoreInfo[] = [];
  if (deps.cookies.getAllCookieStores) {
    try {
      stores = await deps.cookies.getAllCookieStores();
    } catch {
      stores = [];
    }
  }

  if (hint.tabId !== undefined) {
    const byTab = stores.find((store) => store.tabIds.includes(hint.tabId!));
    if (byTab) {
      return { skip: false, storeId: byTab.id };
    }
  }

  if (hint.incognito === true) {
    const privateStore = stores.find(
      (store) =>
        store.incognito === true ||
        store.id === "firefox-private" ||
        (store.incognito === undefined &&
          store.id !== "0" &&
          store.id !== "firefox-default" &&
          !store.id.startsWith("firefox-container-"))
    );

    return privateStore ? { skip: false, storeId: privateStore.id } : { skip: true };
  }

  if (hint.incognito === false) {
    const regularStore =
      stores.find((store) => store.id === "0" || store.id === "firefox-default") ??
      stores.find((store) => store.incognito === false);
    return regularStore ? { skip: false, storeId: regularStore.id } : { skip: false };
  }

  return { skip: false };
}

const TWO_LABEL_PUBLIC_SUFFIXES = new Set([
  "co.uk", "org.uk", "ac.uk", "gov.uk", "com.au", "net.au", "org.au", "co.jp", "ne.jp", "or.jp",
  "com.br", "co.nz", "co.za", "co.in", "com.cn", "com.sg", "com.tw", "com.hk", "com.mx", "co.kr",
]);

function registrableSite(host: string): string {
  const labels = host.split(".").filter(Boolean);
  if (labels.length <= 2) return labels.join(".");
  const lastTwo = labels.slice(-2).join(".");
  return TWO_LABEL_PUBLIC_SUFFIXES.has(lastTwo) ? labels.slice(-3).join(".") : lastTwo;
}

function isSameSite(referer: string | undefined, targetUrl: string): boolean {
  if (!referer) return false;
  try {
    const [refUrl, tgtUrl] = [new URL(referer), new URL(targetUrl)];
    if (refUrl.protocol !== tgtUrl.protocol || (refUrl.protocol !== "http:" && refUrl.protocol !== "https:")) {
      return false;
    }
    const [refHost, tgtHost] = [refUrl, tgtUrl].map((u) => u.hostname.toLowerCase().replace(/\.$/, "")) as [string, string];
    if (refHost === tgtHost) return true;
    if (/^\d+\.\d+\.\d+\.\d+$/.test(refHost) || /^\d+\.\d+\.\d+\.\d+$/.test(tgtHost) || refHost.includes(":") || tgtHost.includes(":")) {
      return false;
    }
    return registrableSite(refHost) === registrableSite(tgtHost);
  } catch {
    return false;
  }
}

function filterCookiesForRequest(cookies: readonly ExtensionCookie[], referer: string | undefined, targetUrl: string): ExtensionCookie[] {
  return isSameSite(referer, targetUrl) ? [...cookies] : cookies.filter((c) => c.sameSite?.toLowerCase() !== "strict");
}

async function submitToDaemon(
  deps: BackgroundDependencies,
  settings: PersistedSettings,
  input: {
    url: string;
    filename?: string;
    referer?: string;
    cookieStoreId?: string;
    tabId?: number;
    incognito?: boolean;
  }
): Promise<DaemonPostResult> {
  let cookieHeader: string | undefined;
  try {
    const store = await resolveCookieStore(deps, {
      ...(input.cookieStoreId !== undefined ? { cookieStoreId: input.cookieStoreId } : {}),
      ...(input.tabId !== undefined ? { tabId: input.tabId } : {}),
      ...(input.incognito !== undefined ? { incognito: input.incognito } : {}),
    });
    if (!store.skip) {
      const cookies = await deps.cookies.getAll(input.url, store.storeId);
      const filtered = filterCookiesForRequest(cookies, input.referer, input.url);
      cookieHeader = formatCookieHeader(filtered);
    }
  } catch {
    cookieHeader = undefined;
  }

  const baseFilename = basenameFromPath(input.filename);
  const payload: CreateDownloadRequest = {
    url: input.url,
    ...(baseFilename ? { filename: baseFilename } : {}),
    ...(cookieHeader ? { cookies: cookieHeader } : {}),
    ...(input.referer ? { referer: input.referer } : {}),
    ...(deps.userAgent ? { user_agent: deps.userAgent } : {}),
  };

  let result = await postDaemonDownload(
    deps.fetchFn,
    settings.daemonPort,
    settings.authToken,
    payload
  );

  if (!result.ok && result.status === 401) {
    const refreshed = await refreshTokenAfterUnauthorized(deps, settings.authToken);
    if (refreshed) {
      result = await postDaemonDownload(deps.fetchFn, settings.daemonPort, refreshed, payload);
    }
  }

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
        ? "LinDM rejected the connection token. Click Connect to LinDM in the popup."
        : `Could not send download: ${result.error}`;
    await saveSessionState(deps.storage, { ...session, lastError: errorMessage });
  }

  return result;
}

export async function handleContextMenuClick(
  deps: BackgroundDependencies,
  info: ContextMenuClickInfo
): Promise<DaemonPostResult | null> {
  if (info.menuItemId !== CONTEXT_MENU_ID) {
    return null;
  }
  const targetUrl = info.linkUrl ?? info.srcUrl;
  if (!targetUrl || !isSupportedDownloadUrl(targetUrl) || isRestrictedMediaUrl(targetUrl)) {
    return null;
  }

  const settings = await loadSettings(deps.storage);
  if (settings.authToken.trim().length === 0) {
    const session = await loadSessionState(deps.storage);
    await saveSessionState(deps.storage, {
      ...session,
      lastError: "Not connected to LinDM. Click Connect to LinDM in the popup.",
    });
    return { ok: false, status: 401, error: "Not connected to LinDM." };
  }
  const session = await handlePingDaemon(deps);
  if (!session.daemonReachable) {
    await saveSessionState(deps.storage, {
      ...session,
      lastError: `LinDM is not running on port ${settings.daemonPort}.`,
    });
    return { ok: false, status: 0, error: "LinDM is not running." };
  }

  const referer = info.pageUrl ?? info.frameUrl;
  return submitToDaemon(deps, settings, {
    url: targetUrl,
    ...(referer ? { referer } : {}),
    ...(info.cookieStoreId ? { cookieStoreId: info.cookieStoreId } : {}),
    ...(info.tabId !== undefined ? { tabId: info.tabId } : {}),
    ...(info.incognito !== undefined ? { incognito: info.incognito } : {}),
  });
}

function defaultClientName(): string {
  return typeof __LINDM_TARGET__ !== "undefined" && __LINDM_TARGET__ === "firefox"
    ? "Firefox Extension"
    : "Chrome Extension";
}

export async function handleStartPairing(deps: BackgroundDependencies): Promise<PairingPollOutcome> {
  if (await tryNativeTokenBootstrap(deps)) {
    return { ok: true, status: "approved" };
  }
  const settings = await loadSettings(deps.storage);
  const session = await handlePingDaemon(deps);
  if (!session.daemonReachable) {
    return { ok: false, error: `LinDM is not running on port ${settings.daemonPort}.` };
  }

  const res = await requestDaemonPairing(deps.fetchFn, settings.daemonPort, defaultClientName());
  if (!res.ok) {
    return { ok: false, error: res.error };
  }

  const nowMs = (deps.now ? deps.now() : new Date()).getTime();
  await saveSessionState(deps.storage, {
    ...session,
    lastError: null,
    pendingPairing: {
      requestId: res.request_id,
      code: res.code,
      expiresAtMs: nowMs + PAIRING_TTL_MS,
    },
  });
  await deps.alarms?.create(PAIRING_POLL_ALARM, PAIRING_ALARM_DELAY_MINUTES);

  return { ok: true, status: "pending", code: res.code, requestId: res.request_id };
}

async function runPollPairing(deps: BackgroundDependencies): Promise<PairingPollOutcome> {
  const [settings, session] = await Promise.all([
    loadSettings(deps.storage),
    loadSessionState(deps.storage),
  ]);
  const pending = session.pendingPairing;
  if (!pending) {
    await deps.alarms?.clear(PAIRING_POLL_ALARM);
    if (settings.authToken.trim().length > 0) {
      return { ok: true, status: "approved" };
    }
    return { ok: true, status: "expired" };
  }

  const nowMs = (deps.now ? deps.now() : new Date()).getTime();
  if (nowMs >= pending.expiresAtMs) {
    await saveSessionState(deps.storage, { ...session, pendingPairing: null });
    await deps.alarms?.clear(PAIRING_POLL_ALARM);
    return { ok: true, status: "expired" };
  }

  const res = await pollDaemonPairingStatus(deps.fetchFn, settings.daemonPort, pending.requestId);
  if (!res.ok) {
    if (res.status === 404) {
      await saveSessionState(deps.storage, { ...session, pendingPairing: null });
      await deps.alarms?.clear(PAIRING_POLL_ALARM);
    } else {
      await deps.alarms?.create(PAIRING_POLL_ALARM, PAIRING_ALARM_DELAY_MINUTES);
    }
    return { ok: false, error: res.error };
  }

  if (res.status === "approved") {
    await saveSettings(deps.storage, { ...settings, authToken: res.token });
    await saveSessionState(deps.storage, {
      ...session,
      lastError: null,
      pendingPairing: null,
    });
    await deps.alarms?.clear(PAIRING_POLL_ALARM);
    return { ok: true, status: "approved" };
  }

  if (res.status === "denied" || res.status === "expired") {
    await saveSessionState(deps.storage, { ...session, pendingPairing: null });
    await deps.alarms?.clear(PAIRING_POLL_ALARM);
    return { ok: true, status: res.status };
  }

  await deps.alarms?.create(PAIRING_POLL_ALARM, PAIRING_ALARM_DELAY_MINUTES);
  return { ok: true, status: "pending", code: pending.code, requestId: pending.requestId };
}

export function handlePollPairing(deps: BackgroundDependencies): Promise<PairingPollOutcome> {
  if (inFlightPairingPoll !== null) {
    return inFlightPairingPoll;
  }
  const promise = runPollPairing(deps).finally(() => {
    if (inFlightPairingPoll === promise) {
      inFlightPairingPoll = null;
    }
  });
  inFlightPairingPoll = promise;
  return promise;
}

export async function resumePendingPairingIfPresent(
  deps: BackgroundDependencies
): Promise<PairingPollOutcome | null> {
  const session = await loadSessionState(deps.storage);
  if (!session.pendingPairing) {
    return null;
  }
  return handlePollPairing(deps);
}

function selectActiveDownloads(items: readonly DownloadItemResponse[]): DownloadItemResponse[] {
  const rank = (status: string): number =>
    status === "downloading" ? 0 : status === "queued" ? 1 : 2;
  const active = items.filter(
    (item) => item.status === "downloading" || item.status === "queued" || item.status === "paused"
  );
  active.sort((a, b) => rank(a.status) - rank(b.status));
  return active.slice(0, MAX_POPUP_DOWNLOADS);
}

async function buildPopupSnapshot(
  deps: BackgroundDependencies,
  settings: PersistedSettings,
  session: SessionState,
  requestedTabId?: number
): Promise<PopupStateSnapshot> {
  const tabId =
    typeof requestedTabId === "number"
      ? requestedTabId
      : deps.tabs
        ? await deps.tabs.getActiveTabId()
        : null;
  const media = tabId !== null && tabId >= 0 ? await loadTabMedia(deps.storage, tabId) : [];

  let downloads: DownloadItemResponse[] = [];
  let effectiveSettings = settings;
  let authValid = effectiveSettings.authToken.length > 0;

  if (session.daemonReachable && effectiveSettings.authToken.length > 0) {
    let listRes = await fetchDaemonDownloads(
      deps.fetchFn,
      effectiveSettings.daemonPort,
      effectiveSettings.authToken
    );
    if (!listRes.ok && listRes.status === 401) {
      const refreshed = await refreshTokenAfterUnauthorized(deps, effectiveSettings.authToken);
      if (refreshed) {
        effectiveSettings = { ...effectiveSettings, authToken: refreshed };
        listRes = await fetchDaemonDownloads(deps.fetchFn, effectiveSettings.daemonPort, refreshed);
      } else {
        effectiveSettings = { ...effectiveSettings, authToken: "" };
      }
    }
    if (listRes.ok) {
      downloads = selectActiveDownloads(listRes.items);
      authValid = true;
    } else if (listRes.status === 401) {
      authValid = false;
    }
  }

  const nowMs = (deps.now ? deps.now() : new Date()).getTime();
  let effectiveSession = session;
  if (session.pendingPairing && nowMs >= session.pendingPairing.expiresAtMs) {
    effectiveSession = { ...session, pendingPairing: null };
    await saveSessionState(deps.storage, effectiveSession);
  }

  return {
    settings: effectiveSettings,
    session: effectiveSession,
    tabId,
    media,
    downloads,
    authValid,
  };
}

async function cancelAndCleanupDownload(
  downloads: BackgroundDependencies["downloads"],
  downloadId: number
): Promise<void> {
  try {
    await downloads.cancel(downloadId);
  } catch {

  }
  if (downloads.removeFile) {
    try {
      await downloads.removeFile(downloadId);
    } catch {

    }
  }
  if (downloads.erase) {
    try {
      await downloads.erase(downloadId);
    } catch {

    }
  }
}

export async function handleDownloadCreated(
  deps: BackgroundDependencies,
  item: DownloadCreatedItem
): Promise<InterceptionResult> {
  const settings = await loadSettings(deps.storage);
  if (!settings.enabled) {
    return { intercepted: false, reason: "disabled" };
  }
  if (settings.authToken.trim().length === 0) {
    return { intercepted: false, reason: "unpaired" };
  }

  const targetUrl = item.finalUrl && isSupportedDownloadUrl(item.finalUrl) ? item.finalUrl : item.url;
  if (!isSupportedDownloadUrl(targetUrl) || isRestrictedMediaUrl(targetUrl)) {
    return { intercepted: false, reason: "unsupported_url" };
  }

  const nowMs = (deps.now ? deps.now() : new Date()).getTime();
  if (isUrlRecentlyIntercepted(targetUrl, nowMs) || isUrlRecentlyIntercepted(item.url, nowMs)) {
    await cancelAndCleanupDownload(deps.downloads, item.id);
    return { intercepted: false, reason: "recently_intercepted" };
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

  const cleanFilename = cleanBrowserDuplicateFilename(item.filename, targetUrl);
  if (!matchesExtensionWhitelist(settings.extensions, cleanFilename ?? item.filename, targetUrl)) {
    return { intercepted: false, reason: "extension_filtered" };
  }

  const session = await handlePingDaemon(deps);
  if (!session.daemonReachable) {
    return { intercepted: false, reason: "daemon_offline" };
  }

  try {
    await deps.downloads.pause(item.id);
  } catch {

  }

  const result = await submitToDaemon(deps, settings, {
    url: targetUrl,
    ...(cleanFilename ? { filename: cleanFilename } : {}),
    ...(item.referrer ? { referer: item.referrer } : {}),
    ...(item.cookieStoreId ? { cookieStoreId: item.cookieStoreId } : {}),
    ...(item.incognito !== undefined ? { incognito: item.incognito } : {}),
  });

  if (result.ok) {
    await cancelAndCleanupDownload(deps.downloads, item.id);
  } else {
    try {
      await deps.downloads.resume(item.id);
    } catch {

    }
  }

  return { intercepted: true, result };
}

export async function handleBlockingHeadersReceived(
  deps: BackgroundDependencies,
  details: BlockingHeadersReceivedDetails
): Promise<BlockingResponse> {
  if (details.method.toUpperCase() !== "GET" || details.statusCode !== 200) {
    return {};
  }
  if (
    !isSupportedDownloadUrl(details.url) ||
    isLoopbackUrl(details.url) ||
    isRestrictedMediaUrl(details.url)
  ) {
    return {};
  }

  const settings = await loadSettings(deps.storage);
  if (!settings.enabled || settings.authToken.trim().length === 0) {
    return {};
  }

  const detected = detectDownloadFromHeaders(
    details.url,
    details.responseHeaders,
    settings.extensions
  );
  if (!detected) {
    return {};
  }

  if (detected.sizeBytes !== null && detected.sizeBytes < settings.minSizeBytes) {
    return {};
  }

  const session = await handlePingDaemon(deps);
  if (!session.daemonReachable) {
    return {};
  }

  const referer = details.originUrl ?? details.documentUrl;
  const result = await submitToDaemon(deps, settings, {
    url: details.url,
    filename: detected.filename,
    ...(referer ? { referer } : {}),
    ...(details.cookieStoreId ? { cookieStoreId: details.cookieStoreId } : {}),
    ...(details.tabId >= 0 ? { tabId: details.tabId } : {}),
    ...(details.incognito !== undefined ? { incognito: details.incognito } : {}),
  });
  if (!result.ok) {
    return {};
  }

  const nowMs = (deps.now ? deps.now() : new Date()).getTime();
  markUrlRecentlyIntercepted(details.url, nowMs);

  if (
    details.tabId >= 0 &&
    (details.type === undefined || details.type === "main_frame") &&
    !navigatedTabs.has(details.tabId) &&
    deps.tabs?.get &&
    deps.tabs?.remove
  ) {
    try {
      const tab = await deps.tabs.get(details.tabId);
      if (tab && (!tab.url || tab.url === "about:blank" || tab.url === details.url)) {
        await deps.tabs.remove(details.tabId);
      }
    } catch {

    }
  }

  return { cancel: true };
}

export async function handleHeadersReceived(
  deps: BackgroundDependencies,
  details: HeadersReceivedDetails
): Promise<DetectedMediaItem[] | null> {
  if (details.tabId < 0 || isRestrictedMediaUrl(details.url)) {
    return null;
  }

  const detected = detectMediaFromResponse(details.url, details.responseHeaders);
  if (!detected) {
    return null;
  }

  const settings = await loadSettings(deps.storage);
  if (isLoopbackDaemonUrl(details.url, settings.daemonPort)) {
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
      return buildPopupSnapshot(deps, settings, session, message.tabId);
    }
    case "set_enabled": {
      const current = await loadSettings(deps.storage);
      const updated = await saveSettings(deps.storage, { ...current, enabled: message.enabled }, true);
      const session = await loadSessionState(deps.storage);
      return buildPopupSnapshot(deps, updated, session);
    }
    case "ping_daemon": {
      const [settings, session] = await Promise.all([
        loadSettings(deps.storage),
        handlePingDaemon(deps),
      ]);
      return buildPopupSnapshot(deps, settings, session);
    }
    case "start_pairing": {
      return handleStartPairing(deps);
    }
    case "poll_pairing": {
      return handlePollPairing(deps);
    }
    case "control_download": {
      const settings = await loadSettings(deps.storage);
      let res = await controlDaemonDownload(
        deps.fetchFn,
        settings.daemonPort,
        settings.authToken,
        message.id,
        message.action
      );
      if (!res.ok && res.status === 401) {
        const refreshed = await refreshTokenAfterUnauthorized(deps, settings.authToken);
        if (refreshed) {
          res = await controlDaemonDownload(
            deps.fetchFn,
            settings.daemonPort,
            refreshed,
            message.id,
            message.action
          );
        }
      }
      if (!res.ok) {
        return { ok: false, error: res.error };
      }
      return { ok: true, item: res.item };
    }
    case "download_media": {
      if (!isSupportedDownloadUrl(message.url) || isRestrictedMediaUrl(message.url)) {
        return { ok: false, error: "Unsupported media URL." };
      }
      const settings = await loadSettings(deps.storage);
      const session = await handlePingDaemon(deps);
      if (!session.daemonReachable) {
        return {
          ok: false,
          error: `LinDM is not running on port ${settings.daemonPort}.`,
        };
      }
      const resolvedTabId =
        message.tabId !== undefined
          ? message.tabId
          : deps.tabs
            ? (await deps.tabs.getActiveTabId()) ?? undefined
            : undefined;
      const result = await submitToDaemon(deps, settings, {
        url: message.url,
        ...(message.filename ? { filename: message.filename } : {}),
        ...(message.referer ? { referer: message.referer } : {}),
        ...(message.cookieStoreId ? { cookieStoreId: message.cookieStoreId } : {}),
        ...(resolvedTabId !== undefined ? { tabId: resolvedTabId } : {}),
        ...(message.incognito !== undefined ? { incognito: message.incognito } : {}),
      });
      if (!result.ok) {
        return {
          ok: false,
          error:
            result.status === 401
              ? "Not connected: click Connect to LinDM in the popup."
              : result.error,
        };
      }
      return { ok: true, downloadId: result.item.id };
    }
    case "get_settings": {
      return loadSettings(deps.storage);
    }
    case "save_settings": {
      return saveSettings(deps.storage, message.settings, true);
    }
  }
}

let cachedRuntimeDeps: BackgroundDependencies | null = null;

function getRuntimeDependencies(): BackgroundDependencies {
  if (cachedRuntimeDeps) {
    return cachedRuntimeDeps;
  }
  const api = getExtensionApi()!;
  cachedRuntimeDeps = {
    storage: {
      local: api.storage.local,
      session: api.storage.session,
    },
    fetchFn: (input, init) => fetch(input, init),
    cookies: {
      async getAll(url: string, storeId?: string): Promise<ExtensionCookie[]> {
        if (!api.cookies?.getAll) {
          return [];
        }
        const details: chrome.cookies.GetAllDetails =
          storeId !== undefined ? { url, storeId } : { url };
        const raw = await api.cookies.getAll(details);
        return raw.map((c) => ({
          name: c.name,
          value: c.value,
          ...(typeof c.sameSite === "string" ? { sameSite: c.sameSite } : {}),
        }));
      },
      async getAllCookieStores(): Promise<CookieStoreInfo[]> {
        if (!api.cookies?.getAllCookieStores) {
          return [];
        }
        const stores = await api.cookies.getAllCookieStores();
        return stores.map((store) => {
          const maybeIncognito = (store as { incognito?: unknown }).incognito;
          return {
            id: store.id,
            tabIds: Array.isArray(store.tabIds) ? store.tabIds : [],
            ...(typeof maybeIncognito === "boolean" ? { incognito: maybeIncognito } : {}),
          };
        });
      },
    },
    downloads: {
      async pause(downloadId: number): Promise<void> {
        await api.downloads.pause(downloadId);
      },
      async resume(downloadId: number): Promise<void> {
        await api.downloads.resume(downloadId);
      },
      async cancel(downloadId: number): Promise<void> {
        await api.downloads.cancel(downloadId);
      },
      async removeFile(downloadId: number): Promise<void> {
        if (typeof api.downloads.removeFile === "function") {
          await api.downloads.removeFile(downloadId);
        }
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
      async get(tabId: number): Promise<{ url?: string } | null> {
        if (!api.tabs?.get) {
          return null;
        }
        const tab = await api.tabs.get(tabId);
        return typeof tab?.url === "string" ? { url: tab.url } : {};
      },
      async remove(tabId: number): Promise<void> {
        if (!api.tabs?.remove) {
          return;
        }
        await api.tabs.remove(tabId);
      },
    },
    alarms: {
      async create(name: string, delayInMinutes: number): Promise<void> {
        if (!api.alarms?.create) {
          return;
        }
        await Promise.resolve(api.alarms.create(name, { delayInMinutes })).catch(() => undefined);
      },
      async clear(name: string): Promise<void> {
        if (!api.alarms?.clear) {
          return;
        }
        await Promise.resolve(api.alarms.clear(name)).catch(() => undefined);
      },
    },
    ...(typeof navigator !== "undefined" && navigator.userAgent
      ? { userAgent: navigator.userAgent }
      : {}),
    ...(typeof api.runtime?.sendNativeMessage === "function"
      ? {
          sendNativeMessage: (application: string, message: object) =>
            api.runtime.sendNativeMessage(application, message),
        }
      : {}),
  };
  return cachedRuntimeDeps;
}

function registerContextMenu(api: typeof chrome): void {
  if (!api.contextMenus?.create) {
    return;
  }
  const createItem = (): void => {
    try {
      api.contextMenus.create(
        {
          id: CONTEXT_MENU_ID,
          title: "Download with LinDM",
          contexts: ["link", "video", "audio", "image"],
        },
        () => {

          void api.runtime?.lastError;
        }
      );
    } catch {

    }
  };

  if (api.contextMenus.removeAll) {
    try {
      void Promise.resolve(api.contextMenus.removeAll())
        .catch(() => undefined)
        .finally(createItem);
    } catch {
      createItem();
    }
  } else {
    createItem();
  }
}

export function handleRuntimeMessage(
  deps: BackgroundDependencies,
  rawMessage: unknown,
  sendResponse: (response: ExtensionMessageResponse) => void,
  onPairingStarted?: () => void
): boolean {
  if (typeof rawMessage !== "object" || rawMessage === null || !("kind" in rawMessage)) {
    return false;
  }

  void handleExtensionMessage(deps, rawMessage as ExtensionMessage)
    .then((response) => {
      if (
        (rawMessage as ExtensionMessage).kind === "start_pairing" &&
        "ok" in response &&
        response.ok &&
        "status" in response &&
        response.status === "pending"
      ) {
        onPairingStarted?.();
      }
      sendResponse(response);
    })
    .catch((err: unknown) => {
      sendResponse({ ok: false, error: err instanceof Error ? err.message : "Internal error" });
    });
  return true;
}

function scheduleBackgroundPairingPoll(): void {
  if (activePairingPollTimer !== null) {
    clearTimeout(activePairingPollTimer);
    activePairingPollTimer = null;
  }
  activePairingPollTimer = setTimeout(() => {
    activePairingPollTimer = null;
    void handlePollPairing(getRuntimeDependencies())
      .then((outcome) => {
        if (outcome.ok && outcome.status === "pending") {
          scheduleBackgroundPairingPoll();
        }
      })
      .catch(() => {});
  }, PAIRING_POLL_INTERVAL_MS);
}

function resumeBackgroundPairingPoll(): void {
  void resumePendingPairingIfPresent(getRuntimeDependencies())
    .then((outcome) => {
      if (outcome && outcome.ok && outcome.status === "pending") {
        scheduleBackgroundPairingPoll();
      }
    })
    .catch(() => {});
}

export interface RuntimeMessageSender {
  id?: string | undefined;
  tab?: unknown;
  url?: string | undefined;
}

export function isTrustedExtensionSender(
  sender: RuntimeMessageSender | undefined,
  extensionId: string | undefined,
  extensionBaseUrl: string | undefined
): boolean {
  if (!extensionId || sender?.id !== extensionId) {
    return false;
  }
  if (sender.tab !== undefined || sender.url !== undefined) {
    if (
      !extensionBaseUrl ||
      typeof sender.url !== "string" ||
      !sender.url.startsWith(extensionBaseUrl)
    ) {
      return false;
    }
  }
  return true;
}

const runtimeApi = getExtensionApi();
if (runtimeApi?.runtime && runtimeApi.storage) {
  runtimeApi.runtime.onInstalled.addListener(() => {
    registerContextMenu(runtimeApi);
    void handleInstalled(getRuntimeDependencies()).catch(() => {});
  });

  runtimeApi.runtime.onStartup?.addListener(() => {
    registerContextMenu(runtimeApi);
    resumeBackgroundPairingPoll();
    void bootstrapNativeTokenIfUnpaired(getRuntimeDependencies()).catch(() => {});
  });

  runtimeApi.alarms?.onAlarm.addListener((alarm) => {
    if (alarm.name === PAIRING_POLL_ALARM) {
      resumeBackgroundPairingPoll();
    }
  });

  resumeBackgroundPairingPoll();

  runtimeApi.contextMenus?.onClicked.addListener((info, tab) => {
    const cookieStoreId = (tab as { cookieStoreId?: unknown } | undefined)?.cookieStoreId;
    const clickInfo: ContextMenuClickInfo = {
      menuItemId: info.menuItemId,
      ...(typeof info.linkUrl === "string" ? { linkUrl: info.linkUrl } : {}),
      ...(typeof info.srcUrl === "string" ? { srcUrl: info.srcUrl } : {}),
      ...(typeof info.pageUrl === "string"
        ? { pageUrl: info.pageUrl }
        : typeof tab?.url === "string"
          ? { pageUrl: tab.url }
          : {}),
      ...(typeof info.frameUrl === "string" ? { frameUrl: info.frameUrl } : {}),
      ...(typeof tab?.id === "number" ? { tabId: tab.id } : {}),
      ...(typeof cookieStoreId === "string" && cookieStoreId.length > 0 ? { cookieStoreId } : {}),
      ...(typeof tab?.incognito === "boolean" ? { incognito: tab.incognito } : {}),
    };
    void handleContextMenuClick(getRuntimeDependencies(), clickInfo).catch(() => {});
  });

  runtimeApi.downloads?.onCreated.addListener((downloadItem) => {
    const cookieStoreId = (downloadItem as { cookieStoreId?: unknown }).cookieStoreId;
    const item: DownloadCreatedItem = {
      id: downloadItem.id,
      url: downloadItem.url,
      ...(downloadItem.finalUrl !== undefined ? { finalUrl: downloadItem.finalUrl } : {}),
      ...(downloadItem.filename !== undefined ? { filename: downloadItem.filename } : {}),
      ...(downloadItem.referrer !== undefined ? { referrer: downloadItem.referrer } : {}),
      ...(downloadItem.fileSize !== undefined ? { fileSize: downloadItem.fileSize } : {}),
      ...(downloadItem.totalBytes !== undefined ? { totalBytes: downloadItem.totalBytes } : {}),
      ...(typeof downloadItem.incognito === "boolean" ? { incognito: downloadItem.incognito } : {}),
      ...(typeof cookieStoreId === "string" && cookieStoreId.length > 0 ? { cookieStoreId } : {}),
    };
    void handleDownloadCreated(getRuntimeDependencies(), item).catch(() => {});
  });

  runtimeApi.webRequest?.onHeadersReceived.addListener(
    (details) => {
      if (details.tabId < 0) {
        return;
      }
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
      void handleHeadersReceived(getRuntimeDependencies(), payload).catch(() => {});
    },
    { urls: ["http://*/*", "https://*/*"] },
    ["responseHeaders"]
  );

  const isFirefoxBlockingCapable =
    typeof __LINDM_TARGET__ !== "undefined" &&
    __LINDM_TARGET__ === "firefox" &&
    Boolean(runtimeApi.webRequest?.onHeadersReceived) &&
    Boolean(runtimeApi.permissions?.contains);

  if (isFirefoxBlockingCapable && runtimeApi.webRequest?.onHeadersReceived) {
    const blockingListener = (
      details: chrome.webRequest.WebResponseHeadersDetails
    ): Promise<BlockingResponse> => {
      const fxDetails = details as chrome.webRequest.WebResponseHeadersDetails & {
        originUrl?: unknown;
        documentUrl?: unknown;
        cookieStoreId?: unknown;
        incognito?: unknown;
      };
      const payload: BlockingHeadersReceivedDetails = {
        url: details.url,
        tabId: details.tabId,
        method: details.method,
        statusCode: details.statusCode,
        type: details.type,
        ...(typeof fxDetails.originUrl === "string" ? { originUrl: fxDetails.originUrl } : {}),
        ...(typeof fxDetails.documentUrl === "string" ? { documentUrl: fxDetails.documentUrl } : {}),
        ...(typeof fxDetails.cookieStoreId === "string" && fxDetails.cookieStoreId.length > 0
          ? { cookieStoreId: fxDetails.cookieStoreId }
          : {}),
        ...(typeof fxDetails.incognito === "boolean" ? { incognito: fxDetails.incognito } : {}),
        ...(details.responseHeaders !== undefined
          ? {
              responseHeaders: details.responseHeaders.map((h) => ({
                name: h.name,
                ...(h.value !== undefined ? { value: h.value } : {}),
              })),
            }
          : {}),
      };
      return handleBlockingHeadersReceived(getRuntimeDependencies(), payload).catch(() => ({}));
    };

    const typedBlockingListener = blockingListener as unknown as (
      details: chrome.webRequest.WebResponseHeadersDetails
    ) => chrome.webRequest.BlockingResponse | undefined;

    const syncBlockingHeaderListener = async (): Promise<void> => {
      if (!runtimeApi.permissions?.contains || !runtimeApi.webRequest?.onHeadersReceived) {
        return;
      }
      let granted = false;
      try {
        granted = await runtimeApi.permissions.contains(ALL_URLS_PERMISSION);
      } catch {
        granted = false;
      }
      const event = runtimeApi.webRequest.onHeadersReceived;
      const attached = event.hasListener(typedBlockingListener);
      if (granted && !attached) {
        try {
          event.addListener(
            typedBlockingListener,
            { urls: ["http://*/*", "https://*/*"], types: ["main_frame", "sub_frame"] },
            ["blocking", "responseHeaders"]
          );
        } catch {

        }
      } else if (!granted && attached) {
        event.removeListener(typedBlockingListener);
      }
    };

    void syncBlockingHeaderListener();
    runtimeApi.permissions?.onAdded?.addListener(() => {
      void syncBlockingHeaderListener();
    });
    runtimeApi.permissions?.onRemoved?.addListener(() => {
      void syncBlockingHeaderListener();
    });
  }

  runtimeApi.tabs?.onRemoved.addListener((tabId) => {
    clearTabNavigated(tabId);
    void handleTabCleared(getRuntimeDependencies(), tabId).catch(() => {});
  });

  runtimeApi.tabs?.onUpdated.addListener((tabId, changeInfo, tab) => {
    if (changeInfo.status === "loading" && changeInfo.url) {
      void handleTabCleared(getRuntimeDependencies(), tabId).catch(() => {});
    }
    if (changeInfo.status === "complete") {
      const tabUrl = tab?.url ?? changeInfo.url;
      if (tabUrl && tabUrl !== "about:blank") {
        markTabNavigated(tabId);
      }
    }
  });

  runtimeApi.runtime.onMessage.addListener((rawMessage, sender, sendResponse) => {
    if (!isTrustedExtensionSender(sender, runtimeApi.runtime.id, runtimeApi.runtime.getURL(""))) {
      return false;
    }
    return handleRuntimeMessage(
      getRuntimeDependencies(),
      rawMessage,
      sendResponse,
      scheduleBackgroundPairingPoll
    );
  });
}
