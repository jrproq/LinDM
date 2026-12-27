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
  isNonDownloadNavigationResponse,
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
  addTabMediaDetailed,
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
  updateSessionState,
} from "./storage.js";

export interface DownloadCreatedItem {
  id: number;
  url: string;
  finalUrl?: string | undefined;
  filename?: string | undefined;
  referrer?: string | undefined;
  fileSize?: number | undefined;
  totalBytes?: number | undefined;
  incognito?: boolean | undefined;
  cookieStoreId?: string | undefined;
}

export interface HeadersReceivedDetails {
  url: string;
  tabId: number;
  responseHeaders?: HttpHeader[] | undefined;
}

export interface BlockingHeadersReceivedDetails extends HeadersReceivedDetails {
  method: string;
  statusCode: number;
  type?: string | undefined;
  originUrl?: string | undefined;
  documentUrl?: string | undefined;
  cookieStoreId?: string | undefined;
  incognito?: boolean | undefined;
}

export interface BlockingResponse {
  cancel?: boolean;
}

export interface CookieStoreInfo {
  id: string;
  tabIds: number[];
  incognito?: boolean | undefined;
}

export interface ExtensionCookie extends BrowserCookie {
  sameSite?: string | undefined;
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
  userAgent?: string | undefined;
  now?: (() => Date) | undefined;
  sendNativeMessage?: SendNativeMessageLike | undefined;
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
  linkUrl?: string | undefined;
  srcUrl?: string | undefined;
  pageUrl?: string | undefined;
  frameUrl?: string | undefined;
  tabId?: number | undefined;
  cookieStoreId?: string | undefined;
  incognito?: boolean | undefined;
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
const PAIRING_DENIED_NOTICE_TTL_MS = 15_000;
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

function nowDate(deps: BackgroundDependencies): Date {
  return deps.now ? deps.now() : new Date();
}

function nowMs(deps: BackgroundDependencies): number {
  return nowDate(deps).getTime();
}

function isEligibleDownloadUrl(url: string): boolean {
  return isSupportedDownloadUrl(url) && !isRestrictedMediaUrl(url);
}

function readCookieStoreId(source: unknown): string | undefined {
  const id = (source as { cookieStoreId?: unknown } | undefined)?.cookieStoreId;
  return typeof id === "string" && id.length > 0 ? id : undefined;
}

function normalizeHeaders(
  headers: chrome.webRequest.HttpHeader[] | undefined
): HttpHeader[] | undefined {
  return headers?.map((h) => ({ name: h.name, value: h.value }));
}

async function persistAuthToken(
  deps: BackgroundDependencies,
  settings: PersistedSettings,
  session: SessionState,
  token: string
): Promise<void> {
  await saveSettings(deps.storage, { ...settings, authToken: token }, true);
  if (
    session.lastError !== null ||
    session.pendingPairing !== null ||
    session.lastPairingOutcome !== undefined
  ) {
    await updateSessionState(deps.storage, (current) => ({
      ...current,
      lastError: null,
      pendingPairing: null,
      lastPairingOutcome: null,
    }));
    await deps.alarms?.clear(PAIRING_POLL_ALARM);
  }
}

async function clearPendingPairing(
  deps: BackgroundDependencies,
  clearAlarm = true,
  deniedExpiresAtMs?: number
): Promise<SessionState> {
  const next = await updateSessionState(deps.storage, (current) => ({
    ...current,
    pendingPairing: null,
    lastPairingOutcome:
      deniedExpiresAtMs !== undefined ? { status: "denied", expiresAtMs: deniedExpiresAtMs } : null,
  }));
  if (clearAlarm) {
    await deps.alarms?.clear(PAIRING_POLL_ALARM);
  }
  return next;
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
  await persistAuthToken(deps, settings, session, token);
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
      await persistAuthToken(deps, settings, session, fresh);
      return fresh;
    }
  }
  if (settings.authToken === rejectedToken && settings.authToken.length > 0) {
    await saveSettings(deps.storage, { ...settings, authToken: "" });
  }
  return null;
}

async function withAuthRetry<T extends { ok: boolean; status?: number }>(
  deps: BackgroundDependencies,
  token: string,
  run: (authToken: string) => Promise<T>
): Promise<{ res: T; token: string }> {
  const first = await run(token);
  if (!first.ok && first.status === 401) {
    const refreshed = await refreshTokenAfterUnauthorized(deps, token);
    if (refreshed) {
      return { res: await run(refreshed), token: refreshed };
    }
    return { res: first, token: "" };
  }
  return { res: first, token };
}

export async function handlePingDaemon(deps: BackgroundDependencies): Promise<SessionState> {
  const settings = await loadSettings(deps.storage);
  const timestamp = nowDate(deps).toISOString();
  const health = await pingDaemonHealth(deps.fetchFn, settings.daemonPort, HEALTH_TIMEOUT_MS);

  return updateSessionState(deps.storage, (session) => ({
    ...session,
    daemonReachable: health.ok,
    daemonVersion: health.version,
    lastCheckedAtIso: timestamp,
    lastError: health.ok ? session.lastError : null,
  }));
}

async function resolveCookieStore(
  deps: BackgroundDependencies,
  hint: {
    cookieStoreId?: string | undefined;
    tabId?: number | undefined;
    incognito?: boolean | undefined;
  }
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
  "github.io", "gitlab.io", "pages.dev", "vercel.app", "netlify.app",
  "cloudfront.net", "herokuapp.com", "azurewebsites.net", "r2.dev",
]);

const THREE_LABEL_PUBLIC_SUFFIXES = new Set([
  "s3.amazonaws.com",
]);

const REGIONAL_S3_SUFFIX_RE = /^s3[.-][a-z0-9-]+\.amazonaws\.com$/;

function registrableSite(host: string): string {
  const labels = host.split(".").filter(Boolean);
  if (labels.length <= 2) return labels.join(".");
  if (labels.length >= 4) {
    const lastFour = labels.slice(-4).join(".");
    if (REGIONAL_S3_SUFFIX_RE.test(lastFour)) {
      return labels.length >= 5 ? labels.slice(-5).join(".") : lastFour;
    }
  }
  const lastThree = labels.slice(-3).join(".");
  if (THREE_LABEL_PUBLIC_SUFFIXES.has(lastThree) || REGIONAL_S3_SUFFIX_RE.test(lastThree)) {
    return labels.length >= 4 ? labels.slice(-4).join(".") : lastThree;
  }
  const lastTwo = labels.slice(-2).join(".");
  return TWO_LABEL_PUBLIC_SUFFIXES.has(lastTwo) ? labels.slice(-3).join(".") : lastTwo;
}

export function isSameSite(referer: string | undefined, targetUrl: string): boolean {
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

export function filterCookiesForRequest(cookies: readonly ExtensionCookie[], referer: string | undefined, targetUrl: string): ExtensionCookie[] {
  return isSameSite(referer, targetUrl) ? [...cookies] : cookies.filter((c) => c.sameSite?.toLowerCase() !== "strict");
}

interface SubmitInput {
  url: string;
  filename?: string | undefined;
  referer?: string | undefined;
  cookieStoreId?: string | undefined;
  tabId?: number | undefined;
  incognito?: boolean | undefined;
}

async function submitToDaemon(
  deps: BackgroundDependencies,
  settings: PersistedSettings,
  input: SubmitInput
): Promise<DaemonPostResult> {
  let cookieHeader: string | undefined;
  try {
    const store = await resolveCookieStore(deps, input);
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
    filename: baseFilename || undefined,
    cookies: cookieHeader || undefined,
    referer: input.referer || undefined,
    user_agent: deps.userAgent || undefined,
  };

  const { res: result } = await withAuthRetry(deps, settings.authToken, (token) =>
    postDaemonDownload(deps.fetchFn, settings.daemonPort, token, payload)
  );

  if (result.ok) {
    await recordHandoff(deps.storage, {
      downloadId: result.item.id,
      url: input.url,
      filename: result.item.filename || baseFilename || filenameFromUrl(input.url),
      createdAtIso: nowDate(deps).toISOString(),
    });
  } else {
    const errorMessage =
      result.status === 401
        ? "LinDM rejected the connection token. Click Connect to LinDM in the popup."
        : `Could not send download: ${result.error}`;
    await updateSessionState(deps.storage, (session) => ({ ...session, lastError: errorMessage }));
  }

  return result;
}

async function pingAndSubmit(
  deps: BackgroundDependencies,
  settings: PersistedSettings,
  input: SubmitInput,
  beforeSubmit?: () => Promise<void>
): Promise<{ reachable: false; session: SessionState } | { reachable: true; result: DaemonPostResult }> {
  const session = await handlePingDaemon(deps);
  if (!session.daemonReachable) {
    return { reachable: false, session };
  }
  if (beforeSubmit) {
    await beforeSubmit();
  }
  return { reachable: true, result: await submitToDaemon(deps, settings, input) };
}

export async function handleContextMenuClick(
  deps: BackgroundDependencies,
  info: ContextMenuClickInfo
): Promise<DaemonPostResult | null> {
  if (info.menuItemId !== CONTEXT_MENU_ID) {
    return null;
  }
  const targetUrl = info.linkUrl ?? info.srcUrl;
  if (!targetUrl || !isEligibleDownloadUrl(targetUrl)) {
    return null;
  }

  const settings = await loadSettings(deps.storage);
  if (settings.authToken.trim().length === 0) {
    await updateSessionState(deps.storage, (session) => ({
      ...session,
      lastError: "Not connected to LinDM. Click Connect to LinDM in the popup.",
    }));
    return { ok: false, status: 401, error: "Not connected to LinDM." };
  }

  const outcome = await pingAndSubmit(deps, settings, {
    url: targetUrl,
    referer: info.pageUrl ?? info.frameUrl,
    cookieStoreId: info.cookieStoreId,
    tabId: info.tabId,
    incognito: info.incognito,
  });
  if (!outcome.reachable) {
    await updateSessionState(deps.storage, (session) => ({
      ...session,
      lastError: `LinDM is not running on port ${settings.daemonPort}.`,
    }));
    return { ok: false, status: 0, error: "LinDM is not running." };
  }
  return outcome.result;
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

  await updateSessionState(deps.storage, (current) => ({
    ...current,
    lastError: null,
    lastPairingOutcome: null,
    pendingPairing: {
      requestId: res.request_id,
      code: res.code,
      expiresAtMs: nowMs(deps) + PAIRING_TTL_MS,
    },
  }));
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
    if (
      session.lastPairingOutcome?.status === "denied" &&
      nowMs(deps) < session.lastPairingOutcome.expiresAtMs
    ) {
      await updateSessionState(deps.storage, (current) => ({
        ...current,
        lastPairingOutcome: null,
      }));
      return { ok: true, status: "denied" };
    }
    return { ok: true, status: "expired" };
  }

  if (nowMs(deps) >= pending.expiresAtMs) {
    await clearPendingPairing(deps);
    return { ok: true, status: "expired" };
  }

  const res = await pollDaemonPairingStatus(deps.fetchFn, settings.daemonPort, pending.requestId);
  if (!res.ok) {
    if (res.status === 404) {
      await clearPendingPairing(deps);
    } else {
      await deps.alarms?.create(PAIRING_POLL_ALARM, PAIRING_ALARM_DELAY_MINUTES);
    }
    return { ok: false, error: res.error };
  }

  if (res.status === "approved") {
    await persistAuthToken(deps, settings, session, res.token);
    return { ok: true, status: "approved" };
  }

  if (res.status === "denied") {
    await clearPendingPairing(deps, true, nowMs(deps) + PAIRING_DENIED_NOTICE_TTL_MS);
    return { ok: true, status: "denied" };
  }

  if (res.status === "expired") {
    await clearPendingPairing(deps);
    return { ok: true, status: "expired" };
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
    const { res: listRes, token } = await withAuthRetry(deps, effectiveSettings.authToken, (t) =>
      fetchDaemonDownloads(deps.fetchFn, effectiveSettings.daemonPort, t, undefined, true)
    );
    if (token !== effectiveSettings.authToken) {
      effectiveSettings = { ...effectiveSettings, authToken: token };
    }
    if (listRes.ok) {
      downloads = selectActiveDownloads(listRes.items);
      authValid = true;
    } else if (listRes.status === 401) {
      authValid = false;
    }
  }

  const effectiveSession =
    session.pendingPairing && nowMs(deps) >= session.pendingPairing.expiresAtMs
      ? await clearPendingPairing(deps, false)
      : session;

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
  for (const step of [downloads.cancel, downloads.removeFile, downloads.erase]) {
    if (!step) {
      continue;
    }
    try {
      await step.call(downloads, downloadId);
    } catch {}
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
  if (!isEligibleDownloadUrl(targetUrl) || isLoopbackUrl(targetUrl)) {
    return { intercepted: false, reason: "unsupported_url" };
  }

  const now = nowMs(deps);
  if (isUrlRecentlyIntercepted(targetUrl, now) || isUrlRecentlyIntercepted(item.url, now)) {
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

  let pausedBrowserDownload = false;
  let outcome: Awaited<ReturnType<typeof pingAndSubmit>>;
  try {
    outcome = await pingAndSubmit(
      deps,
      settings,
      {
        url: targetUrl,
        filename: cleanFilename,
        referer: item.referrer,
        cookieStoreId: item.cookieStoreId,
        incognito: item.incognito,
      },
      async () => {
        try {
          await deps.downloads.pause(item.id);
          pausedBrowserDownload = true;
        } catch {}
      }
    );
  } catch (err) {
    if (pausedBrowserDownload) {
      try {
        await deps.downloads.resume(item.id);
      } catch {}
    }
    return {
      intercepted: true,
      result: {
        ok: false,
        status: 0,
        error: err instanceof Error ? err.message : "Failed to submit download.",
      },
    };
  }
  if (!outcome.reachable) {
    return { intercepted: false, reason: "daemon_offline" };
  }

  if (outcome.result.ok) {
    await cancelAndCleanupDownload(deps.downloads, item.id);
  } else {
    try {
      await deps.downloads.resume(item.id);
    } catch {}
  }

  return { intercepted: true, result: outcome.result };
}

export function shouldDeferCreatedToDeterminingFilename(
  hasDeterminingFilename: boolean,
  filename: string | undefined
): boolean {
  return hasDeterminingFilename && !(typeof filename === "string" && filename.trim().length > 0);
}

export async function handleDownloadDeterminingFilename(
  deps: BackgroundDependencies,
  item: DownloadCreatedItem,
  suggest: () => void
): Promise<InterceptionResult> {
  try {
    return await handleDownloadCreated(deps, item);
  } finally {
    try {
      suggest();
    } catch {}
  }
}

export async function handleBlockingHeadersReceived(
  deps: BackgroundDependencies,
  details: BlockingHeadersReceivedDetails
): Promise<BlockingResponse> {
  if (details.method.toUpperCase() !== "GET" || details.statusCode !== 200) {
    return {};
  }
  if (isNonDownloadNavigationResponse(details.responseHeaders)) {
    return {};
  }
  if (!isEligibleDownloadUrl(details.url) || isLoopbackUrl(details.url)) {
    return {};
  }

  const now = nowMs(deps);
  if (isUrlRecentlyIntercepted(details.url, now)) {
    return { cancel: true };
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
  if (!detected || (detected.sizeBytes !== null && detected.sizeBytes < settings.minSizeBytes)) {
    return {};
  }

  const outcome = await pingAndSubmit(deps, settings, {
    url: details.url,
    filename: detected.filename,
    referer: details.originUrl ?? details.documentUrl,
    cookieStoreId: details.cookieStoreId,
    tabId: details.tabId >= 0 ? details.tabId : undefined,
    incognito: details.incognito,
  });
  if (!outcome.reachable || !outcome.result.ok) {
    return {};
  }

  markUrlRecentlyIntercepted(details.url, nowMs(deps));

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
    } catch {}
  }

  return { cancel: true };
}

export async function handleHeadersReceived(
  deps: BackgroundDependencies,
  details: HeadersReceivedDetails
): Promise<DetectedMediaItem[] | null> {
  if (details.tabId < 0) {
    return null;
  }

  const detected = detectMediaFromResponse(details.url, details.responseHeaders);
  if (!detected || isRestrictedMediaUrl(details.url)) {
    return null;
  }

  if (isLoopbackUrl(details.url)) {
    const settings = await loadSettings(deps.storage);
    if (isLoopbackDaemonUrl(details.url, settings.daemonPort)) {
      return null;
    }
  }

  const mediaItem: DetectedMediaItem = {
    ...detected,
    detectedAtIso: nowDate(deps).toISOString(),
  };
  const { items: updated, countChanged } = await addTabMediaDetailed(
    deps.storage,
    details.tabId,
    mediaItem
  );
  if (countChanged) {
    await deps.action.setBadge(details.tabId, updated.length);
  }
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
    case "start_pairing": {
      return handleStartPairing(deps);
    }
    case "poll_pairing": {
      return handlePollPairing(deps);
    }
    case "control_download": {
      const settings = await loadSettings(deps.storage);
      const { res } = await withAuthRetry(deps, settings.authToken, (token) =>
        controlDaemonDownload(deps.fetchFn, settings.daemonPort, token, message.id, message.action)
      );
      return res.ok ? { ok: true, item: res.item } : { ok: false, error: res.error };
    }
    case "download_media": {
      if (!isEligibleDownloadUrl(message.url)) {
        return { ok: false, error: "Unsupported media URL." };
      }
      const settings = await loadSettings(deps.storage);
      if (settings.authToken.trim().length === 0) {
        return { ok: false, error: "Not connected: click Connect to LinDM in the popup." };
      }
      const resolvedTabId =
        message.tabId !== undefined
          ? message.tabId
          : deps.tabs
            ? (await deps.tabs.getActiveTabId()) ?? undefined
            : undefined;
      const outcome = await pingAndSubmit(deps, settings, {
        url: message.url,
        filename: message.filename,
        referer: message.referer,
        cookieStoreId: message.cookieStoreId,
        tabId: resolvedTabId,
        incognito: message.incognito,
      });
      if (!outcome.reachable) {
        return { ok: false, error: `LinDM is not running on port ${settings.daemonPort}.` };
      }
      if (!outcome.result.ok) {
        return {
          ok: false,
          error:
            outcome.result.status === 401
              ? "Not connected: click Connect to LinDM in the popup."
              : outcome.result.error,
        };
      }
      return { ok: true, downloadId: outcome.result.item.id };
    }
    case "get_settings": {
      return loadSettings(deps.storage);
    }
    case "save_settings": {
      const current = await loadSettings(deps.storage);
      const saved = await saveSettings(deps.storage, { ...current, ...message.settings }, true);
      if (typeof message.settings.authToken === "string" && saved.authToken.length > 0) {
        await updateSessionState(deps.storage, (session) =>
          session.lastError !== null ||
          session.pendingPairing !== null ||
          session.lastPairingOutcome !== undefined
            ? { ...session, lastError: null, pendingPairing: null, lastPairingOutcome: null }
            : session
        );
        await deps.alarms?.clear(PAIRING_POLL_ALARM);
      }
      return saved;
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
          sameSite: typeof c.sameSite === "string" ? c.sameSite : undefined,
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
            incognito: typeof maybeIncognito === "boolean" ? maybeIncognito : undefined,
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
        const badgeApi =
          api.action ??
          (api as unknown as { browserAction?: typeof api.action }).browserAction;
        if (!badgeApi?.setBadgeText) {
          return;
        }
        const text = count > 0 ? String(count) : "";
        await badgeApi.setBadgeText({ tabId, text });
        if (count > 0 && badgeApi.setBadgeBackgroundColor) {
          await badgeApi.setBadgeBackgroundColor({ tabId, color: BADGE_BG_COLOR });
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
    userAgent: typeof navigator !== "undefined" && navigator.userAgent ? navigator.userAgent : undefined,
    sendNativeMessage:
      typeof api.runtime?.sendNativeMessage === "function"
        ? (application: string, message: object) =>
            api.runtime.sendNativeMessage(application, message)
        : undefined,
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
    } catch {}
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

export function shouldAttachBlockingHeaderListener(
  target: string | undefined,
  hasAllUrlsPermission: boolean
): boolean {
  return target === "firefox" && hasAllUrlsPermission;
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
    const clickInfo: ContextMenuClickInfo = {
      menuItemId: info.menuItemId,
      linkUrl: typeof info.linkUrl === "string" ? info.linkUrl : undefined,
      srcUrl: typeof info.srcUrl === "string" ? info.srcUrl : undefined,
      pageUrl:
        typeof info.pageUrl === "string"
          ? info.pageUrl
          : typeof tab?.url === "string"
            ? tab.url
            : undefined,
      frameUrl: typeof info.frameUrl === "string" ? info.frameUrl : undefined,
      tabId: typeof tab?.id === "number" ? tab.id : undefined,
      cookieStoreId: readCookieStoreId(tab),
      incognito: typeof tab?.incognito === "boolean" ? tab.incognito : undefined,
    };
    void handleContextMenuClick(getRuntimeDependencies(), clickInfo).catch(() => {});
  });

  const hasDeterminingFilename = Boolean(runtimeApi.downloads?.onDeterminingFilename);
  const createdHandledIds = new Set<number>();

  const toDownloadCreatedItem = (downloadItem: chrome.downloads.DownloadItem): DownloadCreatedItem => ({
    id: downloadItem.id,
    url: downloadItem.url,
    finalUrl: downloadItem.finalUrl,
    filename: downloadItem.filename,
    referrer: downloadItem.referrer,
    fileSize: downloadItem.fileSize,
    totalBytes: downloadItem.totalBytes,
    incognito: typeof downloadItem.incognito === "boolean" ? downloadItem.incognito : undefined,
    cookieStoreId: readCookieStoreId(downloadItem),
  });

  runtimeApi.downloads?.onCreated.addListener((downloadItem) => {
    if (shouldDeferCreatedToDeterminingFilename(hasDeterminingFilename, downloadItem.filename)) {
      return;
    }
    if (hasDeterminingFilename) {
      if (createdHandledIds.size >= 64) {
        createdHandledIds.clear();
      }
      createdHandledIds.add(downloadItem.id);
    }
    void handleDownloadCreated(getRuntimeDependencies(), toDownloadCreatedItem(downloadItem)).catch(() => {});
  });

  runtimeApi.downloads?.onDeterminingFilename?.addListener((downloadItem, suggest) => {
    if (createdHandledIds.delete(downloadItem.id)) {
      try {
        suggest();
      } catch {}
      return;
    }
    void handleDownloadDeterminingFilename(
      getRuntimeDependencies(),
      toDownloadCreatedItem(downloadItem),
      () => suggest()
    ).catch(() => {});
    return true;
  });

  runtimeApi.webRequest?.onHeadersReceived.addListener(
    (details) => {
      if (details.tabId < 0) {
        return;
      }
      void handleHeadersReceived(getRuntimeDependencies(), {
        url: details.url,
        tabId: details.tabId,
        responseHeaders: normalizeHeaders(details.responseHeaders),
      }).catch(() => {});
    },
    { urls: ["http://*/*", "https://*/*"] },
    ["responseHeaders"]
  );

  const targetName = typeof __LINDM_TARGET__ !== "undefined" ? __LINDM_TARGET__ : undefined;
  const isFirefoxBlockingCapable =
    targetName === "firefox" && Boolean(runtimeApi.webRequest?.onHeadersReceived);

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
        originUrl: typeof fxDetails.originUrl === "string" ? fxDetails.originUrl : undefined,
        documentUrl: typeof fxDetails.documentUrl === "string" ? fxDetails.documentUrl : undefined,
        cookieStoreId: readCookieStoreId(fxDetails),
        incognito: typeof fxDetails.incognito === "boolean" ? fxDetails.incognito : undefined,
        responseHeaders: normalizeHeaders(details.responseHeaders),
      };
      return handleBlockingHeadersReceived(getRuntimeDependencies(), payload).catch(() => ({}));
    };

    const typedBlockingListener = blockingListener as unknown as (
      details: chrome.webRequest.WebResponseHeadersDetails
    ) => chrome.webRequest.BlockingResponse | undefined;

    const syncBlockingHeaderListener = async (): Promise<void> => {
      if (!runtimeApi.webRequest?.onHeadersReceived) {
        return;
      }
      // Firefox MV2 grants <all_urls> on install; still verify at runtime so manual
      // permission revocation falls back cleanly to downloads.onCreated.
      let hasAllUrls = true;
      if (runtimeApi.permissions?.contains) {
        try {
          hasAllUrls = await runtimeApi.permissions.contains(ALL_URLS_PERMISSION);
        } catch {
          hasAllUrls = false;
        }
      }
      const event = runtimeApi.webRequest.onHeadersReceived;
      const attached = event.hasListener(typedBlockingListener);
      const shouldAttach = shouldAttachBlockingHeaderListener(targetName, hasAllUrls);
      if (shouldAttach && !attached) {
        try {
          event.addListener(
            typedBlockingListener,
            { urls: ["http://*/*", "https://*/*"], types: ["main_frame", "sub_frame"] },
            ["blocking", "responseHeaders"]
          );
        } catch {}
      } else if (!shouldAttach && attached) {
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
