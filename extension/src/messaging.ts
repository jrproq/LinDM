import type { DetectedMediaItem, MediaKind, PersistedSettings } from "./storage.js";

export const HEALTH_TIMEOUT_MS = 150;
export const ENQUEUE_TIMEOUT_MS = 5000;
export const NATIVE_HOST_NAME = "com.rustdownload.host";
export const NATIVE_TOKEN_TIMEOUT_MS = 2000;

export function getExtensionApi(): typeof chrome | undefined {
  const g = globalThis as typeof globalThis & { browser?: typeof chrome; chrome?: typeof chrome };
  return g.browser ?? g.chrome;
}

export interface HttpHeader {
  name: string;
  value?: string | undefined;
}

export interface BrowserCookie {
  name: string;
  value: string;
}

export interface HealthResponse {
  status: string;
  version: string;
}

export interface CreateDownloadRequest {
  url: string;
  filename?: string | undefined;
  cookies?: string | undefined;
  referer?: string | undefined;
  user_agent?: string | undefined;
}

export interface DownloadItemResponse {
  id: string;
  url: string;
  filename: string;
  status: string;
  downloaded_bytes?: number;
  total_bytes?: number | null;
  speed_bps?: number;
}

export type DaemonPostResult =
  | { ok: true; item: DownloadItemResponse }
  | { ok: false; status: number; error: string };

export type DaemonListResult =
  | { ok: true; items: DownloadItemResponse[] }
  | { ok: false; status: number; error: string };

export type PairRequestResult =
  | { ok: true; request_id: string; code: string }
  | { ok: false; status: number; error: string };

export type PairStatusResult =
  | { ok: true; status: "pending" | "denied" | "expired" }
  | { ok: true; status: "approved"; token: string }
  | { ok: false; status: number; error: string };

export type ExtensionMessage =
  | { kind: "get_popup_state"; tabId?: number | undefined }
  | { kind: "set_enabled"; enabled: boolean }
  | {
      kind: "download_media";
      url: string;
      filename?: string | undefined;
      referer?: string | undefined;
      tabId?: number | undefined;
      cookieStoreId?: string | undefined;
      incognito?: boolean | undefined;
    }
  | { kind: "start_pairing" }
  | { kind: "poll_pairing" }
  | { kind: "control_download"; id: string; action: "pause" | "resume" }
  | { kind: "get_settings" }
  | { kind: "save_settings"; settings: Partial<PersistedSettings> };

export async function sendExtensionMessage<T>(message: ExtensionMessage): Promise<T> {
  const api = getExtensionApi();
  if (!api?.runtime?.sendMessage) {
    throw new Error("Extension is unavailable.");
  }
  return (await api.runtime.sendMessage(message)) as T;
}

export function unwrapMessageResponse<T>(res: unknown, fallbackError: string): T {
  const failed = res as { ok?: unknown; error?: unknown } | undefined;
  if (!res || failed?.ok === false) {
    throw new Error(typeof failed?.error === "string" ? failed.error : fallbackError);
  }
  return res as T;
}

export function queryRequiredIds<T extends Record<string, HTMLElement>>(
  idMap: { [K in keyof T]: string }
): T | null {
  const result: Record<string, HTMLElement> = {};
  for (const [key, id] of Object.entries(idMap)) {
    const node = document.getElementById(id);
    if (!node) {
      return null;
    }
    result[key] = node;
  }
  return result as T;
}

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props?: {
    className?: string | undefined;
    text?: string | undefined;
    title?: string | undefined;
    type?: string | undefined;
  },
  ...children: Array<Node | string>
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (props?.className) {
    node.className = props.className;
  }
  if (props?.text !== undefined) {
    node.textContent = props.text;
  }
  if (props?.title) {
    node.title = props.title;
  }
  if (props?.type && "type" in node) {
    (node as HTMLButtonElement).type = props.type as HTMLButtonElement["type"];
  }
  if (children.length > 0) {
    node.append(...children);
  }
  return node;
}

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export type SendNativeMessageLike = (application: string, message: object) => Promise<unknown>;

export async function requestNativeToken(
  sendNativeMessage: SendNativeMessageLike,
  timeoutMs: number = NATIVE_TOKEN_TIMEOUT_MS
): Promise<string | null> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const request = Promise.resolve()
      .then(() => sendNativeMessage(NATIVE_HOST_NAME, { type: "get_token" }))
      .catch(() => null);
    const res = (await Promise.race([
      request,
      new Promise<null>((resolve) => {
        timer = setTimeout(() => resolve(null), timeoutMs);
      }),
    ])) as { ok?: unknown; token?: unknown } | null | undefined;
    const token = res?.ok === true && typeof res.token === "string" ? res.token.trim() : "";
    return token.length > 0 ? token : null;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

const HLS_MIME_TYPES = new Set([
  "application/vnd.apple.mpegurl",
  "application/x-mpegurl",
  "audio/mpegurl",
  "audio/x-mpegurl",
]);

export function daemonBaseUrl(port: number): string {
  return `http://127.0.0.1:${port}`;
}

const RESTRICTED_MEDIA_DOMAINS = [
  "youtube.com",
  "youtu.be",
  "googlevideo.com",
  "youtube-nocookie.com",
] as const;

export function isRestrictedMediaUrl(rawUrl: string): boolean {
  try {
    const host = new URL(rawUrl).hostname.toLowerCase().replace(/\.$/, "");
    return RESTRICTED_MEDIA_DOMAINS.some(
      (domain) => host === domain || host.endsWith(`.${domain}`)
    );
  } catch {
    return false;
  }
}

export function isSupportedDownloadUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

export function isLoopbackUrl(rawUrl: string): boolean {
  try {
    const host = new URL(rawUrl).hostname.toLowerCase();
    return (
      host === "localhost" ||
      host.endsWith(".localhost") ||
      /^127(?:\.\d{1,3}){3}$/.test(host) ||
      host === "::1" ||
      host === "[::1]"
    );
  } catch {
    return false;
  }
}

export function isLoopbackDaemonUrl(rawUrl: string, port: number): boolean {
  try {
    const parsed = new URL(rawUrl);
    const isLoopbackHost = parsed.hostname === "127.0.0.1" || parsed.hostname === "localhost";
    const effectivePort = parsed.port ? Number(parsed.port) : parsed.protocol === "https:" ? 443 : 80;
    return isLoopbackHost && effectivePort === port;
  } catch {
    return false;
  }
}

export function basenameFromPath(rawPath: string | undefined): string | undefined {
  if (!rawPath) {
    return undefined;
  }
  const normalized = rawPath.replace(/\\/g, "/");
  const last = normalized.split("/").pop()?.trim();
  return last && last.length > 0 ? last : undefined;
}

function urlBasename(rawUrl: string): string | undefined {
  try {
    const segment = new URL(rawUrl).pathname.split("/").filter(Boolean).pop();
    const decoded = segment ? decodeURIComponent(segment).trim() : "";
    return decoded.length > 0 ? decoded : undefined;
  } catch {
    return undefined;
  }
}

export function cleanBrowserDuplicateFilename(
  browserFilename: string | undefined,
  rawUrl: string
): string | undefined {
  const base = basenameFromPath(browserFilename);
  if (!base || urlBasename(rawUrl) === base) {
    return base;
  }
  const match = /^(.+?)\s*\((\d{1,3})\)(\.(?:tar\.[a-z0-9]{1,8}|[a-z0-9]{1,16}))$/i.exec(base);
  if (match?.[1] && match[2] && match[3]) {
    const n = Number(match[2]);
    if (n >= 1 && n <= 999) {
      return `${match[1].trimEnd()}${match[3]}`;
    }
  }
  return base;
}

export function filenameFromUrl(rawUrl: string): string {
  const name = urlBasename(rawUrl);
  if (name) {
    return name;
  }
  try {
    return new URL(rawUrl).hostname || "media";
  } catch {
    return "media";
  }
}

export function extractExtension(filename: string | undefined, rawUrl: string): string | null {
  const candidates = [basenameFromPath(filename), urlBasename(rawUrl)].filter(
    (name): name is string => Boolean(name)
  );

  for (const name of candidates) {
    const dotIndex = name.lastIndexOf(".");
    if (dotIndex > 0 && dotIndex < name.length - 1) {
      const ext = name.slice(dotIndex + 1).toLowerCase();
      if (/^[a-z0-9]{1,16}$/.test(ext)) {
        return ext;
      }
    }
  }
  return null;
}

export function matchesExtensionWhitelist(
  extensions: readonly string[],
  filename: string | undefined,
  rawUrl: string
): boolean {
  if (extensions.length === 0) {
    return false;
  }
  const ext = extractExtension(filename, rawUrl);
  return ext !== null && extensions.includes(ext);
}

export function formatCookieHeader(cookies: readonly BrowserCookie[]): string | undefined {
  const joined = cookies
    .filter((cookie) => Boolean(cookie.name))
    .map((cookie) => `${cookie.name}=${cookie.value}`)
    .join("; ");
  return joined.length > 0 ? joined : undefined;
}

interface ParsedResponseHeaders {
  contentType: string;
  contentDisposition: string | undefined;
  contentLength: string | undefined;
}

function scanResponseHeaders(
  headers: readonly HttpHeader[] | undefined
): ParsedResponseHeaders {
  let contentType = "";
  let contentDisposition: string | undefined;
  let contentLength: string | undefined;
  if (!headers) {
    return { contentType, contentDisposition, contentLength };
  }
  for (let i = 0; i < headers.length; i += 1) {
    const h = headers[i];
    if (!h || typeof h.value !== "string") {
      continue;
    }
    const len = h.name.length;
    if (len !== 12 && len !== 14 && len !== 19) {
      continue;
    }
    const lower = h.name.toLowerCase();
    if (contentType === "" && lower === "content-type") {
      const semi = h.value.indexOf(";");
      contentType = (semi >= 0 ? h.value.slice(0, semi) : h.value).trim().toLowerCase();
    } else if (contentDisposition === undefined && lower === "content-disposition") {
      contentDisposition = h.value;
    } else if (contentLength === undefined && lower === "content-length") {
      contentLength = h.value;
    }
    if (
      contentType !== "" &&
      contentDisposition !== undefined &&
      contentLength !== undefined
    ) {
      break;
    }
  }
  return { contentType, contentDisposition, contentLength };
}

function parseContentLengthValue(raw: string | undefined): number | null {
  const parsed = raw ? Number.parseInt(raw, 10) : Number.NaN;
  return Number.isFinite(parsed) && parsed >= 0 ? parsed : null;
}

const NON_DOWNLOAD_CONTENT_TYPES = new Set([
  "text/html",
  "application/xhtml+xml",
  "text/plain",
  "application/json",
  "text/css",
  "application/javascript",
]);

export function isNonDownloadNavigationResponse(
  responseHeaders: readonly HttpHeader[] | undefined
): boolean {
  const { contentType, contentDisposition } = scanResponseHeaders(responseHeaders);
  return !isAttachmentDisposition(contentDisposition) && NON_DOWNLOAD_CONTENT_TYPES.has(contentType);
}

export function filenameFromContentDisposition(rawHeader: string | undefined): string | undefined {
  if (!rawHeader) {
    return undefined;
  }
  const utf8Match = /filename\*\s*=\s*utf-8'[^']*'([^;]+)/i.exec(rawHeader);
  if (utf8Match?.[1]) {
    const rawValue = utf8Match[1].trim().replace(/^"|"$/g, "");
    try {
      return basenameFromPath(decodeURIComponent(rawValue));
    } catch {
      return basenameFromPath(rawValue);
    }
  }
  const quotedMatch = /filename\s*=\s*"((?:\\.|[^"\\])+)"/i.exec(rawHeader);
  if (quotedMatch?.[1]) {
    return basenameFromPath(quotedMatch[1].replace(/\\(.)/g, "$1").trim());
  }
  const plainMatch = /filename\s*=\s*([^;]+)/i.exec(rawHeader);
  return plainMatch?.[1] ? basenameFromPath(plainMatch[1].trim().replace(/^"|"$/g, "")) : undefined;
}

export function isAttachmentDisposition(rawHeader: string | undefined): boolean {
  return typeof rawHeader === "string" && /^\s*attachment(?:\s*;|$)/i.test(rawHeader);
}

export interface DetectedHeaderDownload {
  filename: string;
  sizeBytes: number | null;
}

export function detectDownloadFromHeaders(
  rawUrl: string,
  responseHeaders: readonly HttpHeader[] | undefined,
  extensions: readonly string[]
): DetectedHeaderDownload | null {
  if (extensions.length === 0) {
    return null;
  }

  const { contentType: mimeType, contentDisposition: disposition, contentLength } =
    scanResponseHeaders(responseHeaders);
  const isAttachment = isAttachmentDisposition(disposition);
  if (!isAttachment && NON_DOWNLOAD_CONTENT_TYPES.has(mimeType)) {
    return null;
  }

  const dispositionFilename = filenameFromContentDisposition(disposition);
  const ext = extractExtension(dispositionFilename, rawUrl);
  if (ext === null || !extensions.includes(ext)) {
    return null;
  }

  return {
    filename: dispositionFilename ?? filenameFromUrl(rawUrl),
    sizeBytes: parseContentLengthValue(contentLength),
  };
}

const IGNORED_MEDIA_SEGMENT_MIMES = new Set([
  "video/mp2t",
  "video/iso.segment",
  "audio/iso.segment",
]);

const IGNORED_MEDIA_SEGMENT_EXTS = [".ts", ".m4s", ".m4f", ".cmfv", ".cmfa"] as const;

export function detectMediaFromResponse(
  rawUrl: string,
  responseHeaders: readonly HttpHeader[] | undefined
): Omit<DetectedMediaItem, "detectedAtIso"> | null {
  const { contentType: mimeType, contentDisposition, contentLength } =
    scanResponseHeaders(responseHeaders);
  if (IGNORED_MEDIA_SEGMENT_MIMES.has(mimeType)) {
    return null;
  }

  const isHlsMime = HLS_MIME_TYPES.has(mimeType);
  const isVideoMime = mimeType.startsWith("video/");
  const isAudioMime = mimeType.startsWith("audio/");
  const maybeM3u8 = /\.m3u8/i.test(rawUrl);

  if (!isHlsMime && !isVideoMime && !isAudioMime && !maybeM3u8) {
    return null;
  }

  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return null;
  }

  const pathname = parsed.pathname.toLowerCase();
  if (IGNORED_MEDIA_SEGMENT_EXTS.some((ext) => pathname.endsWith(ext))) {
    return null;
  }
  const isM3u8Url = pathname.endsWith(".m3u8");

  let kind: MediaKind | null = null;
  if (isM3u8Url || isHlsMime) {
    kind = "hls";
  } else if (isVideoMime) {
    kind = "video";
  } else if (isAudioMime) {
    kind = "audio";
  }

  if (!kind) {
    return null;
  }

  const dispositionName = filenameFromContentDisposition(contentDisposition);

  return {
    url: rawUrl,
    mimeType: mimeType || (isM3u8Url ? "application/vnd.apple.mpegurl" : "application/octet-stream"),
    kind,
    filename: dispositionName ?? filenameFromUrl(rawUrl),
    sizeBytes: parseContentLengthValue(contentLength),
  };
}

async function fetchWithTimeout(
  fetchFn: FetchLike,
  url: string,
  init: RequestInit,
  timeoutMs: number
): Promise<Response> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    return await fetchFn(url, { ...init, signal: controller.signal });
  } finally {
    clearTimeout(timer);
  }
}

export async function pingDaemonHealth(
  fetchFn: FetchLike,
  port: number,
  timeoutMs: number = HEALTH_TIMEOUT_MS
): Promise<{ ok: boolean; version: string | null }> {
  try {
    const response = await fetchWithTimeout(
      fetchFn,
      `${daemonBaseUrl(port)}/health`,
      { method: "GET" },
      timeoutMs
    );
    if (!response.ok) {
      return { ok: false, version: null };
    }
    const body = (await response.json()) as Partial<HealthResponse>;
    if (body.status !== "ok") {
      return { ok: false, version: null };
    }
    return {
      ok: true,
      version: typeof body.version === "string" ? body.version : null,
    };
  } catch {
    return { ok: false, version: null };
  }
}

async function readErrorMessage(response: Response): Promise<string> {
  let message = `HTTP ${response.status}`;
  try {
    const errBody = (await response.json()) as { error?: string };
    if (typeof errBody.error === "string" && errBody.error.trim().length > 0) {
      message = errBody.error.trim();
    }
  } catch {}
  return message;
}

type DaemonJsonResult<T> =
  | { ok: true; status: number; data: T }
  | { ok: false; status: number; error: string };

async function daemonJsonRequest<T>(
  fetchFn: FetchLike,
  port: number,
  path: string,
  options: {
    method: "GET" | "POST";
    authToken?: string | undefined;
    body?: unknown;
    cors?: boolean | undefined;
    timeoutMs?: number | undefined;
  }
): Promise<DaemonJsonResult<T>> {
  const headers: Record<string, string> = {};
  if (options.body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  const trimmedToken = options.authToken?.trim() ?? "";
  if (trimmedToken.length > 0) {
    headers["Authorization"] = `Bearer ${trimmedToken}`;
  }
  const init: RequestInit = { method: options.method };
  if (options.cors) {
    init.mode = "cors";
  }
  if (Object.keys(headers).length > 0 || options.authToken !== undefined) {
    init.headers = headers;
  }
  if (options.body !== undefined) {
    init.body = JSON.stringify(options.body);
  }
  try {
    const response = await fetchWithTimeout(
      fetchFn,
      `${daemonBaseUrl(port)}${path}`,
      init,
      options.timeoutMs ?? ENQUEUE_TIMEOUT_MS
    );
    if (!response.ok) {
      return { ok: false, status: response.status, error: await readErrorMessage(response) };
    }
    return { ok: true, status: response.status, data: (await response.json()) as T };
  } catch (err) {
    return { ok: false, status: 0, error: err instanceof Error ? err.message : "Network error" };
  }
}

export async function postDaemonDownload(
  fetchFn: FetchLike,
  port: number,
  authToken: string,
  payload: CreateDownloadRequest,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<DaemonPostResult> {
  const res = await daemonJsonRequest<DownloadItemResponse>(fetchFn, port, "/api/v1/downloads", {
    method: "POST",
    authToken,
    body: payload,
    timeoutMs,
  });
  return res.ok ? { ok: true, item: res.data } : res;
}

export async function fetchDaemonDownloads(
  fetchFn: FetchLike,
  port: number,
  authToken: string,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS,
  activeOnly = false
): Promise<DaemonListResult> {
  const path = activeOnly ? "/api/v1/downloads?active_only=true" : "/api/v1/downloads";
  const res = await daemonJsonRequest<DownloadItemResponse[]>(fetchFn, port, path, {
    method: "GET",
    authToken,
    timeoutMs,
  });
  return res.ok ? { ok: true, items: Array.isArray(res.data) ? res.data : [] } : res;
}

export async function controlDaemonDownload(
  fetchFn: FetchLike,
  port: number,
  authToken: string,
  id: string,
  action: "pause" | "resume",
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<DaemonPostResult> {
  const res = await daemonJsonRequest<DownloadItemResponse>(
    fetchFn,
    port,
    `/api/v1/downloads/${encodeURIComponent(id)}/${action}`,
    { method: "POST", authToken, timeoutMs }
  );
  return res.ok ? { ok: true, item: res.data } : res;
}

export async function requestDaemonPairing(
  fetchFn: FetchLike,
  port: number,
  clientName?: string,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<PairRequestResult> {
  const res = await daemonJsonRequest<{ request_id?: string; code?: string }>(
    fetchFn,
    port,
    "/api/v1/pair/request",
    {
      method: "POST",
      cors: true,
      body: clientName ? { client_name: clientName } : {},
      timeoutMs,
    }
  );
  if (!res.ok) {
    return res;
  }
  if (typeof res.data.request_id !== "string" || typeof res.data.code !== "string") {
    return { ok: false, status: res.status, error: "Invalid pairing response." };
  }
  return { ok: true, request_id: res.data.request_id, code: res.data.code };
}

export async function pollDaemonPairingStatus(
  fetchFn: FetchLike,
  port: number,
  requestId: string,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<PairStatusResult> {
  const path = `/api/v1/pair/status/${encodeURIComponent(requestId)}`;
  // Use POST so Firefox/Zen/LibreWolf with <all_urls> always attach the Origin header.
  let res = await daemonJsonRequest<{ status?: string; token?: string }>(fetchFn, port, path, {
    method: "POST",
    cors: true,
    body: {},
    timeoutMs,
  });
  if (!res.ok && res.status === 405) {
    res = await daemonJsonRequest<{ status?: string; token?: string }>(fetchFn, port, path, {
      method: "GET",
      cors: true,
      timeoutMs,
    });
  }
  if (!res.ok) {
    return res;
  }
  const body = res.data;
  if (body.status === "approved" && typeof body.token === "string" && body.token.length > 0) {
    return { ok: true, status: "approved", token: body.token };
  }
  if (body.status === "pending" || body.status === "denied" || body.status === "expired") {
    return { ok: true, status: body.status };
  }
  return { ok: false, status: res.status, error: "Invalid pairing status response." };
}
