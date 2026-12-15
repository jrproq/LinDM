import {
  pingDaemonHealth,
  queryRequiredIds,
  sendExtensionMessage,
  unwrapMessageResponse,
} from "./messaging.js";
import {
  DEFAULT_EXTENSIONS,
  DEFAULT_SETTINGS,
  isValidPort,
  normalizeExtensions,
  PersistedSettings,
} from "./storage.js";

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

export async function initOptions(): Promise<void> {
  const dom = queryRequiredIds<{
    loadingEl: HTMLElement;
    errorEl: HTMLElement;
    formEl: HTMLFormElement;
    portInput: HTMLInputElement;
    portPreview: HTMLElement;
    portError: HTMLElement;
    testBtn: HTMLButtonElement;
    testStatus: HTMLElement;
    tokenInput: HTMLInputElement;
    toggleTokenBtn: HTMLButtonElement;
    extensionsInput: HTMLTextAreaElement;
    resetExtBtn: HTMLButtonElement;
    minSizeInput: HTMLInputElement;
    minSizePreview: HTMLElement;
    minSizeError: HTMLElement;
    saveBtn: HTMLButtonElement;
    saveStatus: HTMLElement;
  }>({
    loadingEl: "options-loading",
    errorEl: "options-error",
    formEl: "options-form",
    portInput: "daemon-port",
    portPreview: "endpoint-preview",
    portError: "daemon-port-error",
    testBtn: "test-daemon-btn",
    testStatus: "daemon-test-status",
    tokenInput: "auth-token",
    toggleTokenBtn: "toggle-token-btn",
    extensionsInput: "extensions",
    resetExtBtn: "reset-extensions-btn",
    minSizeInput: "min-size-kb",
    minSizePreview: "min-size-preview",
    minSizeError: "min-size-error",
    saveBtn: "save-btn",
    saveStatus: "save-status",
  });
  if (!dom) {
    return;
  }
  const {
    loadingEl,
    errorEl,
    formEl,
    portInput,
    portPreview,
    portError,
    testBtn,
    testStatus,
    tokenInput,
    toggleTokenBtn,
    extensionsInput,
    resetExtBtn,
    minSizeInput,
    minSizePreview,
    minSizeError,
    saveBtn,
    saveStatus,
  } = dom;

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
    const loaded = unwrapMessageResponse<PersistedSettings>(
      await sendExtensionMessage({ kind: "get_settings" }),
      "Extension did not respond."
    );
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
    saveStatus.textContent = "Default file types restored. Click Save settings to apply.";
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
    testStatus.textContent = `Checking 127.0.0.1:${portNum}...`;

    const health = await pingDaemonHealth((input, init) => fetch(input, init), portNum, 500);
    if (health.ok) {
      testStatus.dataset["tone"] = "ok";
      testStatus.textContent = `Connected to LinDM${health.version ? ` v${health.version}` : ""}.`;
    } else {
      testStatus.dataset["tone"] = "error";
      testStatus.textContent = `Could not reach LinDM on port ${portNum}.`;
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
      minSizeError.textContent = "Enter 0 or a positive size in KB.";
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
      const saved = unwrapMessageResponse<PersistedSettings>(
        await sendExtensionMessage({ kind: "save_settings", settings: next }),
        "Extension did not respond."
      );
      extensionsInput.value = saved.extensions.join(", ");
      minSizeInput.value = String(Math.floor(saved.minSizeBytes / 1024));
      updatePreviews();
      saveStatus.dataset["tone"] = "ok";
      saveStatus.textContent = `Saved (${saved.extensions.length} file types active).`;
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
