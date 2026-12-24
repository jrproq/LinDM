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

interface DownloadRowRefs {
  li: HTMLLIElement;
  nameEl: HTMLParagraphElement;
  actionBtn: HTMLButtonElement;
  progressEl: HTMLProgressElement;
  pctEl: HTMLSpanElement;
  speedEl: HTMLSpanElement;
  action: "pause" | "resume";
  inFlight: boolean;
}

interface MediaRowRefs {
  li: HTMLLIElement;
  nameEl: HTMLParagraphElement;
  kindEl: HTMLSpanElement;
  sizeEl: HTMLSpanElement;
  mimeEl: HTMLSpanElement;
  actionBtn: HTMLButtonElement;
  item: DetectedMediaItem;
  sending: boolean;
  sent: boolean;
}

function syncListOrder(listEl: HTMLUListElement, orderedNodes: readonly HTMLLIElement[]): void {
  orderedNodes.forEach((node, idx) => {
    const currentAtIdx = listEl.children[idx] ?? null;
    if (currentAtIdx !== node) {
      listEl.insertBefore(node, currentAtIdx);
    }
  });
}

function renderActiveDownloads(
  listEl: HTMLUListElement,
  emptyEl: HTMLElement,
  countEl: HTMLElement,
  rows: Map<string, DownloadRowRefs>,
  downloads: DownloadItemResponse[],
  onTransientError: (message: string | null) => void,
  onRefresh: () => void
): void {
  countEl.textContent = `${downloads.length} active`;
  listEl.classList.toggle("hidden", downloads.length === 0);
  emptyEl.classList.toggle("hidden", downloads.length > 0);

  const nextIds = new Set(downloads.map((d) => d.id));
  for (const [id, row] of rows) {
    if (!nextIds.has(id)) {
      row.li.remove();
      rows.delete(id);
    }
  }
  if (downloads.length === 0) {
    return;
  }

  const orderedNodes: HTMLLIElement[] = [];
  for (const item of downloads) {
    const isPaused = item.status === "paused";
    const isQueued = item.status === "queued";
    const displayName = item.filename || item.url;
    const pct = progressPercent(item);
    const pctText =
      pct !== null
        ? isPaused
          ? `Paused ${pct}%`
          : `${pct}%`
        : formatBytes(item.downloaded_bytes ?? 0);
    const speedText = isPaused ? "Paused" : isQueued ? "Queued" : formatSpeed(item.speed_bps);

    let row = rows.get(item.id);
    if (!row) {
      const nameEl = el("p", { className: "dl-name", text: displayName, title: displayName });
      const actionBtn = el("button", {
        type: "button",
        className: "btn btn-compact",
        text: isPaused ? "Resume" : "Pause",
      });
      const progressEl = el("progress", { className: "dl-progress" });
      progressEl.setAttribute("max", "100");
      const pctEl = el("span", { text: pctText });
      const speedEl = el("span", { text: speedText });
      const li = el(
        "li",
        { className: "dl-item" },
        el("div", { className: "dl-top" }, nameEl, actionBtn),
        progressEl,
        el("div", { className: "dl-meta mono" }, pctEl, speedEl)
      );
      li.dataset["downloadId"] = item.id;

      const createdRow: DownloadRowRefs = {
        li,
        nameEl,
        actionBtn,
        progressEl,
        pctEl,
        speedEl,
        action: isPaused ? "resume" : "pause",
        inFlight: false,
      };
      actionBtn.addEventListener("click", async () => {
        createdRow.inFlight = true;
        actionBtn.disabled = true;
        onTransientError(null);
        try {
          const res = await sendExtensionMessage<ExtensionMessageResponse>({
            kind: "control_download",
            id: item.id,
            action: createdRow.action,
          });
          if ("ok" in res && !res.ok) {
            onTransientError(res.error);
          } else {
            onRefresh();
          }
        } catch (err) {
          onTransientError(err instanceof Error ? err.message : "Download control failed.");
        } finally {
          createdRow.inFlight = false;
          actionBtn.disabled = false;
        }
      });

      rows.set(item.id, createdRow);
      row = createdRow;
    }

    row.action = isPaused ? "resume" : "pause";
    if (row.nameEl.textContent !== displayName) {
      row.nameEl.textContent = displayName;
    }
    if (row.nameEl.title !== displayName) {
      row.nameEl.title = displayName;
    }
    const btnLabel = isPaused ? "Resume" : "Pause";
    if (row.actionBtn.textContent !== btnLabel) {
      row.actionBtn.textContent = btnLabel;
    }
    row.actionBtn.setAttribute("aria-label", `${btnLabel} ${displayName}`);
    if (!row.inFlight) {
      row.actionBtn.disabled = false;
    }

    row.progressEl.setAttribute("aria-label", `Progress for ${displayName}`);
    if (pct !== null) {
      row.progressEl.setAttribute("value", String(pct));
    } else {
      row.progressEl.removeAttribute("value");
    }
    row.pctEl.textContent = pctText;
    row.speedEl.textContent = speedText;

    orderedNodes.push(row.li);
  }
  syncListOrder(listEl, orderedNodes);
}

function renderMediaList(
  listEl: HTMLUListElement,
  emptyEl: HTMLElement,
  connectNoteEl: HTMLElement,
  countEl: HTMLElement,
  rows: Map<string, MediaRowRefs>,
  media: DetectedMediaItem[],
  getActiveTab: () => ActiveTabInfo,
  canSend: boolean,
  onTransientError: (message: string | null) => void,
  onRefresh: () => void
): void {
  countEl.textContent = `${media.length} ${media.length === 1 ? "link" : "links"}`;
  listEl.classList.toggle("hidden", media.length === 0);
  emptyEl.classList.toggle("hidden", media.length > 0);
  connectNoteEl.classList.toggle("hidden", media.length === 0 || canSend);

  const nextUrls = new Set(media.map((m) => m.url));
  for (const [url, row] of rows) {
    if (!nextUrls.has(url)) {
      row.li.remove();
      rows.delete(url);
    }
  }
  if (media.length === 0) {
    return;
  }

  const orderedNodes: HTMLLIElement[] = [];
  for (const item of media) {
    let row = rows.get(item.url);
    if (!row) {
      const nameEl = el("p", { className: "media-name", text: item.filename, title: item.url });
      const kindEl = el("span", { className: "kind-label", text: item.kind.toUpperCase() });
      const sizeEl = el("span", { text: formatBytes(item.sizeBytes) });
      const mimeEl = el("span", { text: item.mimeType });
      const actionBtn = el("button", {
        type: "button",
        className: "btn btn-primary btn-block",
        text: "Download with LinDM",
      });
      const li = el(
        "li",
        { className: "media-item" },
        el("div", { className: "media-info" }, nameEl, el("p", { className: "media-meta mono" }, kindEl, sizeEl, mimeEl)),
        actionBtn
      );

      const createdRow: MediaRowRefs = {
        li,
        nameEl,
        kindEl,
        sizeEl,
        mimeEl,
        actionBtn,
        item,
        sending: false,
        sent: false,
      };
      actionBtn.addEventListener("click", async () => {
        onTransientError(null);
        createdRow.sending = true;
        actionBtn.disabled = true;
        actionBtn.textContent = "Sending to LinDM...";

        const activeTab = getActiveTab();
        try {
          const res = await sendExtensionMessage<ExtensionMessageResponse>({
            kind: "download_media",
            url: createdRow.item.url,
            filename: createdRow.item.filename,
            referer: activeTab.url,
            tabId: activeTab.id,
            cookieStoreId: activeTab.cookieStoreId,
            incognito: activeTab.incognito,
          });
          if ("ok" in res && res.ok) {
            createdRow.sent = true;
            actionBtn.textContent = "Sent to LinDM";
            onRefresh();
          } else {
            onTransientError(
              "error" in res ? res.error : "Could not send download to LinDM."
            );
            actionBtn.textContent = "Download with LinDM";
            actionBtn.disabled = false;
          }
        } catch (err) {
          onTransientError(
            err instanceof Error ? err.message : "Extension stopped responding. Try again."
          );
          actionBtn.textContent = "Download with LinDM";
          actionBtn.disabled = false;
        } finally {
          createdRow.sending = false;
        }
      });

      rows.set(item.url, createdRow);
      row = createdRow;
    }

    row.item = item;
    if (row.nameEl.textContent !== item.filename) {
      row.nameEl.textContent = item.filename;
    }
    row.nameEl.title = item.url;
    row.kindEl.textContent = item.kind.toUpperCase();
    row.sizeEl.textContent = formatBytes(item.sizeBytes);
    row.mimeEl.textContent = item.mimeType;
    row.actionBtn.setAttribute("aria-label", `Download ${item.filename}`);
    if (canSend) {
      row.actionBtn.removeAttribute("aria-describedby");
    } else {
      row.actionBtn.setAttribute("aria-describedby", "media-connect-note");
    }
    if (!row.sending && !row.sent) {
      row.actionBtn.textContent = "Download with LinDM";
      row.actionBtn.disabled = !canSend;
    } else {
      row.actionBtn.disabled = true;
    }

    orderedNodes.push(row.li);
  }
  syncListOrder(listEl, orderedNodes);
}

export async function initPopup(): Promise<void> {
  const dom = queryRequiredIds<{
    pairPanelEl: HTMLElement;
    pairBtn: HTMLButtonElement;
    pairPendingEl: HTMLElement;
    pairCodeEl: HTMLElement;
    pairStatusNoteEl: HTMLElement;
    statusEl: HTMLElement;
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
    mediaConnectNoteEl: HTMLElement;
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
    mediaConnectNoteEl: "media-connect-note",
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
    mediaConnectNoteEl,
    mediaListEl,
    mediaCountEl,
    handoffCountEl,
    filterSummaryEl,
  } = dom;
  const updateNoticeEl = document.getElementById("desktop-update-notice");

  let currentTab: ActiveTabInfo = {};
  let pairPollTimer: ReturnType<typeof setTimeout> | null = null;
  let pairPollCode: string | null = null;
  let pairPollInFlight = false;
  let downloadsRefreshTimer: ReturnType<typeof setTimeout> | null = null;
  let stateLoadInFlight = false;
  let stateLoadSeq = 0;
  let unloaded = false;
  let transientError: string | null = null;
  const downloadRows = new Map<string, DownloadRowRefs>();
  const mediaRows = new Map<string, MediaRowRefs>();

  const setTransientError = (message: string | null): void => {
    transientError = message;
    setErrorBanner(errorBannerEl, message);
  };

  const stopPairingPoll = (): void => {
    if (pairPollTimer !== null) {
      clearTimeout(pairPollTimer);
      pairPollTimer = null;
    }
    pairPollCode = null;
  };

  const stopDownloadsRefresh = (): void => {
    if (downloadsRefreshTimer !== null) {
      clearTimeout(downloadsRefreshTimer);
      downloadsRefreshTimer = null;
    }
  };

  const scheduleDownloadsRefresh = (): void => {
    if (unloaded || downloadsRefreshTimer !== null) {
      return;
    }
    downloadsRefreshTimer = setTimeout(() => {
      downloadsRefreshTimer = null;
      void loadState(false);
    }, 1000);
  };

  window.addEventListener("unload", () => {
    unloaded = true;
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
      setTransientError(errorMessage);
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
        downloadRows,
        snapshot.downloads,
        setTransientError,
        () => {
          void loadState(false);
        }
      );

      const hasActiveTransfers = snapshot.downloads.some(
        (d) => d.status === "downloading" || d.status === "queued"
      );
      if (hasActiveTransfers) {
        scheduleDownloadsRefresh();
      } else {
        stopDownloadsRefresh();
      }
    } else {
      stopDownloadsRefresh();
      downloadsPanelEl.classList.add("hidden");
      downloadsListEl.replaceChildren();
      downloadRows.clear();
      downloadsCountEl.textContent = "0 active";
    }

    setErrorBanner(errorBannerEl, snapshot.session.lastError ?? transientError);

    mediaLoadingEl.classList.add("hidden");
    mediaErrorEl.classList.add("hidden");
    renderMediaList(
      mediaListEl,
      mediaEmptyEl,
      mediaConnectNoteEl,
      mediaCountEl,
      mediaRows,
      snapshot.media,
      () => currentTab,
      connected,
      setTransientError,
      () => {
        void loadState(false);
      }
    );
  };

  const loadState = async (showSpinner = true): Promise<void> => {
    if (stateLoadInFlight && !showSpinner) {
      return;
    }
    const seq = ++stateLoadSeq;
    stateLoadInFlight = true;
    stopDownloadsRefresh();
    if (showSpinner) {
      setTransientError(null);
      refreshBtn.disabled = true;
      statusEl.dataset["state"] = "checking";
      statusEl.textContent = "Checking...";
      mediaLoadingEl.classList.remove("hidden");
      mediaEmptyEl.classList.add("hidden");
      mediaErrorEl.classList.add("hidden");
      mediaConnectNoteEl.classList.add("hidden");
      mediaListEl.classList.add("hidden");
    }

    try {
      const tab = await getActiveTabInfo();
      currentTab = tab;
      const response = unwrapMessageResponse<PopupStateSnapshot>(
        await sendExtensionMessage({ kind: "get_popup_state", tabId: tab.id }),
        "Could not load extension state."
      );
      if (!unloaded && seq === stateLoadSeq) {
        applySnapshot(response);
      }
    } catch (err) {
      if (seq !== stateLoadSeq) {
        return;
      }
      stopPairingPoll();
      stopDownloadsRefresh();
      setTransientError(null);
      statusEl.dataset["state"] = "offline";
      statusEl.textContent = "LinDM Offline";
      pairPanelEl.classList.add("hidden");
      offlinePanelEl.classList.remove("hidden");
      downloadsPanelEl.classList.add("hidden");
      downloadsListEl.replaceChildren();
      downloadRows.clear();
      downloadsCountEl.textContent = "0 active";
      mediaLoadingEl.classList.add("hidden");
      mediaConnectNoteEl.classList.add("hidden");
      mediaListEl.classList.add("hidden");
      mediaListEl.replaceChildren();
      mediaRows.clear();
      mediaEmptyEl.classList.add("hidden");
      mediaCountEl.textContent = "0 links";
      mediaErrorEl.textContent =
        err instanceof Error ? err.message : "Could not load extension state.";
      mediaErrorEl.classList.remove("hidden");
    } finally {
      if (seq === stateLoadSeq) {
        stateLoadInFlight = false;
        if (showSpinner) {
          refreshBtn.disabled = false;
        }
      }
    }
  };

  pairBtn.addEventListener("click", async () => {
    setTransientError(null);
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
    const seq = ++stateLoadSeq;
    toggleEl.disabled = true;
    setTransientError(null);
    try {
      const snapshot = unwrapMessageResponse<PopupStateSnapshot>(
        await sendExtensionMessage({ kind: "set_enabled", enabled: desired }),
        "Could not load extension state."
      );
      if (seq !== stateLoadSeq) {
        return;
      }
      applySnapshot(snapshot);
    } catch (err) {
      if (seq !== stateLoadSeq) {
        return;
      }
      toggleEl.checked = !desired;
      setTransientError(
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

  await loadState(true);
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", () => {
    void initPopup();
  });
}
