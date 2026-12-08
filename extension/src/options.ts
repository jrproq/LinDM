import { pingDaemonHealth } from "./messaging.js";
import {
  DEFAULT_EXTENSIONS,
  DEFAULT_SETTINGS,
  isValidPort,
  normalizeExtensions,
  PersistedSettings,
} from "./storage.js";

function getExtensionApi(): typeof chrome | undefined {
  const g = globalThis as typeof globalThis & { browser?: typeof chrome; chrome?: typeof chrome };
  return g.browser ?? g.chrome;
}

function formatThresholdPreview(kb: number): string {
  if (!Number.isFinite(kb) || kb < 0) {
    return "Invalid";
  }
  if (kb === 0) {
    return "0 KB (all sizes)";
  }
  if (kb >= 1024 * 1024) {
    return `${(kb / (1024 * 1024)).toFixed(2)} GB`;
  }
  if (kb >= 1024) {
    return `${(kb / 1024).toFixed(1)} MB`;
  }
  return `${Math.floor(kb)} KB`;
}

function settingsOrThrow(res: unknown): PersistedSettings {
  const failed = res as { ok?: unknown; error?: unknown } | undefined;
  if (!res || failed?.ok === false) {
    throw new Error(typeof failed?.error === "string" ? failed.error : "Extension background did not respond.");
  }
  return res as PersistedSettings;
}

async function fetchStoredSettings(): Promise<PersistedSettings> {
  const api = getExtensionApi();
  if (!api?.runtime?.sendMessage) {
    throw new Error("Extension runtime is unavailable.");
  }
  return settingsOrThrow(await api.runtime.sendMessage({ kind: "get_settings" }));
}

async function persistSettings(settings: PersistedSettings): Promise<PersistedSettings> {
  const api = getExtensionApi();
  if (!api?.runtime?.sendMessage) {
    throw new Error("Extension runtime is unavailable.");
  }
  return settingsOrThrow(
    await api.runtime.sendMessage({
      kind: "save_settings",
      settings,
    })
  );
}

export async function initOptions(): Promise<void> {
  const loadingEl = document.getElementById("options-loading");
  const errorEl = document.getElementById("options-error");
  const formEl = document.getElementById("options-form") as HTMLFormElement | null;
  const portInput = document.getElementById("daemon-port") as HTMLInputElement | null;
  const portPreview = document.getElementById("endpoint-preview");
  const portError = document.getElementById("daemon-port-error");
  const testBtn = document.getElementById("test-daemon-btn") as HTMLButtonElement | null;
  const testStatus = document.getElementById("daemon-test-status");
  const tokenInput = document.getElementById("auth-token") as HTMLInputElement | null;
  const toggleTokenBtn = document.getElementById("toggle-token-btn") as HTMLButtonElement | null;
  const extensionsInput = document.getElementById("extensions") as HTMLTextAreaElement | null;
  const resetExtBtn = document.getElementById("reset-extensions-btn") as HTMLButtonElement | null;
  const minSizeInput = document.getElementById("min-size-kb") as HTMLInputElement | null;
  const minSizePreview = document.getElementById("min-size-preview");
  const minSizeError = document.getElementById("min-size-error");
  const saveBtn = document.getElementById("save-btn") as HTMLButtonElement | null;
  const saveStatus = document.getElementById("save-status");

  if (
    !loadingEl ||
    !errorEl ||
    !formEl ||
    !portInput ||
    !portPreview ||
    !portError ||
    !testBtn ||
    !testStatus ||
    !tokenInput ||
    !toggleTokenBtn ||
    !extensionsInput ||
    !resetExtBtn ||
    !minSizeInput ||
    !minSizePreview ||
    !minSizeError ||
    !saveBtn ||
    !saveStatus
  ) {
    return;
  }

  let currentEnabled = DEFAULT_SETTINGS.enabled;

  const updatePreviews = (): void => {
    const portNum = Number(portInput.value);
    portPreview.textContent = isValidPort(portNum)
      ? `http://127.0.0.1:${portNum}`
      : "Invalid port (enter 1 to 65535)";
    const kbNum = Number(minSizeInput.value);
    minSizePreview.textContent = formatThresholdPreview(kbNum);
  };

  try {
    const loaded = await fetchStoredSettings();
    currentEnabled = loaded.enabled;
    portInput.value = String(loaded.daemonPort);
    tokenInput.value = loaded.authToken;
    extensionsInput.value = loaded.extensions.join(", ");
    minSizeInput.value = String(Math.floor(loaded.minSizeBytes / 1024));
    updatePreviews();

    loadingEl.classList.add("hidden");
    formEl.classList.remove("hidden");
  } catch (err) {
    loadingEl.classList.add("hidden");
    errorEl.textContent =
      err instanceof Error ? err.message : "Could not load saved extension settings.";
    errorEl.classList.remove("hidden");
    return;
  }

  portInput.addEventListener("input", () => {
    portError.classList.add("hidden");
    updatePreviews();
  });

  minSizeInput.addEventListener("input", () => {
    minSizeError.classList.add("hidden");
    updatePreviews();
  });

  toggleTokenBtn.addEventListener("click", () => {
    const showing = tokenInput.type === "text";
    tokenInput.type = showing ? "password" : "text";
    toggleTokenBtn.textContent = showing ? "Show" : "Hide";
    toggleTokenBtn.setAttribute("aria-pressed", String(!showing));
  });

  resetExtBtn.addEventListener("click", () => {
    extensionsInput.value = DEFAULT_EXTENSIONS.join(", ");
    saveStatus.textContent = "Default extensions restored. Click Save settings to apply.";
    saveStatus.dataset["tone"] = "ok";
  });

  testBtn.addEventListener("click", async () => {
    const portNum = Number(portInput.value);
    if (!isValidPort(portNum)) {
      portError.textContent = "Enter a valid port number between 1 and 65535.";
      portError.classList.remove("hidden");
      return;
    }

    testBtn.disabled = true;
    testStatus.classList.remove("hidden");
    testStatus.dataset["tone"] = "";
    testStatus.textContent = `Pinging 127.0.0.1:${portNum}/health...`;

    const health = await pingDaemonHealth((input, init) => fetch(input, init), portNum, 500);
    if (health.ok) {
      testStatus.dataset["tone"] = "ok";
      testStatus.textContent = `Connected to lindm-daemon${health.version ? ` v${health.version}` : ""}.`;
    } else {
      testStatus.dataset["tone"] = "error";
      testStatus.textContent = `No response from 127.0.0.1:${portNum}/health.`;
    }
    testBtn.disabled = false;
  });

  formEl.addEventListener("submit", async (event) => {
    event.preventDefault();
    portError.classList.add("hidden");
    minSizeError.classList.add("hidden");
    saveStatus.textContent = "";

    const portNum = Number(portInput.value);
    const kbNum = Number(minSizeInput.value);
    let valid = true;

    if (!isValidPort(portNum)) {
      portError.textContent = "Enter a whole port number between 1 and 65535.";
      portError.classList.remove("hidden");
      valid = false;
    }

    if (!Number.isFinite(kbNum) || kbNum < 0) {
      minSizeError.textContent = "Enter 0 or a positive size threshold in KB.";
      minSizeError.classList.remove("hidden");
      valid = false;
    }

    if (!valid) {
      saveStatus.dataset["tone"] = "error";
      saveStatus.textContent = "Fix highlighted fields before saving.";
      return;
    }

    const next: PersistedSettings = {
      enabled: currentEnabled,
      daemonPort: portNum,
      authToken: tokenInput.value.trim(),
      extensions: normalizeExtensions(extensionsInput.value),
      minSizeBytes: Math.floor(kbNum) * 1024,
    };

    saveBtn.disabled = true;
    saveStatus.dataset["tone"] = "";
    saveStatus.textContent = "Saving...";

    try {
      const saved = await persistSettings(next);
      extensionsInput.value = saved.extensions.join(", ");
      minSizeInput.value = String(Math.floor(saved.minSizeBytes / 1024));
      updatePreviews();
      saveStatus.dataset["tone"] = "ok";
      saveStatus.textContent = `Saved (${saved.extensions.length} extensions active).`;
    } catch (err) {
      saveStatus.dataset["tone"] = "error";
      saveStatus.textContent =
        err instanceof Error ? err.message : "Could not save settings.";
    } finally {
      saveBtn.disabled = false;
    }
  });
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", () => {
    void initOptions();
  });
}
