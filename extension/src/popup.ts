import type {
  ExtensionMessageResponse,
  PairingPollOutcome,
  PopupStateSnapshot,
} from "./background.js";
import {
  getExtensionApi,
  type DownloadItemResponse,
  type ExtensionMessage,
} from "./messaging.js";
import type { DetectedMediaItem } from "./storage.js";

export function parseSemver(raw: string | null | undefined): [number, number, number] | null {
  if (!raw) {
    return null;
  }
  const trimmed = raw.trim();
  const withoutV = trimmed.startsWith("v") ? trimmed.slice(1) : trimmed;
  if (withoutV.includes("-") || withoutV.includes("+")) {
    return null;
  }
  const parts = withoutV.split(".");
  if (parts.length !== 3 || !parts.every((part) => /^\d+$/.test(part))) {
    return null;
  }
  return [Number(parts[0]), Number(parts[1]), Number(parts[2])];
}

export function isExtensionNewerThanDaemon(
  extensionVersion: string | null | undefined,
  daemonVersion: string | null | undefined
): boolean {
  const ext = parseSemver(extensionVersion);
  const daemon = parseSemver(daemonVersion);
  if (!ext || !daemon) {
    return false;
  }
  if (ext[0] !== daemon[0]) {
    return ext[0] > daemon[0];
  }
  if (ext[1] !== daemon[1]) {
    return ext[1] > daemon[1];
  }
  return ext[2] > daemon[2];
}

export function formatBytes(bytes: number | null): string {
  if (bytes === null || !Number.isFinite(bytes) || bytes < 0) {
    return "Size unknown";
  }
  if (bytes >= 1024 * 1024 * 1024) {
    return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  }
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }
  if (bytes >= 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${bytes} B`;
}

function formatSpeed(bps: number | undefined): string {
  if (!bps || !Number.isFinite(bps) || bps <= 0) {
    return "0 B/s";
  }
  return `${formatBytes(bps)}/s`;
}

function progressPercent(item: DownloadItemResponse): number | null {
  const downloaded = item.downloaded_bytes ?? 0;
  const total = item.total_bytes;
  if (typeof total !== "number" || total <= 0) {
    return null;
  }
  return Math.max(0, Math.min(100, Math.round((downloaded / total) * 100)));
}

async function sendBackgroundMessage(message: ExtensionMessage): Promise<ExtensionMessageResponse> {
  const api = getExtensionApi();
  if (!api?.runtime?.sendMessage) {
    throw new Error("Extension is unavailable.");
  }
  return (await api.runtime.sendMessage(message)) as ExtensionMessageResponse;
}

function snapshotOrThrow(res: ExtensionMessageResponse | undefined): PopupStateSnapshot {
  const failed = res as { ok?: unknown; error?: unknown } | undefined;
  if (!res || failed?.ok === false) {
    throw new Error(typeof failed?.error === "string" ? failed.error : "Could not load extension state.");
  }
  return res as PopupStateSnapshot;
}

interface ActiveTabInfo {
  id?: number;
  url?: string;
  cookieStoreId?: string;
  incognito?: boolean;
}

async function getActiveTabInfo(): Promise<ActiveTabInfo> {
  const api = getExtensionApi();
  if (!api?.tabs?.query) {
    return {};
  }
  const tabs = await api.tabs.query({ active: true, currentWindow: true });
  const active = tabs[0];
  const cookieStoreId = (active as { cookieStoreId?: unknown } | undefined)?.cookieStoreId;
  return {
    ...(typeof active?.id === "number" ? { id: active.id } : {}),
    ...(typeof active?.url === "string" ? { url: active.url } : {}),
    ...(typeof cookieStoreId === "string" && cookieStoreId.length > 0 ? { cookieStoreId } : {}),
    ...(typeof active?.incognito === "boolean" ? { incognito: active.incognito } : {}),
  };
}

function renderActiveDownloads(
  listEl: HTMLUListElement,
  emptyEl: HTMLElement,
  countEl: HTMLElement,
  errorBannerEl: HTMLElement,
  downloads: DownloadItemResponse[],
  onRefresh: () => void
): void {
  countEl.textContent = `${downloads.length} active`;
  listEl.replaceChildren();

  if (downloads.length === 0) {
    listEl.classList.add("hidden");
    emptyEl.classList.remove("hidden");
    return;
  }

  emptyEl.classList.add("hidden");
  listEl.classList.remove("hidden");

  for (const item of downloads) {
    const li = document.createElement("li");
    li.className = "dl-item";

    const top = document.createElement("div");
    top.className = "dl-top";

    const nameEl = document.createElement("p");
    nameEl.className = "dl-name";
    nameEl.textContent = item.filename || item.url;
    nameEl.title = item.filename || item.url;

    const isPaused = item.status === "paused";
    const actionBtn = document.createElement("button");
    actionBtn.type = "button";
    actionBtn.className = "btn btn-compact";
    actionBtn.textContent = isPaused ? "Resume" : "Pause";
    actionBtn.addEventListener("click", async () => {
      actionBtn.disabled = true;
      errorBannerEl.classList.add("hidden");
      try {
        const res = await sendBackgroundMessage({
          kind: "control_download",
          id: item.id,
          action: isPaused ? "resume" : "pause",
        });
        if ("ok" in res && !res.ok) {
          errorBannerEl.textContent = res.error;
          errorBannerEl.classList.remove("hidden");
          actionBtn.disabled = false;
        } else {
          onRefresh();
        }
      } catch (err) {
        errorBannerEl.textContent = err instanceof Error ? err.message : "Download control failed.";
        errorBannerEl.classList.remove("hidden");
        actionBtn.disabled = false;
      }
    });

    top.append(nameEl, actionBtn);

    const pct = progressPercent(item);
    const track = document.createElement("div");
    track.className = "dl-progress-track";
    const fill = document.createElement("div");
    fill.className = "dl-progress-fill";
    fill.style.width = `${pct ?? 0}%`;
    track.append(fill);

    const meta = document.createElement("div");
    meta.className = "dl-meta mono";

    const pctSpan = document.createElement("span");
    pctSpan.textContent =
      pct !== null
        ? isPaused
          ? `Paused ${pct}%`
          : `${pct}%`
        : isPaused
          ? "Paused"
          : formatBytes(item.downloaded_bytes ?? 0);

    const speedSpan = document.createElement("span");
    speedSpan.textContent = isPaused ? "Paused" : formatSpeed(item.speed_bps);

    meta.append(pctSpan, speedSpan);
    li.append(top, track, meta);
    listEl.append(li);
  }
}

function renderMediaList(
  listEl: HTMLUListElement,
  emptyEl: HTMLElement,
  countEl: HTMLElement,
  errorBannerEl: HTMLElement,
  media: DetectedMediaItem[],
  activeTab: ActiveTabInfo,
  canSend: boolean
): void {
  countEl.textContent = `${media.length} ${media.length === 1 ? "link" : "links"}`;
  listEl.replaceChildren();

  if (media.length === 0) {
    listEl.classList.add("hidden");
    emptyEl.classList.remove("hidden");
    return;
  }

  emptyEl.classList.add("hidden");
  listEl.classList.remove("hidden");

  for (const item of media) {
    const li = document.createElement("li");
    li.className = "media-item";

    const info = document.createElement("div");
    info.className = "media-info";

    const title = document.createElement("p");
    title.className = "media-name";
    title.textContent = item.filename;
    title.title = item.url;

    const meta = document.createElement("p");
    meta.className = "media-meta mono";

    const kindSpan = document.createElement("span");
    kindSpan.className = "kind-label";
    kindSpan.textContent = item.kind.toUpperCase();

    const sizeSpan = document.createElement("span");
    sizeSpan.textContent = formatBytes(item.sizeBytes);

    const mimeSpan = document.createElement("span");
    mimeSpan.textContent = item.mimeType;

    meta.append(kindSpan, sizeSpan, mimeSpan);
    info.append(title, meta);

    const actionBtn = document.createElement("button");
    actionBtn.type = "button";
    actionBtn.className = "btn btn-primary btn-block";
    actionBtn.textContent = "Download with LinDM";
    actionBtn.disabled = !canSend;
    if (!canSend) {
      actionBtn.title = "Connect LinDM before sending downloads";
    }

    actionBtn.addEventListener("click", async () => {
      errorBannerEl.classList.add("hidden");
      actionBtn.disabled = true;
      actionBtn.textContent = "Sending to LinDM...";

      try {
        const res = await sendBackgroundMessage({
          kind: "download_media",
          url: item.url,
          filename: item.filename,
          ...(activeTab.url ? { referer: activeTab.url } : {}),
          ...(activeTab.id !== undefined ? { tabId: activeTab.id } : {}),
          ...(activeTab.cookieStoreId ? { cookieStoreId: activeTab.cookieStoreId } : {}),
          ...(activeTab.incognito !== undefined ? { incognito: activeTab.incognito } : {}),
        });
        if ("ok" in res && res.ok) {
          actionBtn.textContent = "Sent to LinDM";
        } else {
          const errText = "error" in res ? res.error : "Could not send download to LinDM.";
          errorBannerEl.textContent = errText;
          errorBannerEl.classList.remove("hidden");
          actionBtn.textContent = "Download with LinDM";
          actionBtn.disabled = false;
        }
      } catch (err) {
        errorBannerEl.textContent =
          err instanceof Error ? err.message : "Extension stopped responding. Try again.";
        errorBannerEl.classList.remove("hidden");
        actionBtn.textContent = "Download with LinDM";
        actionBtn.disabled = false;
      }
    });

    li.append(info, actionBtn);
    listEl.append(li);
  }
}

export async function initPopup(): Promise<void> {
  const pairPanelEl = document.getElementById("pair-panel");
  const pairBtn = document.getElementById("pair-btn") as HTMLButtonElement | null;
  const pairPendingEl = document.getElementById("pair-pending");
  const pairCodeEl = document.getElementById("pair-code");
  const pairStatusNoteEl = document.getElementById("pair-status-note");

  const statusEl = document.getElementById("daemon-status");
  const endpointEl = document.getElementById("daemon-endpoint");
  const toggleEl = document.getElementById("toggle-enabled") as HTMLInputElement | null;
  const instantCaptureBtn = document.getElementById(
    "instant-capture-btn"
  ) as HTMLButtonElement | null;
  const refreshBtn = document.getElementById("refresh-btn") as HTMLButtonElement | null;
  const optionsBtn = document.getElementById("open-options-btn") as HTMLButtonElement | null;
  const errorBannerEl = document.getElementById("error-banner");
  const updateNoticeEl = document.getElementById("desktop-update-notice");
  const offlinePanelEl = document.getElementById("offline-panel");

  const downloadsPanelEl = document.getElementById("downloads-panel");
  const downloadsCountEl = document.getElementById("downloads-count");
  const downloadsEmptyEl = document.getElementById("downloads-empty");
  const downloadsListEl = document.getElementById("downloads-list") as HTMLUListElement | null;

  const mediaLoadingEl = document.getElementById("media-loading");
  const mediaEmptyEl = document.getElementById("media-empty");
  const mediaErrorEl = document.getElementById("media-error");
  const mediaListEl = document.getElementById("media-list") as HTMLUListElement | null;
  const mediaCountEl = document.getElementById("media-count");
  const handoffCountEl = document.getElementById("handoff-count");
  const filterSummaryEl = document.getElementById("filter-summary");

  if (
    !pairPanelEl ||
    !pairBtn ||
    !pairPendingEl ||
    !pairCodeEl ||
    !pairStatusNoteEl ||
    !statusEl ||
    !endpointEl ||
    !toggleEl ||
    !refreshBtn ||
    !optionsBtn ||
    !errorBannerEl ||
    !offlinePanelEl ||
    !downloadsPanelEl ||
    !downloadsCountEl ||
    !downloadsEmptyEl ||
    !downloadsListEl ||
    !mediaLoadingEl ||
    !mediaEmptyEl ||
    !mediaErrorEl ||
    !mediaListEl ||
    !mediaCountEl ||
    !handoffCountEl ||
    !filterSummaryEl
  ) {
    return;
  }

  let currentTab: ActiveTabInfo = {};
  let pairPollTimer: ReturnType<typeof setTimeout> | null = null;
  let pairPollCode: string | null = null;
  let pairPollInFlight = false;
  let downloadsRefreshTimer: ReturnType<typeof setInterval> | null = null;

  const stopPairingPoll = (): void => {
    if (pairPollTimer !== null) {
      clearTimeout(pairPollTimer);
      pairPollTimer = null;
    }
    pairPollCode = null;
  };

  const stopDownloadsRefresh = (): void => {
    if (downloadsRefreshTimer !== null) {
      clearInterval(downloadsRefreshTimer);
      downloadsRefreshTimer = null;
    }
  };

  window.addEventListener("unload", () => {
    stopPairingPoll();
    stopDownloadsRefresh();
  });

  const scheduleNextPairPoll = (code: string): void => {
    if (pairPollCode !== code || pairPollTimer !== null) {
      return;
    }
    pairPollTimer = setTimeout(() => {
      pairPollTimer = null;
      void runPairPollTick(code);
    }, 1000);
  };

  const runPairPollTick = async (code: string): Promise<void> => {
    if (pairPollCode !== code || pairPollInFlight) {
      return;
    }
    pairPollInFlight = true;
    try {
      const res = (await sendBackgroundMessage({ kind: "poll_pairing" })) as PairingPollOutcome;
      if (pairPollCode !== code) {
        return;
      }
      if (!res.ok) {
        pairStatusNoteEl.textContent = "Waiting for approval... (retrying)";
        scheduleNextPairPoll(code);
        return;
      }
      if (res.status === "approved") {
        stopPairingPoll();
        await loadState(false);
      } else if (res.status === "denied") {
        stopPairingPoll();
        pairBtn.classList.remove("hidden");
        pairBtn.disabled = false;
        pairPendingEl.classList.add("hidden");
        errorBannerEl.textContent = "Connection was denied in LinDM.";
        errorBannerEl.classList.remove("hidden");
      } else if (res.status === "expired") {
        stopPairingPoll();
        pairBtn.classList.remove("hidden");
        pairBtn.disabled = false;
        pairPendingEl.classList.add("hidden");
        errorBannerEl.textContent = "Code expired. Click Connect to LinDM to try again.";
        errorBannerEl.classList.remove("hidden");
      } else {
        pairStatusNoteEl.textContent = "Waiting for approval...";
        scheduleNextPairPoll(code);
      }
    } catch {
      if (pairPollCode === code) {
        pairStatusNoteEl.textContent = "Waiting for approval... (retrying)";
        scheduleNextPairPoll(code);
      }
    } finally {
      pairPollInFlight = false;
    }
  };

  const startPairingPoll = (code: string): void => {
    pairPanelEl.classList.remove("hidden");
    pairBtn.classList.add("hidden");
    pairPendingEl.classList.remove("hidden");
    pairCodeEl.textContent = code;
    pairStatusNoteEl.textContent = "Waiting for approval...";

    if (pairPollCode === code && (pairPollTimer !== null || pairPollInFlight)) {
      return;
    }
    stopPairingPoll();
    pairPollCode = code;
    scheduleNextPairPoll(code);
  };

  const applySnapshot = (snapshot: PopupStateSnapshot): void => {
    const reachable = snapshot.session.daemonReachable;
    const connected = reachable && snapshot.authValid && snapshot.settings.authToken.length > 0;

    if (!reachable) {
      statusEl.dataset["state"] = "offline";
      statusEl.textContent = "LinDM Offline";
    } else if (!connected) {
      statusEl.dataset["state"] = "pair_needed";
      statusEl.textContent = "Not Connected";
    } else {
      statusEl.dataset["state"] = "connected";
      statusEl.textContent = "Connected";
    }

    endpointEl.textContent = `127.0.0.1:${snapshot.settings.daemonPort}`;
    toggleEl.checked = snapshot.settings.enabled;
    toggleEl.disabled = false;
    handoffCountEl.textContent = String(snapshot.session.activeHandoffs.length);
    filterSummaryEl.textContent = `${snapshot.settings.extensions.length} file types`;
    offlinePanelEl.classList.toggle("hidden", reachable);

    const extensionVersion = getExtensionApi()?.runtime?.getManifest?.()?.version ?? null;
    const showDesktopUpdate =
      reachable && isExtensionNewerThanDaemon(extensionVersion, snapshot.session.daemonVersion);
    updateNoticeEl?.classList.toggle("hidden", !showDesktopUpdate);

    if (reachable && !connected) {
      pairPanelEl.classList.remove("hidden");
      if (snapshot.session.pendingPairing) {
        startPairingPoll(snapshot.session.pendingPairing.code);
      } else {
        stopPairingPoll();
        pairBtn.classList.remove("hidden");
        pairBtn.disabled = false;
        pairPendingEl.classList.add("hidden");
      }
    } else {
      stopPairingPoll();
      pairPanelEl.classList.add("hidden");
    }

    if (connected) {
      downloadsPanelEl.classList.remove("hidden");
      renderActiveDownloads(
        downloadsListEl,
        downloadsEmptyEl,
        downloadsCountEl,
        errorBannerEl,
        snapshot.downloads,
        () => {
          void loadState(false);
        }
      );

      const hasDownloading = snapshot.downloads.some((d) => d.status === "downloading");
      if (hasDownloading && downloadsRefreshTimer === null) {
        downloadsRefreshTimer = setInterval(() => {
          void loadState(false);
        }, 1000);
      } else if (!hasDownloading) {
        stopDownloadsRefresh();
      }
    } else {
      stopDownloadsRefresh();
      downloadsPanelEl.classList.add("hidden");
    }

    if (snapshot.session.lastError) {
      errorBannerEl.textContent = snapshot.session.lastError;
      errorBannerEl.classList.remove("hidden");
    } else {
      errorBannerEl.classList.add("hidden");
    }

    mediaLoadingEl.classList.add("hidden");
    mediaErrorEl.classList.add("hidden");
    renderMediaList(
      mediaListEl,
      mediaEmptyEl,
      mediaCountEl,
      errorBannerEl,
      snapshot.media,
      currentTab,
      connected
    );
  };

  const loadState = async (showSpinner = true): Promise<void> => {
    if (showSpinner) {
      refreshBtn.disabled = true;
      statusEl.dataset["state"] = "checking";
      statusEl.textContent = "Checking...";
      mediaLoadingEl.classList.remove("hidden");
      mediaEmptyEl.classList.add("hidden");
      mediaErrorEl.classList.add("hidden");
      mediaListEl.classList.add("hidden");
    }

    try {
      const tab = await getActiveTabInfo();
      currentTab = tab;
      const response = snapshotOrThrow(
        await sendBackgroundMessage({
          kind: "get_popup_state",
          ...(tab.id !== undefined ? { tabId: tab.id } : {}),
        })
      );
      applySnapshot(response);
    } catch (err) {
      statusEl.dataset["state"] = "offline";
      statusEl.textContent = "LinDM Offline";
      offlinePanelEl.classList.remove("hidden");
      mediaLoadingEl.classList.add("hidden");
      mediaErrorEl.textContent =
        err instanceof Error ? err.message : "Could not load extension state.";
      mediaErrorEl.classList.remove("hidden");
    } finally {
      if (showSpinner) {
        refreshBtn.disabled = false;
      }
    }
  };

  pairBtn.addEventListener("click", async () => {
    errorBannerEl.classList.add("hidden");
    pairBtn.disabled = true;
    pairBtn.textContent = "Connecting...";

    try {
      const res = (await sendBackgroundMessage({ kind: "start_pairing" })) as PairingPollOutcome;
      if (res.ok && res.status === "pending") {
        pairBtn.textContent = "Connect to LinDM";
        startPairingPoll(res.code);
      } else if (res.ok && res.status === "approved") {
        pairBtn.textContent = "Connect to LinDM";
        await loadState(true);
      } else {
        errorBannerEl.textContent =
          "error" in res ? res.error : "Could not connect to LinDM.";
        errorBannerEl.classList.remove("hidden");
        pairBtn.textContent = "Connect to LinDM";
        pairBtn.disabled = false;
      }
    } catch (err) {
      errorBannerEl.textContent =
        err instanceof Error ? err.message : "Could not connect to LinDM.";
      errorBannerEl.classList.remove("hidden");
      pairBtn.textContent = "Connect to LinDM";
      pairBtn.disabled = false;
    }
  });

  toggleEl.addEventListener("change", async () => {
    const desired = toggleEl.checked;
    toggleEl.disabled = true;
    try {
      const snapshot = snapshotOrThrow(
        await sendBackgroundMessage({
          kind: "set_enabled",
          enabled: desired,
        })
      );
      applySnapshot(snapshot);
    } catch (err) {
      toggleEl.checked = !desired;
      errorBannerEl.textContent =
        err instanceof Error ? err.message : "Could not update download setting.";
      errorBannerEl.classList.remove("hidden");
    } finally {
      toggleEl.disabled = false;
    }
  });

  refreshBtn.addEventListener("click", () => {
    void loadState(true);
  });

  optionsBtn.addEventListener("click", () => {
    const api = getExtensionApi();
    if (api?.runtime?.openOptionsPage) {
      void api.runtime.openOptionsPage();
    } else {
      window.open("options.html", "_blank", "noopener");
    }
  });

  if (
    instantCaptureBtn &&
    typeof __LINDM_TARGET__ !== "undefined" &&
    __LINDM_TARGET__ === "firefox"
  ) {
    const api = getExtensionApi();
    const allUrlsOrigin = { origins: ["<all_urls>"] };
    if (api?.permissions?.contains && api.permissions.request) {
      void api.permissions
        .contains(allUrlsOrigin)
        .then((granted) => {
          instantCaptureBtn.classList.toggle("hidden", granted);
        })
        .catch(() => {});

      instantCaptureBtn.addEventListener("click", async () => {
        instantCaptureBtn.disabled = true;
        try {
          const granted = await api.permissions.request(allUrlsOrigin);
          if (granted) {
            instantCaptureBtn.classList.add("hidden");
          }
        } catch {

        } finally {
          instantCaptureBtn.disabled = false;
        }
      });
    }
  }

  await loadState(true);
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", () => {
    void initPopup();
  });
}
