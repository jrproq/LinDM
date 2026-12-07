import type { DetectedMediaItem, MediaKind, PersistedSettings } from "./storage.js";

export const HEALTH_TIMEOUT_MS = 150;
export const ENQUEUE_TIMEOUT_MS = 5000;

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
}

export type DaemonPostResult =
  | { ok: true; item: DownloadItemResponse }
  | { ok: false; status: number; error: string };

export type ExtensionMessage =
  | { kind: "get_popup_state"; tabId?: number }
  | { kind: "set_enabled"; enabled: boolean }
  | { kind: "ping_daemon" }
  | { kind: "download_media"; url: string; filename?: string; referer?: string }
  | { kind: "get_settings" }
  | { kind: "save_settings"; settings: PersistedSettings };

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

const HLS_MIME_TYPES = new Set([
  "application/vnd.apple.mpegurl",
  "application/x-mpegurl",
  "audio/mpegurl",
  "audio/x-mpegurl",
]);

export function daemonBaseUrl(port: number): string {
  return `http://127.0.0.1:${port}`;
}

export function isSupportedDownloadUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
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
    // Ignore malformed URLs; caller already checks protocol.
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

function filenameFromContentDisposition(rawHeader: string | undefined): string | undefined {
  if (!rawHeader) {
    return undefined;
  }
  const utf8Match = /filename\*\s*=\s*(?:UTF-8''|utf-8'')([^;]+)/i.exec(rawHeader);
  if (utf8Match?.[1]) {
    try {
      const decoded = decodeURIComponent(utf8Match[1].trim().replace(/^"|"$/g, ""));
      return basenameFromPath(decoded);
    } catch {
      return basenameFromPath(utf8Match[1].trim().replace(/^"|"$/g, ""));
    }
  }
  const plainMatch = /filename\s*=\s*"?([^";]+)"?/i.exec(rawHeader);
  return plainMatch?.[1] ? basenameFromPath(plainMatch[1].trim()) : undefined;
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
      let message = `HTTP ${response.status}`;
      try {
        const errBody = (await response.json()) as { error?: string };
        if (typeof errBody.error === "string" && errBody.error.trim().length > 0) {
          message = errBody.error.trim();
        }
      } catch {
        // Keep HTTP status fallback when response body is not JSON.
      }
      return { ok: false, status: response.status, error: message };
    }

    const item = (await response.json()) as DownloadItemResponse;
    return { ok: true, item };
  } catch (err) {
    const message = err instanceof Error ? err.message : "Network error";
    return { ok: false, status: 0, error: message };
  }
}
