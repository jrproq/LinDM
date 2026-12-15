import type { DetectedMediaItem, MediaKind, PersistedSettings } from "./storage.js";

export const HEALTH_TIMEOUT_MS = 150;
export const ENQUEUE_TIMEOUT_MS = 5000;
export const NATIVE_HOST_NAME = "com.lindm.host";
export const NATIVE_TOKEN_TIMEOUT_MS = 2000;

export function getExtensionApi(): typeof chrome | undefined {
  const g = globalThis as typeof globalThis & { browser?: typeof chrome; chrome?: typeof chrome };
  return g.browser ?? g.chrome;
}

export interface HttpHeader {
  name: string;
  value?: string;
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
  filename?: string;
  cookies?: string;
  referer?: string;
  user_agent?: string;
  headers?: Record<string, string>;
  category?: string;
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
  | { kind: "get_popup_state"; tabId?: number }
  | { kind: "set_enabled"; enabled: boolean }
  | { kind: "ping_daemon" }
  | {
      kind: "download_media";
      url: string;
      filename?: string;
      referer?: string;
      tabId?: number;
      cookieStoreId?: string;
      incognito?: boolean;
    }
  | { kind: "start_pairing" }
  | { kind: "poll_pairing" }
  | { kind: "control_download"; id: string; action: "pause" | "resume" }
  | { kind: "get_settings" }
  | { kind: "save_settings"; settings: PersistedSettings };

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
      host === "127.0.0.1" ||
      host.startsWith("127.") ||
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

export function cleanBrowserDuplicateFilename(
  browserFilename: string | undefined,
  rawUrl: string
): string | undefined {
  const base = basenameFromPath(browserFilename);
  if (!base) {
    return undefined;
  }
  try {
    const segment = new URL(rawUrl).pathname.split("/").filter(Boolean).pop();
    if (segment && decodeURIComponent(segment).trim() === base) {
      return base;
    }
  } catch {

  }
  const tarMatch = /^(.+?)\s*\(\d+\)(\.tar\.[a-z0-9]{1,8})$/i.exec(base);
  if (tarMatch?.[1] && tarMatch[2]) {
    return `${tarMatch[1].trimEnd()}${tarMatch[2]}`;
  }
  const extMatch = /^(.+?)\s*\(\d+\)(\.[a-z0-9]{1,16})$/i.exec(base);
  if (extMatch?.[1] && extMatch[2]) {
    return `${extMatch[1].trimEnd()}${extMatch[2]}`;
  }
  return base;
}

export function filenameFromUrl(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    const segment = parsed.pathname.split("/").filter(Boolean).pop();
    if (segment) {
      const decoded = decodeURIComponent(segment).trim();
      if (decoded.length > 0) {
        return decoded;
      }
    }
    return parsed.hostname || "media";
  } catch {
    return "media";
  }
}

export function extractExtension(filename: string | undefined, rawUrl: string): string | null {
  const candidates: string[] = [];
  const baseName = basenameFromPath(filename);
  if (baseName) {
    candidates.push(baseName);
  }
  try {
    const parsed = new URL(rawUrl);
    const segment = parsed.pathname.split("/").filter(Boolean).pop();
    if (segment) {
      candidates.push(decodeURIComponent(segment));
    }
  } catch {

  }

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
  if (!ext) {
    return false;
  }
  return extensions.includes(ext);
}

export function formatCookieHeader(cookies: readonly BrowserCookie[]): string | undefined {
  const parts: string[] = [];
  for (const cookie of cookies) {
    if (cookie.name) {
      parts.push(`${cookie.name}=${cookie.value}`);
    }
  }
  return parts.length > 0 ? parts.join("; ") : undefined;
}

function getHeaderValue(headers: readonly HttpHeader[] | undefined, targetName: string): string | undefined {
  if (!headers) {
    return undefined;
  }
  const needle = targetName.toLowerCase();
  for (const header of headers) {
    if (header.name.toLowerCase() === needle && typeof header.value === "string") {
      return header.value;
    }
  }
  return undefined;
}

const NON_DOWNLOAD_CONTENT_TYPES = new Set([
  "text/html",
  "application/xhtml+xml",
  "text/plain",
  "application/json",
  "text/css",
  "application/javascript",
]);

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
  const disposition = getHeaderValue(responseHeaders, "content-disposition");
  const dispositionFilename = filenameFromContentDisposition(disposition);
  const rawContentType = getHeaderValue(responseHeaders, "content-type") ?? "";
  const mimeType = rawContentType.split(";")[0]?.trim().toLowerCase() ?? "";

  const isAttachment = isAttachmentDisposition(disposition);
  const matchesFilteredFile =
    !NON_DOWNLOAD_CONTENT_TYPES.has(mimeType) &&
    matchesExtensionWhitelist(extensions, dispositionFilename, rawUrl);

  if (!isAttachment && !matchesFilteredFile) {
    return null;
  }

  const contentLengthRaw = getHeaderValue(responseHeaders, "content-length");
  const parsedLength = contentLengthRaw ? Number.parseInt(contentLengthRaw, 10) : Number.NaN;
  const sizeBytes = Number.isFinite(parsedLength) && parsedLength >= 0 ? parsedLength : null;

  return {
    filename: dispositionFilename ?? filenameFromUrl(rawUrl),
    sizeBytes,
  };
}

export function detectMediaFromResponse(
  rawUrl: string,
  responseHeaders: readonly HttpHeader[] | undefined
): Omit<DetectedMediaItem, "detectedAtIso"> | null {
  if (!isSupportedDownloadUrl(rawUrl)) {
    return null;
  }

  let pathname = "";
  try {
    pathname = new URL(rawUrl).pathname.toLowerCase();
  } catch {
    return null;
  }

  const rawContentType = getHeaderValue(responseHeaders, "content-type") ?? "";
  const mimeType = rawContentType.split(";")[0]?.trim().toLowerCase() ?? "";
  const isM3u8Url = pathname.endsWith(".m3u8");
  const isHlsMime = HLS_MIME_TYPES.has(mimeType);

  let kind: MediaKind | null = null;
  if (isM3u8Url || isHlsMime) {
    kind = "hls";
  } else if (mimeType.startsWith("video/")) {
    kind = "video";
  } else if (mimeType.startsWith("audio/")) {
    kind = "audio";
  }

  if (!kind) {
    return null;
  }

  const contentLengthRaw = getHeaderValue(responseHeaders, "content-length");
  const parsedLength = contentLengthRaw ? Number.parseInt(contentLengthRaw, 10) : Number.NaN;
  const sizeBytes = Number.isFinite(parsedLength) && parsedLength >= 0 ? parsedLength : null;

  const dispositionName = filenameFromContentDisposition(
    getHeaderValue(responseHeaders, "content-disposition")
  );
  const filename = dispositionName ?? filenameFromUrl(rawUrl);

  return {
    url: rawUrl,
    mimeType: mimeType || (isM3u8Url ? "application/vnd.apple.mpegurl" : "application/octet-stream"),
    kind,
    filename,
    sizeBytes,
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

export async function postDaemonDownload(
  fetchFn: FetchLike,
  port: number,
  authToken: string,
  payload: CreateDownloadRequest,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<DaemonPostResult> {
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
  };
  const trimmedToken = authToken.trim();
  if (trimmedToken.length > 0) {
    headers["Authorization"] = `Bearer ${trimmedToken}`;
  }

  try {
    const response = await fetchWithTimeout(
      fetchFn,
      `${daemonBaseUrl(port)}/api/v1/downloads`,
      {
        method: "POST",
        headers,
        body: JSON.stringify(payload),
      },
      timeoutMs
    );

    if (!response.ok) {
      return { ok: false, status: response.status, error: await readErrorMessage(response) };
    }

    const item = (await response.json()) as DownloadItemResponse;
    return { ok: true, item };
  } catch (err) {
    const message = err instanceof Error ? err.message : "Network error";
    return { ok: false, status: 0, error: message };
  }
}

async function readErrorMessage(response: Response): Promise<string> {
  let message = `HTTP ${response.status}`;
  try {
    const errBody = (await response.json()) as { error?: string };
    if (typeof errBody.error === "string" && errBody.error.trim().length > 0) {
      message = errBody.error.trim();
    }
  } catch {

  }
  return message;
}

export async function fetchDaemonDownloads(
  fetchFn: FetchLike,
  port: number,
  authToken: string,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<DaemonListResult> {
  const headers: Record<string, string> = {};
  const trimmedToken = authToken.trim();
  if (trimmedToken.length > 0) {
    headers["Authorization"] = `Bearer ${trimmedToken}`;
  }
  try {
    const response = await fetchWithTimeout(
      fetchFn,
      `${daemonBaseUrl(port)}/api/v1/downloads`,
      { method: "GET", headers },
      timeoutMs
    );
    if (!response.ok) {
      return { ok: false, status: response.status, error: await readErrorMessage(response) };
    }
    const items = (await response.json()) as DownloadItemResponse[];
    return { ok: true, items: Array.isArray(items) ? items : [] };
  } catch (err) {
    return { ok: false, status: 0, error: err instanceof Error ? err.message : "Network error" };
  }
}

export async function controlDaemonDownload(
  fetchFn: FetchLike,
  port: number,
  authToken: string,
  id: string,
  action: "pause" | "resume",
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<DaemonPostResult> {
  const headers: Record<string, string> = {};
  const trimmedToken = authToken.trim();
  if (trimmedToken.length > 0) {
    headers["Authorization"] = `Bearer ${trimmedToken}`;
  }
  try {
    const response = await fetchWithTimeout(
      fetchFn,
      `${daemonBaseUrl(port)}/api/v1/downloads/${encodeURIComponent(id)}/${action}`,
      { method: "POST", headers },
      timeoutMs
    );
    if (!response.ok) {
      return { ok: false, status: response.status, error: await readErrorMessage(response) };
    }
    const item = (await response.json()) as DownloadItemResponse;
    return { ok: true, item };
  } catch (err) {
    return { ok: false, status: 0, error: err instanceof Error ? err.message : "Network error" };
  }
}

export async function requestDaemonPairing(
  fetchFn: FetchLike,
  port: number,
  clientName?: string,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<PairRequestResult> {
  try {
    const response = await fetchWithTimeout(
      fetchFn,
      `${daemonBaseUrl(port)}/api/v1/pair/request`,
      {
        method: "POST",
        mode: "cors",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(clientName ? { client_name: clientName } : {}),
      },
      timeoutMs
    );
    if (!response.ok) {
      return { ok: false, status: response.status, error: await readErrorMessage(response) };
    }
    const body = (await response.json()) as { request_id?: string; code?: string };
    if (typeof body.request_id !== "string" || typeof body.code !== "string") {
      return { ok: false, status: response.status, error: "Invalid pairing response." };
    }
    return { ok: true, request_id: body.request_id, code: body.code };
  } catch (err) {
    return { ok: false, status: 0, error: err instanceof Error ? err.message : "Network error" };
  }
}

export async function pollDaemonPairingStatus(
  fetchFn: FetchLike,
  port: number,
  requestId: string,
  timeoutMs: number = ENQUEUE_TIMEOUT_MS
): Promise<PairStatusResult> {
  try {
    const response = await fetchWithTimeout(
      fetchFn,
      `${daemonBaseUrl(port)}/api/v1/pair/status/${encodeURIComponent(requestId)}`,
      { method: "GET", mode: "cors" },
      timeoutMs
    );
    if (!response.ok) {
      return { ok: false, status: response.status, error: await readErrorMessage(response) };
    }
    const body = (await response.json()) as { status?: string; token?: string };
    if (body.status === "approved" && typeof body.token === "string" && body.token.length > 0) {
      return { ok: true, status: "approved", token: body.token };
    }
    if (body.status === "pending" || body.status === "denied" || body.status === "expired") {
      return { ok: true, status: body.status };
    }
    return { ok: false, status: response.status, error: "Invalid pairing status response." };
  } catch (err) {
    return { ok: false, status: 0, error: err instanceof Error ? err.message : "Network error" };
  }
}
