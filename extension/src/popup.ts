import type {
  ExtensionMessageResponse,
  PairingPollOutcome,
  PopupStateSnapshot,
} from "./background.js";
import {
  el,
  getExtensionApi,
  queryRequiredIds,
  sendExtensionMessage,
  unwrapMessageResponse,
  type DownloadItemResponse,
} from "./messaging.js";
import type { DetectedMediaItem } from "./storage.js";

export function parseSemver(raw: string | null | undefined): [number, number, number] | null {
  const match = /^v?(\d+)\.(\d+)\.(\d+)$/.exec(raw?.trim() ?? "");
  return match ? [Number(match[1]), Number(match[2]), Number(match[3])] : null;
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

function setErrorBanner(errorBannerEl: HTMLElement, message: string | null): void {
  if (message) {
    errorBannerEl.textContent = message;
    errorBannerEl.classList.remove("hidden");
  } else {
    errorBannerEl.classList.add("hidden");
  }
}

interface ActiveTabInfo {
  id?: number | undefined;
  url?: string | undefined;
  cookieStoreId?: string | undefined;
  incognito?: boolean | undefined;
}

async function getActiveTabInfo(): Promise<ActiveTabInfo> {
  const api = getExtensionApi();
  if (!api?.tabs?.query) {
    return {};
  }
  const active = (await api.tabs.query({ active: true, currentWindow: true }))[0];
  const rawStoreId = (active as { cookieStoreId?: unknown } | undefined)?.cookieStoreId;
  return {
    id: typeof active?.id === "number" ? active.id : undefined,
    url: typeof active?.url === "string" ? active.url : undefined,
    cookieStoreId: typeof rawStoreId === "string" && rawStoreId.length > 0 ? rawStoreId : undefined,
    incognito: typeof active?.incognito === "boolean" ? active.incognito : undefined,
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
  listEl.classList.toggle("hidden", downloads.length === 0);
  emptyEl.classList.toggle("hidden", downloads.length > 0);
  if (downloads.length === 0) {
    return;
  }

  for (const item of downloads) {
    const isPaused = item.status === "paused";
    const actionBtn = el("button", {
      type: "button",
      className: "btn btn-compact",
      text: isPaused ? "Resume" : "Pause",
    });
    actionBtn.addEventListener("click", async () => {
      actionBtn.disabled = true;
      setErrorBanner(errorBannerEl, null);
      try {
        const res = await sendExtensionMessage<ExtensionMessageResponse>({
          kind: "control_download",
          id: item.id,
          action: isPaused ? "resume" : "pause",
        });
        if ("ok" in res && !res.ok) {
          setErrorBanner(errorBannerEl, res.error);
          actionBtn.disabled = false;
        } else {
          onRefresh();
        }
      } catch (err) {
        setErrorBanner(errorBannerEl, err instanceof Error ? err.message : "Download control failed.");
        actionBtn.disabled = false;
      }
    });

    const pct = progressPercent(item);
    const fill = el("div", { className: "dl-progress-fill" });
    fill.style.width = `${pct ?? 0}%`;

    const pctText =
      pct !== null
        ? isPaused
          ? `Paused ${pct}%`
          : `${pct}%`
        : isPaused
          ? "Paused"
          : formatBytes(item.downloaded_bytes ?? 0);

    const displayName = item.filename || item.url;
    listEl.append(
      el(
        "li",
        { className: "dl-item" },
        el(
          "div",
          { className: "dl-top" },
          el("p", { className: "dl-name", text: displayName, title: displayName }),
          actionBtn
        ),
        el("div", { className: "dl-progress-track" }, fill),
        el(
          "div",
          { className: "dl-meta mono" },
          el("span", { text: pctText }),
          el("span", { text: isPaused ? "Paused" : formatSpeed(item.speed_bps) })
        )
      )
    );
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
  listEl.classList.toggle("hidden", media.length === 0);
  emptyEl.classList.toggle("hidden", media.length > 0);
  if (media.length === 0) {
    return;
  }

  for (const item of media) {
    const actionBtn = el("button", {
      type: "button",
      className: "btn btn-primary btn-block",
      text: "Download with LinDM",
      disabled: !canSend,
      title: canSend ? undefined : "Connect LinDM before sending downloads",
    });

    actionBtn.addEventListener("click", async () => {
      setErrorBanner(errorBannerEl, null);
      actionBtn.disabled = true;
      actionBtn.textContent = "Sending to LinDM...";

      try {
        const res = await sendExtensionMessage<ExtensionMessageResponse>({
          kind: "download_media",
          url: item.url,
          filename: item.filename,
          referer: activeTab.url,
          tabId: activeTab.id,
          cookieStoreId: activeTab.cookieStoreId,
          incognito: activeTab.incognito,
        });
        if ("ok" in res && res.ok) {
          actionBtn.textContent = "Sent to LinDM";
        } else {
          setErrorBanner(
            errorBannerEl,
            "error" in res ? res.error : "Could not send download to LinDM."
          );
          actionBtn.textContent = "Download with LinDM";
          actionBtn.disabled = false;
        }
      } catch (err) {
        setErrorBanner(
          errorBannerEl,
          err instanceof Error ? err.message : "Extension stopped responding. Try again."
        );
        actionBtn.textContent = "Download with LinDM";
        actionBtn.disabled = false;
      }
    });

    listEl.append(
      el(
        "li",
        { className: "media-item" },
        el(
          "div",
          { className: "media-info" },
          el("p", { className: "media-name", text: item.filename, title: item.url }),
          el(
            "p",
            { className: "media-meta mono" },
            el("span", { className: "kind-label", text: item.kind.toUpperCase() }),
            el("span", { text: formatBytes(item.sizeBytes) }),
            el("span", { text: item.mimeType })
          )
        ),
        actionBtn
      )
    );
  }
}

export async function initPopup(): Promise<void> {
  const dom = queryRequiredIds<{
    pairPanelEl: HTMLElement;
    pairBtn: HTMLButtonElement;
    pairPendingEl: HTMLElement;
    pairCodeEl: HTMLElement;
    pairStatusNoteEl: HTMLElement;
    statusEl: HTMLElement;
    endpointEl: HTMLElement;
    toggleEl: HTMLInputElement;
    refreshBtn: HTMLButtonElement;
    optionsBtn: HTMLButtonElement;
    errorBannerEl: HTMLElement;
    offlinePanelEl: HTMLElement;
    downloadsPanelEl: HTMLElement;
    downloadsCountEl: HTMLElement;
    downloadsEmptyEl: HTMLElement;
    downloadsListEl: HTMLUListElement;
    mediaLoadingEl: HTMLElement;
    mediaEmptyEl: HTMLElement;
    mediaErrorEl: HTMLElement;
    mediaListEl: HTMLUListElement;
    mediaCountEl: HTMLElement;
    handoffCountEl: HTMLElement;
    filterSummaryEl: HTMLElement;
  }>({
    pairPanelEl: "pair-panel",
    pairBtn: "pair-btn",
    pairPendingEl: "pair-pending",
    pairCodeEl: "pair-code",
    pairStatusNoteEl: "pair-status-note",
    statusEl: "daemon-status",
    endpointEl: "daemon-endpoint",
    toggleEl: "toggle-enabled",
    refreshBtn: "refresh-btn",
    optionsBtn: "open-options-btn",
    errorBannerEl: "error-banner",
    offlinePanelEl: "offline-panel",
    downloadsPanelEl: "downloads-panel",
    downloadsCountEl: "downloads-count",
    downloadsEmptyEl: "downloads-empty",
    downloadsListEl: "downloads-list",
    mediaLoadingEl: "media-loading",
    mediaEmptyEl: "media-empty",
    mediaErrorEl: "media-error",
    mediaListEl: "media-list",
    mediaCountEl: "media-count",
    handoffCountEl: "handoff-count",
    filterSummaryEl: "filter-summary",
  });
  if (!dom) {
    return;
  }
  const {
    pairPanelEl,
    pairBtn,
    pairPendingEl,
    pairCodeEl,
    pairStatusNoteEl,
    statusEl,
    endpointEl,
    toggleEl,
    refreshBtn,
    optionsBtn,
    errorBannerEl,
    offlinePanelEl,
    downloadsPanelEl,
    downloadsCountEl,
    downloadsEmptyEl,
    downloadsListEl,
    mediaLoadingEl,
    mediaEmptyEl,
    mediaErrorEl,
    mediaListEl,
    mediaCountEl,
    handoffCountEl,
    filterSummaryEl,
  } = dom;
  const instantCaptureBtn = document.getElementById("instant-capture-btn") as HTMLButtonElement | null;
  const updateNoticeEl = document.getElementById("desktop-update-notice");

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

  const resetPairPanel = (errorMessage?: string): void => {
    stopPairingPoll();
    pairBtn.classList.remove("hidden");
    pairBtn.disabled = false;
    pairBtn.textContent = "Connect to LinDM";
    pairPendingEl.classList.add("hidden");
    if (errorMessage) {
      setErrorBanner(errorBannerEl, errorMessage);
    }
  };

  const runPairPollTick = async (code: string): Promise<void> => {
    if (pairPollCode !== code || pairPollInFlight) {
      return;
    }
    pairPollInFlight = true;
    try {
      const res = await sendExtensionMessage<PairingPollOutcome>({ kind: "poll_pairing" });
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
        resetPairPanel("Connection was denied in LinDM.");
      } else if (res.status === "expired") {
        resetPairPanel("Code expired. Click Connect to LinDM to try again.");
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
        resetPairPanel();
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

    setErrorBanner(errorBannerEl, snapshot.session.lastError);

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
      const response = unwrapMessageResponse<PopupStateSnapshot>(
        await sendExtensionMessage({ kind: "get_popup_state", tabId: tab.id }),
        "Could not load extension state."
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
    setErrorBanner(errorBannerEl, null);
    pairBtn.disabled = true;
    pairBtn.textContent = "Connecting...";

    try {
      const res = await sendExtensionMessage<PairingPollOutcome>({ kind: "start_pairing" });
      if (res.ok && res.status === "pending") {
        pairBtn.textContent = "Connect to LinDM";
        startPairingPoll(res.code);
      } else if (res.ok && res.status === "approved") {
        pairBtn.textContent = "Connect to LinDM";
        await loadState(true);
      } else {
        resetPairPanel("error" in res ? res.error : "Could not connect to LinDM.");
      }
    } catch (err) {
      resetPairPanel(err instanceof Error ? err.message : "Could not connect to LinDM.");
    }
  });

  toggleEl.addEventListener("change", async () => {
    const desired = toggleEl.checked;
    toggleEl.disabled = true;
    try {
      const snapshot = unwrapMessageResponse<PopupStateSnapshot>(
        await sendExtensionMessage({ kind: "set_enabled", enabled: desired }),
        "Could not load extension state."
      );
      applySnapshot(snapshot);
    } catch (err) {
      toggleEl.checked = !desired;
      setErrorBanner(
        errorBannerEl,
        err instanceof Error ? err.message : "Could not update download setting."
      );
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
