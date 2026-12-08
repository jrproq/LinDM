export const DEFAULT_DAEMON_PORT = 47291;

export const DEFAULT_EXTENSIONS: readonly string[] = [
  "zip",
  "rar",
  "7z",
  "tar",
  "gz",
  "xz",
  "bz2",
  "iso",
  "img",
  "deb",
  "rpm",
  "appimage",
  "exe",
  "msi",
  "dmg",
  "mp4",
  "mkv",
  "webm",
  "mov",
  "mp3",
  "flac",
  "wav",
  "m4a",
  "pdf",
  "apk",
  "bin",
];

export interface StorageAreaLike {
  get(keys?: string | string[] | Record<string, unknown> | null): Promise<Record<string, unknown>>;
  set(items: Record<string, unknown>): Promise<void>;
  remove(keys: string | string[]): Promise<void>;
}

export interface ExtensionStorageBackend {
  local: StorageAreaLike;
  session: StorageAreaLike;
}

export interface PersistedSettings {
  enabled: boolean;
  daemonPort: number;
  authToken: string;
  extensions: string[];
  minSizeBytes: number;
}

export interface ActiveHandoff {
  downloadId: string;
  url: string;
  filename: string;
  createdAtIso: string;
}

export interface PendingPairing {
  requestId: string;
  code: string;
  expiresAtMs: number;
}

export interface SessionState {
  daemonReachable: boolean;
  daemonVersion: string | null;
  lastCheckedAtIso: string | null;
  lastError: string | null;
  activeHandoffs: ActiveHandoff[];
  pendingPairing: PendingPairing | null;
}

export type MediaKind = "video" | "audio" | "hls";

export interface DetectedMediaItem {
  url: string;
  mimeType: string;
  kind: MediaKind;
  filename: string;
  sizeBytes: number | null;
  detectedAtIso: string;
}

export const SETTINGS_KEY = "lindm.settings" as const;
export const SESSION_KEY = "lindm.session" as const;
export const TAB_MEDIA_PREFIX = "lindm.media." as const;

const MAX_HANDOFFS = 20;
const MAX_MEDIA_PER_TAB = 50;

export const DEFAULT_SETTINGS: PersistedSettings = {
  enabled: true,
  daemonPort: DEFAULT_DAEMON_PORT,
  authToken: "",
  extensions: [...DEFAULT_EXTENSIONS],
  minSizeBytes: 1024 * 1024,
};

export const DEFAULT_SESSION_STATE: SessionState = {
  daemonReachable: false,
  daemonVersion: null,
  lastCheckedAtIso: null,
  lastError: null,
  activeHandoffs: [],
  pendingPairing: null,
};

export function normalizeExtensions(input: string | readonly string[]): string[] {
  const tokens = typeof input === "string" ? input.split(/[\s,;]+/) : input;
  const seen = new Set<string>();
  const normalized: string[] = [];

  for (const raw of tokens) {
    const cleaned = raw.trim().toLowerCase().replace(/^\.+/, "");
    if (!cleaned || !/^[a-z0-9]{1,16}$/.test(cleaned) || seen.has(cleaned)) {
      continue;
    }
    seen.add(cleaned);
    normalized.push(cleaned);
  }
  return normalized;
}

export function isValidPort(port: number): boolean {
  return Number.isInteger(port) && port >= 1 && port <= 65535;
}

export function sanitizeSettings(candidate: Partial<PersistedSettings> | null | undefined): PersistedSettings {
  if (!candidate || typeof candidate !== "object") {
    return { ...DEFAULT_SETTINGS, extensions: [...DEFAULT_SETTINGS.extensions] };
  }

  return {
    enabled: typeof candidate.enabled === "boolean" ? candidate.enabled : DEFAULT_SETTINGS.enabled,
    daemonPort:
      typeof candidate.daemonPort === "number" && isValidPort(candidate.daemonPort)
        ? candidate.daemonPort
        : DEFAULT_SETTINGS.daemonPort,
    authToken:
      typeof candidate.authToken === "string"
        ? candidate.authToken.trim()
        : DEFAULT_SETTINGS.authToken,
    extensions: Array.isArray(candidate.extensions)
      ? normalizeExtensions(candidate.extensions)
      : [...DEFAULT_SETTINGS.extensions],
    minSizeBytes:
      typeof candidate.minSizeBytes === "number" &&
      Number.isFinite(candidate.minSizeBytes) &&
      candidate.minSizeBytes >= 0
        ? Math.floor(candidate.minSizeBytes)
        : DEFAULT_SETTINGS.minSizeBytes,
  };
}

export async function loadSettings(storage: ExtensionStorageBackend): Promise<PersistedSettings> {
  try {
    const result = await storage.local.get(SETTINGS_KEY);
    const raw = result[SETTINGS_KEY];
    return sanitizeSettings(typeof raw === "object" && raw !== null ? (raw as Partial<PersistedSettings>) : null);
  } catch {
    return { ...DEFAULT_SETTINGS, extensions: [...DEFAULT_SETTINGS.extensions] };
  }
}

export async function saveSettings(
  storage: ExtensionStorageBackend,
  settings: PersistedSettings,
  throwOnError = false
): Promise<PersistedSettings> {
  const clean = sanitizeSettings(settings);
  try {
    await storage.local.set({ [SETTINGS_KEY]: clean });
  } catch (err) {
    if (throwOnError) {
      throw err;
    }
  }
  return clean;
}

export async function loadSessionState(storage: ExtensionStorageBackend): Promise<SessionState> {
  try {
    const result = await storage.session.get(SESSION_KEY);
    const raw = result[SESSION_KEY];
    if (typeof raw !== "object" || raw === null) {
      return { ...DEFAULT_SESSION_STATE, activeHandoffs: [] };
    }

    const candidate = raw as Partial<SessionState>;
    return {
      daemonReachable:
        typeof candidate.daemonReachable === "boolean"
          ? candidate.daemonReachable
          : DEFAULT_SESSION_STATE.daemonReachable,
      daemonVersion:
        typeof candidate.daemonVersion === "string" || candidate.daemonVersion === null
          ? candidate.daemonVersion
          : DEFAULT_SESSION_STATE.daemonVersion,
      lastCheckedAtIso:
        typeof candidate.lastCheckedAtIso === "string" || candidate.lastCheckedAtIso === null
          ? candidate.lastCheckedAtIso
          : DEFAULT_SESSION_STATE.lastCheckedAtIso,
      lastError:
        typeof candidate.lastError === "string" || candidate.lastError === null
          ? candidate.lastError
          : DEFAULT_SESSION_STATE.lastError,
      activeHandoffs: Array.isArray(candidate.activeHandoffs) ? [...candidate.activeHandoffs] : [],
      pendingPairing:
        candidate.pendingPairing &&
        typeof candidate.pendingPairing === "object" &&
        typeof candidate.pendingPairing.requestId === "string" &&
        typeof candidate.pendingPairing.code === "string" &&
        typeof candidate.pendingPairing.expiresAtMs === "number"
          ? {
              requestId: candidate.pendingPairing.requestId,
              code: candidate.pendingPairing.code,
              expiresAtMs: candidate.pendingPairing.expiresAtMs,
            }
          : null,
    };
  } catch {
    return { ...DEFAULT_SESSION_STATE, activeHandoffs: [] };
  }
}

export async function saveSessionState(
  storage: ExtensionStorageBackend,
  session: SessionState
): Promise<void> {
  try {
    await storage.session.set({ [SESSION_KEY]: session });
  } catch {
  }
}

export async function recordHandoff(
  storage: ExtensionStorageBackend,
  handoff: ActiveHandoff
): Promise<SessionState> {
  const current = await loadSessionState(storage);
  const next: SessionState = {
    ...current,
    lastError: null,
    activeHandoffs: [handoff, ...current.activeHandoffs].slice(0, MAX_HANDOFFS),
  };
  await saveSessionState(storage, next);
  return next;
}

export function tabMediaKey(tabId: number): string {
  return `${TAB_MEDIA_PREFIX}${tabId}`;
}

export async function loadTabMedia(
  storage: ExtensionStorageBackend,
  tabId: number
): Promise<DetectedMediaItem[]> {
  if (tabId < 0) {
    return [];
  }
  try {
    const key = tabMediaKey(tabId);
    const result = await storage.session.get(key);
    const raw = result[key];
    return Array.isArray(raw) ? [...(raw as DetectedMediaItem[])] : [];
  } catch {
    return [];
  }
}

export async function addTabMedia(
  storage: ExtensionStorageBackend,
  tabId: number,
  item: DetectedMediaItem
): Promise<DetectedMediaItem[]> {
  if (tabId < 0) {
    return [];
  }
  const existing = await loadTabMedia(storage, tabId);
  const deduped = existing.filter((entry) => entry.url !== item.url);
  const next = [item, ...deduped].slice(0, MAX_MEDIA_PER_TAB);
  try {
    await storage.session.set({ [tabMediaKey(tabId)]: next });
    return next;
  } catch {
    return existing;
  }
}

export async function clearTabMedia(
  storage: ExtensionStorageBackend,
  tabId: number
): Promise<void> {
  if (tabId < 0) {
    return;
  }
  try {
    await storage.session.remove(tabMediaKey(tabId));
  } catch {
  }
}
