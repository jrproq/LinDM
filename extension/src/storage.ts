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

export interface PairingOutcomeNotice {
  status: "denied";
  expiresAtMs: number;
}

export interface SessionState {
  daemonReachable: boolean;
  daemonVersion: string | null;
  lastCheckedAtIso: string | null;
  lastError: string | null;
  activeHandoffs: ActiveHandoff[];
  pendingPairing: PendingPairing | null;
  lastPairingOutcome?: PairingOutcomeNotice | null;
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

export const SETTINGS_KEY = "rustdownload.settings" as const;
export const SESSION_KEY = "rustdownload.session" as const;
export const TAB_MEDIA_PREFIX = "rustdownload.media." as const;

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

function defaultSettingsCopy(): PersistedSettings {
  return { ...DEFAULT_SETTINGS, extensions: [...DEFAULT_SETTINGS.extensions] };
}

function defaultSessionCopy(): SessionState {
  return { ...DEFAULT_SESSION_STATE, activeHandoffs: [] };
}

function stringOrNull(value: unknown, fallback: string | null): string | null {
  return typeof value === "string" || value === null ? value : fallback;
}

export function sanitizeSettings(candidate: Partial<PersistedSettings> | null | undefined): PersistedSettings {
  if (!candidate || typeof candidate !== "object") {
    return defaultSettingsCopy();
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
    return defaultSettingsCopy();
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
      return defaultSessionCopy();
    }

    const candidate = raw as Partial<SessionState>;
    const pending = candidate.pendingPairing;
    const outcome = candidate.lastPairingOutcome;
    const parsed: SessionState = {
      daemonReachable:
        typeof candidate.daemonReachable === "boolean"
          ? candidate.daemonReachable
          : DEFAULT_SESSION_STATE.daemonReachable,
      daemonVersion: stringOrNull(candidate.daemonVersion, DEFAULT_SESSION_STATE.daemonVersion),
      lastCheckedAtIso: stringOrNull(candidate.lastCheckedAtIso, DEFAULT_SESSION_STATE.lastCheckedAtIso),
      lastError: stringOrNull(candidate.lastError, DEFAULT_SESSION_STATE.lastError),
      activeHandoffs: Array.isArray(candidate.activeHandoffs) ? [...candidate.activeHandoffs] : [],
      pendingPairing:
        pending &&
        typeof pending === "object" &&
        typeof pending.requestId === "string" &&
        typeof pending.code === "string" &&
        typeof pending.expiresAtMs === "number"
          ? { requestId: pending.requestId, code: pending.code, expiresAtMs: pending.expiresAtMs }
          : null,
    };
    if (
      outcome &&
      typeof outcome === "object" &&
      outcome.status === "denied" &&
      typeof outcome.expiresAtMs === "number"
    ) {
      parsed.lastPairingOutcome = { status: "denied", expiresAtMs: outcome.expiresAtMs };
    }
    return parsed;
  } catch {
    return defaultSessionCopy();
  }
}

const sessionMutationQueues = new WeakMap<StorageAreaLike, Map<string, Promise<void>>>();

function enqueueSessionMutation<T>(
  storage: ExtensionStorageBackend,
  key: string,
  fn: () => Promise<T>
): Promise<T> {
  let areaQueues = sessionMutationQueues.get(storage.session);
  if (!areaQueues) {
    areaQueues = new Map();
    sessionMutationQueues.set(storage.session, areaQueues);
  }
  const prev = areaQueues.get(key) ?? Promise.resolve();
  const run = prev.catch(() => undefined).then(fn);
  const settled = run.then(
    () => undefined,
    () => undefined
  );
  areaQueues.set(key, settled);
  void settled.then(() => {
    if (areaQueues?.get(key) === settled) {
      areaQueues.delete(key);
    }
  });
  return run;
}

export async function saveSessionState(
  storage: ExtensionStorageBackend,
  session: SessionState
): Promise<void> {
  try {
    await storage.session.set({ [SESSION_KEY]: session });
  } catch {}
}

export function updateSessionState(
  storage: ExtensionStorageBackend,
  updater: (current: SessionState) => SessionState
): Promise<SessionState> {
  return enqueueSessionMutation(storage, SESSION_KEY, async () => {
    const current = await loadSessionState(storage);
    const next = updater(current);
    await saveSessionState(storage, next);
    return next;
  });
}

export function recordHandoff(
  storage: ExtensionStorageBackend,
  handoff: ActiveHandoff
): Promise<SessionState> {
  return updateSessionState(storage, (current) => ({
    ...current,
    lastError: null,
    activeHandoffs: [handoff, ...current.activeHandoffs].slice(0, MAX_HANDOFFS),
  }));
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

export interface AddTabMediaResult {
  items: DetectedMediaItem[];
  countChanged: boolean;
}

export function addTabMediaDetailed(
  storage: ExtensionStorageBackend,
  tabId: number,
  item: DetectedMediaItem
): Promise<AddTabMediaResult> {
  if (tabId < 0) {
    return Promise.resolve({ items: [], countChanged: false });
  }
  const key = tabMediaKey(tabId);
  return enqueueSessionMutation(storage, key, async () => {
    const existing = await loadTabMedia(storage, tabId);
    const same = existing.find((entry) => entry.url === item.url);
    if (
      same &&
      same.mimeType === item.mimeType &&
      same.kind === item.kind &&
      same.filename === item.filename &&
      same.sizeBytes === item.sizeBytes
    ) {
      return { items: existing, countChanged: false };
    }
    const deduped = same ? existing.filter((entry) => entry.url !== item.url) : existing;
    const next = [item, ...deduped].slice(0, MAX_MEDIA_PER_TAB);
    try {
      await storage.session.set({ [key]: next });
      return { items: next, countChanged: next.length !== existing.length };
    } catch {
      return { items: existing, countChanged: false };
    }
  });
}

export function addTabMedia(
  storage: ExtensionStorageBackend,
  tabId: number,
  item: DetectedMediaItem
): Promise<DetectedMediaItem[]> {
  return addTabMediaDetailed(storage, tabId, item).then((res) => res.items);
}

export function clearTabMedia(
  storage: ExtensionStorageBackend,
  tabId: number
): Promise<void> {
  if (tabId < 0) {
    return Promise.resolve();
  }
  const key = tabMediaKey(tabId);
  return enqueueSessionMutation(storage, key, async () => {
    try {
      await storage.session.remove(key);
    } catch {}
  });
}
