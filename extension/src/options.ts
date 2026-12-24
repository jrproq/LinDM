import {
  pingDaemonHealth,
  queryRequiredIds,
  sendExtensionMessage,
  unwrapMessageResponse,
} from "./messaging.js";
import {
  DEFAULT_EXTENSIONS,
  isValidPort,
  normalizeExtensions,
  PersistedSettings,
} from "./storage.js";

function parseMinSizeKb(raw: string): number | null {
  const trimmed = raw.trim();
  if (trimmed === "") {
    return null;
  }
  const num = Number(trimmed);
  return Number.isInteger(num) && num >= 0 ? num : null;
}

function formatThresholdPreview(kb: number | null): string {
  if (kb === null || !Number.isInteger(kb) || kb < 0) {
    return "Invalid";
  }
  if (kb === 0) {
    return "0 KB";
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

  const minSizePrefix = document.getElementById("min-size-prefix");
  const minSizeSuffix = document.getElementById("min-size-suffix");

  let tokenDirty = false;
  let testInFlight = false;
  let saveInFlight = false;

  const updatePreviews = (): void => {
    const portNum = Number(portInput.value);
    portPreview.textContent = isValidPort(portNum)
      ? `http://127.0.0.1:${portNum}`
      : "Invalid port (enter 1 to 65535)";
    const parsedKb = parseMinSizeKb(minSizeInput.value);
    minSizePreview.textContent = formatThresholdPreview(parsedKb);
    if (minSizePrefix && minSizeSuffix) {
      if (parsedKb === null) {
        minSizePrefix.textContent = "Threshold: ";
        minSizeSuffix.textContent = ". Enter 0 or a positive whole number in KB.";
      } else if (parsedKb === 0) {
        minSizePrefix.textContent = "Catching all file sizes (";
        minSizeSuffix.textContent = " minimum).";
      } else {
        minSizePrefix.textContent = "Downloads smaller than ";
        minSizeSuffix.textContent = " stay in the browser. Set 0 to catch all sizes.";
      }
    }
  };

  try {
    const loaded = unwrapMessageResponse<PersistedSettings>(
      await sendExtensionMessage({ kind: "get_settings" }),
      "Extension did not respond."
    );
    portInput.value = String(loaded.daemonPort);
    tokenInput.value = loaded.authToken;
    tokenDirty = false;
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
    portInput.removeAttribute("aria-invalid");
    portError.classList.add("hidden");
    testStatus.classList.add("hidden");
    testStatus.dataset["tone"] = "";
    testStatus.textContent = "";
    updatePreviews();
  });

  minSizeInput.addEventListener("input", () => {
    minSizeInput.removeAttribute("aria-invalid");
    minSizeError.classList.add("hidden");
    updatePreviews();
  });

  tokenInput.addEventListener("input", () => {
    tokenDirty = true;
  });

  toggleTokenBtn.addEventListener("click", () => {
    const nextShowing = tokenInput.type !== "text";
    tokenInput.type = nextShowing ? "text" : "password";
    toggleTokenBtn.setAttribute("aria-pressed", String(nextShowing));
  });

  resetExtBtn.addEventListener("click", () => {
    extensionsInput.value = DEFAULT_EXTENSIONS.join(", ");
    saveStatus.textContent = "Default file types restored. Click Save settings to apply.";
    saveStatus.dataset["tone"] = "ok";
  });

  testBtn.addEventListener("click", async () => {
    if (testInFlight) {
      return;
    }
    const portNum = Number(portInput.value);
    if (!isValidPort(portNum)) {
      portInput.setAttribute("aria-invalid", "true");
      portError.textContent = "Enter a valid port number between 1 and 65535.";
      portError.classList.remove("hidden");
      portInput.focus();
      return;
    }
    portInput.removeAttribute("aria-invalid");

    testInFlight = true;
    testBtn.setAttribute("aria-disabled", "true");
    testStatus.classList.remove("hidden");
    testStatus.dataset["tone"] = "";
    testStatus.textContent = `Checking 127.0.0.1:${portNum}...`;

    try {
      const health = await pingDaemonHealth((input, init) => fetch(input, init), portNum, 500);
      if (health.ok) {
        testStatus.dataset["tone"] = "ok";
        testStatus.textContent = `Connected to LinDM${health.version ? ` v${health.version}` : ""}.`;
      } else {
        testStatus.dataset["tone"] = "error";
        testStatus.textContent = `Could not reach LinDM on port ${portNum}.`;
      }
    } finally {
      testInFlight = false;
      testBtn.removeAttribute("aria-disabled");
    }
  });

  formEl.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (saveInFlight) {
      return;
    }
    portInput.removeAttribute("aria-invalid");
    minSizeInput.removeAttribute("aria-invalid");
    portError.classList.add("hidden");
    minSizeError.classList.add("hidden");
    saveStatus.textContent = "";

    const portNum = Number(portInput.value);
    const rawKb = minSizeInput.value.trim();
    const kbNum = Number(rawKb);
    let firstInvalid: HTMLInputElement | null = null;

    if (!isValidPort(portNum)) {
      portInput.setAttribute("aria-invalid", "true");
      portError.textContent = "Enter a whole port number between 1 and 65535.";
      portError.classList.remove("hidden");
      firstInvalid ??= portInput;
    }

    if (rawKb === "" || !Number.isInteger(kbNum) || kbNum < 0) {
      minSizeInput.setAttribute("aria-invalid", "true");
      minSizeError.textContent = "Enter 0 or a positive whole number in KB.";
      minSizeError.classList.remove("hidden");
      firstInvalid ??= minSizeInput;
    }

    if (firstInvalid) {
      saveStatus.dataset["tone"] = "error";
      saveStatus.textContent = "Fix highlighted fields before saving.";
      firstInvalid.focus();
      return;
    }

    const next: Partial<PersistedSettings> = {
      daemonPort: portNum,
      extensions: normalizeExtensions(extensionsInput.value),
      minSizeBytes: Math.floor(kbNum) * 1024,
      ...(tokenDirty ? { authToken: tokenInput.value.trim() } : {}),
    };

    saveInFlight = true;
    saveBtn.setAttribute("aria-disabled", "true");
    saveStatus.dataset["tone"] = "";
    saveStatus.textContent = "Saving...";

    try {
      const saved = unwrapMessageResponse<PersistedSettings>(
        await sendExtensionMessage({ kind: "save_settings", settings: next }),
        "Extension did not respond."
      );
      tokenInput.value = saved.authToken;
      tokenDirty = false;
      extensionsInput.value = saved.extensions.join(", ");
      minSizeInput.value = String(Math.floor(saved.minSizeBytes / 1024));
      updatePreviews();
      saveStatus.dataset["tone"] = "ok";
      const extCount = saved.extensions.length;
      saveStatus.textContent = `Saved (${extCount} ${extCount === 1 ? "file type" : "file types"} active).`;
    } catch (err) {
      saveStatus.dataset["tone"] = "error";
      saveStatus.textContent =
        err instanceof Error ? err.message : "Could not save settings.";
    } finally {
      saveInFlight = false;
      saveBtn.removeAttribute("aria-disabled");
    }
  });
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", () => {
    void initOptions();
  });
}
