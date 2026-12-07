import type { ExtensionMessageResponse, PopupStateSnapshot } from "./background.js";
import type { ExtensionMessage } from "./messaging.js";
import type { DetectedMediaItem } from "./storage.js";

function getExtensionApi(): typeof chrome | undefined {
  const g = globalThis as typeof globalThis & { browser?: typeof chrome; chrome?: typeof chrome };
  return g.browser ?? g.chrome;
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

async function sendBackgroundMessage(message: ExtensionMessage): Promise<ExtensionMessageResponse> {
  const api = getExtensionApi();
  if (!api?.runtime?.sendMessage) {
    throw new Error("Extension runtime is unavailable.");
  }
  return (await api.runtime.sendMessage(message)) as ExtensionMessageResponse;
}

async function getActiveTabInfo(): Promise<{ id?: number; url?: string }> {
  const api = getExtensionApi();
  if (!api?.tabs?.query) {
    return {};
  }
  const tabs = await api.tabs.query({ active: true, currentWindow: true });
  const active = tabs[0];
  return {
    ...(typeof active?.id === "number" ? { id: active.id } : {}),
    ...(typeof active?.url === "string" ? { url: active.url } : {}),
  };
}

function renderMediaList(
  listEl: HTMLUListElement,
  emptyEl: HTMLElement,
  countEl: HTMLElement,
  errorBannerEl: HTMLElement,
  media: DetectedMediaItem[],
  pageUrl: string | undefined,
  daemonReachable: boolean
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
    actionBtn.disabled = !daemonReachable;
    if (!daemonReachable) {
      actionBtn.title = "Start lindm-daemon to send downloads";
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
          ...(pageUrl ? { referer: pageUrl } : {}),
        });
        if ("ok" in res && res.ok) {
          actionBtn.textContent = "Sent to LinDM";
        } else {
          const errText = "error" in res ? res.error : "Download handoff failed.";
          errorBannerEl.textContent = errText;
          errorBannerEl.classList.remove("hidden");
          actionBtn.textContent = "Download with LinDM";
          actionBtn.disabled = false;
        }
      } catch (err) {
        errorBannerEl.textContent = err instanceof Error ? err.message : "Failed to reach background worker.";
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
  const statusEl = document.getElementById("daemon-status");
  const endpointEl = document.getElementById("daemon-endpoint");
  const toggleEl = document.getElementById("toggle-enabled") as HTMLInputElement | null;
  const refreshBtn = document.getElementById("refresh-btn") as HTMLButtonElement | null;
  const optionsBtn = document.getElementById("open-options-btn") as HTMLButtonElement | null;
  const errorBannerEl = document.getElementById("error-banner");
  const mediaLoadingEl = document.getElementById("media-loading");
  const mediaEmptyEl = document.getElementById("media-empty");
  const mediaErrorEl = document.getElementById("media-error");
  const mediaListEl = document.getElementById("media-list") as HTMLUListElement | null;
  const mediaCountEl = document.getElementById("media-count");
  const handoffCountEl = document.getElementById("handoff-count");
  const filterSummaryEl = document.getElementById("filter-summary");

  if (
    !statusEl ||
    !endpointEl ||
    !toggleEl ||
    !refreshBtn ||
    !optionsBtn ||
    !errorBannerEl ||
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

  let currentPageUrl: string | undefined;

  const applySnapshot = (snapshot: PopupStateSnapshot): void => {
    const versionText = snapshot.session.daemonVersion ? ` v${snapshot.session.daemonVersion}` : "";
    if (snapshot.session.daemonReachable) {
      statusEl.dataset["state"] = "connected";
      statusEl.textContent = `Connected${versionText}`;
    } else {
      statusEl.dataset["state"] = "offline";
      statusEl.textContent = "Offline";
    }

    endpointEl.textContent = `127.0.0.1:${snapshot.settings.daemonPort}`;
    toggleEl.checked = snapshot.settings.enabled;
    toggleEl.disabled = false;
    handoffCountEl.textContent = String(snapshot.session.activeHandoffs.length);
    filterSummaryEl.textContent = `${snapshot.settings.extensions.length} extensions`;

    if (snapshot.session.lastError) {
      errorBannerEl.textContent = snapshot.session.lastError;
      errorBannerEl.classList.remove("hidden");
    } else if (snapshot.session.daemonReachable && snapshot.settings.authToken.length === 0) {
      errorBannerEl.textContent =
        "No auth token configured. Open Options and paste ~/.config/lindm/auth.token.";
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
      currentPageUrl,
      snapshot.session.daemonReachable
    );
  };

  const loadState = async (): Promise<void> => {
    refreshBtn.disabled = true;
    statusEl.dataset["state"] = "checking";
    statusEl.textContent = "Checking...";
    mediaLoadingEl.classList.remove("hidden");
    mediaEmptyEl.classList.add("hidden");
    mediaErrorEl.classList.add("hidden");
    mediaListEl.classList.add("hidden");

    try {
      const tab = await getActiveTabInfo();
      currentPageUrl = tab.url;
      const response = (await sendBackgroundMessage({
        kind: "get_popup_state",
        ...(tab.id !== undefined ? { tabId: tab.id } : {}),
      })) as PopupStateSnapshot;
      applySnapshot(response);
    } catch (err) {
      statusEl.dataset["state"] = "offline";
      statusEl.textContent = "Error";
      mediaLoadingEl.classList.add("hidden");
      mediaErrorEl.textContent =
        err instanceof Error ? err.message : "Could not load extension state.";
      mediaErrorEl.classList.remove("hidden");
    } finally {
      refreshBtn.disabled = false;
    }
  };

  toggleEl.addEventListener("change", async () => {
    const desired = toggleEl.checked;
    toggleEl.disabled = true;
    try {
      const snapshot = (await sendBackgroundMessage({
        kind: "set_enabled",
        enabled: desired,
      })) as PopupStateSnapshot;
      applySnapshot(snapshot);
    } catch (err) {
      toggleEl.checked = !desired;
      errorBannerEl.textContent =
        err instanceof Error ? err.message : "Could not update interception toggle.";
      errorBannerEl.classList.remove("hidden");
    } finally {
      toggleEl.disabled = false;
    }
  });

  refreshBtn.addEventListener("click", () => {
    void loadState();
  });

  optionsBtn.addEventListener("click", () => {
    const api = getExtensionApi();
    if (api?.runtime?.openOptionsPage) {
      void api.runtime.openOptionsPage();
    } else {
      window.open("options.html", "_blank", "noopener");
    }
  });

  await loadState();
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", () => {
    void initPopup();
  });
}
