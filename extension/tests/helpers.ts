import {
  BackgroundDependencies,
  CookieStoreInfo,
  ExtensionCookie,
  handleInstalled,
} from "../src/background.js";
import type { FetchLike } from "../src/messaging.js";
import {
  DEFAULT_SETTINGS,
  ExtensionStorageBackend,
  PersistedSettings,
  saveSettings,
  StorageAreaLike,
} from "../src/storage.js";

export class InMemoryStorageArea implements StorageAreaLike {
  private readonly store = new Map<string, unknown>();

  async get(
    keys?: string | string[] | Record<string, unknown> | null
  ): Promise<Record<string, unknown>> {
    if (keys === undefined || keys === null) {
      return Object.fromEntries(this.store.entries());
    }
    if (typeof keys === "string") {
      return this.store.has(keys) ? { [keys]: this.store.get(keys) } : {};
    }
    if (Array.isArray(keys)) {
      const out: Record<string, unknown> = {};
      for (const key of keys) {
        if (this.store.has(key)) {
          out[key] = this.store.get(key);
        }
      }
      return out;
    }
    const out: Record<string, unknown> = { ...keys };
    for (const key of Object.keys(keys)) {
      if (this.store.has(key)) {
        out[key] = this.store.get(key);
      }
    }
    return out;
  }

  async set(items: Record<string, unknown>): Promise<void> {
    for (const [key, value] of Object.entries(items)) {
      this.store.set(key, structuredClone(value));
    }
  }

  async remove(keys: string | string[]): Promise<void> {
    for (const key of Array.isArray(keys) ? keys : [keys]) {
      this.store.delete(key);
    }
  }
}

export function createMemoryStorage(): ExtensionStorageBackend {
  return {
    local: new InMemoryStorageArea(),
    session: new InMemoryStorageArea(),
  };
}

export function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

export interface MockCookieOptions {
  byUrl?: Record<string, ExtensionCookie[]> | undefined;
  byStore?: Record<string, Record<string, ExtensionCookie[]>> | undefined;
  stores?: CookieStoreInfo[] | undefined;
}

export type RouteValue =
  | Response
  | ((url: string, init?: RequestInit) => Response | Promise<Response>);

export interface TestContextOptions {
  storage?: ExtensionStorageBackend | undefined;
  settings?: Partial<PersistedSettings> | undefined;
  install?: boolean | undefined;
  fetchHandler?: FetchLike | undefined;
  routes?: Record<string, RouteValue> | undefined;
  cookies?: Record<string, ExtensionCookie[]> | MockCookieOptions | undefined;
  tabsById?: Record<number, { url?: string }> | undefined;
  activeTabId?: number | undefined;
  removeFileThrows?: boolean | undefined;
  nowMs?: (() => number) | undefined;
  sendNativeMessage?: BackgroundDependencies["sendNativeMessage"];
}

export interface TestContext {
  storage: ExtensionStorageBackend;
  deps: BackgroundDependencies;
  pausedIds: number[];
  resumedIds: number[];
  cancelledIds: number[];
  removedFileIds: number[];
  erasedIds: number[];
  closedTabIds: number[];
  cookieQueries: Array<{ url: string; storeId?: string }>;
  createdAlarms: Array<{ name: string; delayInMinutes: number }>;
  clearedAlarms: string[];
  badges: Array<{ tabId: number; count: number }>;
  requests: Array<{ url: string; init?: RequestInit }>;
  submittedPayloads: Array<Record<string, unknown>>;
}

function createRouteFetch(routes: Record<string, RouteValue>): FetchLike {
  return async (url, init) => {
    const method = (init?.method ?? "GET").toUpperCase();
    const urlNoQuery = url.split("?", 1)[0] ?? url;
    for (const [pattern, handler] of Object.entries(routes)) {
      const spaceIdx = pattern.indexOf(" ");
      const target = spaceIdx > 0 ? pattern.slice(spaceIdx + 1) : pattern;
      const candidate = target.includes("?") ? url : urlNoQuery;
      const matches =
        spaceIdx > 0
          ? method === pattern.slice(0, spaceIdx).toUpperCase() && candidate.endsWith(target)
          : candidate.endsWith(target);
      if (matches) {
        return typeof handler === "function" ? await handler(url, init) : handler.clone();
      }
    }
    return jsonResponse({ error: "not found" }, 404);
  };
}

export async function createTestContext(options: TestContextOptions = {}): Promise<TestContext> {
  const storage = options.storage ?? createMemoryStorage();
  const cookiesInput = options.cookies ?? {};
  const isOptions =
    "byUrl" in cookiesInput || "byStore" in cookiesInput || "stores" in cookiesInput;
  const cookieOpts: MockCookieOptions = isOptions
    ? (cookiesInput as MockCookieOptions)
    : { byUrl: cookiesInput as Record<string, ExtensionCookie[]> };

  const handler: FetchLike =
    options.fetchHandler ??
    (options.routes
      ? createRouteFetch(options.routes)
      : async () => jsonResponse({ status: "ok", version: "1.0.0" }));

  const pausedIds: number[] = [];
  const resumedIds: number[] = [];
  const cancelledIds: number[] = [];
  const removedFileIds: number[] = [];
  const erasedIds: number[] = [];
  const closedTabIds: number[] = [];
  const cookieQueries: Array<{ url: string; storeId?: string }> = [];
  const createdAlarms: Array<{ name: string; delayInMinutes: number }> = [];
  const clearedAlarms: string[] = [];
  const badges: Array<{ tabId: number; count: number }> = [];
  const requests: Array<{ url: string; init?: RequestInit }> = [];
  const submittedPayloads: Array<Record<string, unknown>> = [];

  const deps: BackgroundDependencies = {
    storage,
    fetchFn: async (input, init) => {
      requests.push(init !== undefined ? { url: input, init } : { url: input });
      if (
        input.endsWith("/api/v1/downloads") &&
        init?.method === "POST" &&
        typeof init.body === "string"
      ) {
        submittedPayloads.push(JSON.parse(init.body) as Record<string, unknown>);
      }
      return handler(input, init);
    },
    cookies: {
      async getAll(url, storeId) {
        cookieQueries.push(storeId !== undefined ? { url, storeId } : { url });
        if (storeId !== undefined && cookieOpts.byStore?.[storeId]) {
          return cookieOpts.byStore[storeId]?.[url] ?? [];
        }
        return cookieOpts.byUrl?.[url] ?? [];
      },
      ...(cookieOpts.stores !== undefined
        ? {
            async getAllCookieStores() {
              return cookieOpts.stores ?? [];
            },
          }
        : {}),
    },
    downloads: {
      async pause(id) {
        pausedIds.push(id);
      },
      async resume(id) {
        resumedIds.push(id);
      },
      async cancel(id) {
        cancelledIds.push(id);
      },
      async removeFile(id) {
        removedFileIds.push(id);
        if (options.removeFileThrows) {
          throw new Error("file does not exist");
        }
      },
      async erase(id) {
        erasedIds.push(id);
      },
    },
    action: {
      async setBadge(tabId, count) {
        badges.push({ tabId, count });
      },
    },
    tabs: {
      async getActiveTabId() {
        return options.activeTabId ?? 7;
      },
      async get(tabId) {
        return options.tabsById?.[tabId] ?? null;
      },
      async remove(tabId) {
        closedTabIds.push(tabId);
      },
    },
    alarms: {
      create(name, delayInMinutes) {
        createdAlarms.push({ name, delayInMinutes });
      },
      clear(name) {
        clearedAlarms.push(name);
      },
    },
    userAgent: "rustdownload-Test-Browser/1.0",
    now: options.nowMs ? () => new Date(options.nowMs!()) : () => new Date("2026-12-08T00:00:00.000Z"),
    sendNativeMessage: options.sendNativeMessage,
  };

  if (options.install) {
    await handleInstalled(deps);
  }
  if (options.settings) {
    await saveSettings(storage, { ...DEFAULT_SETTINGS, ...options.settings });
  }

  return {
    storage,
    deps,
    pausedIds,
    resumedIds,
    cancelledIds,
    removedFileIds,
    erasedIds,
    closedTabIds,
    cookieQueries,
    createdAlarms,
    clearedAlarms,
    badges,
    requests,
    submittedPayloads,
  };
}
