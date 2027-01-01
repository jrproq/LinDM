import assert from "node:assert/strict";
import { access, readFile, stat } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const REQUIRED_PERMISSIONS = ["downloads", "cookies", "storage", "webRequest", "contextMenus", "alarms"];
const REQUIRED_HOST_PERMISSIONS = ["http://*/*", "https://*/*"];
const REQUIRED_ICON_SIZES = ["16", "32", "48", "128"];
const EXPECTED_GECKO_ID = "rustdownload@jrproq.dev";

async function assertNonEmptyFile(filePath, label) {
  await access(filePath);
  const info = await stat(filePath);
  assert.ok(info.isFile() && info.size > 0, `${label} must be a non-empty file: ${filePath}`);
}

async function validateIconMap(ctx, distDir, label, iconMap) {
  assert.ok(iconMap && typeof iconMap === "object", `${ctx} ${label} must be an object`);
  for (const size of REQUIRED_ICON_SIZES) {
    const iconPath = iconMap[size];
    assert.equal(typeof iconPath, "string", `${ctx} ${label}.${size} must be a string`);
    assert.ok(iconPath.endsWith(".png"), `${ctx} ${label}.${size} must reference a PNG`);
    await assertNonEmptyFile(path.join(distDir, iconPath), `${ctx} ${label}.${size}`);
  }
}

async function validateCommonManifest(target, distDir, manifest, actionKey) {
  const ctx = `[${target}]`;
  assert.equal(typeof manifest.name, "string", `${ctx} name must be a string`);
  assert.ok(manifest.name.trim().length > 0, `${ctx} name must be non-empty`);
  assert.match(manifest.version ?? "", /^\d+\.\d+\.\d+$/, `${ctx} version must be semver`);
  assert.equal(typeof manifest.description, "string", `${ctx} description must be a string`);

  assert.ok(Array.isArray(manifest.permissions), `${ctx} permissions must be an array`);
  for (const perm of REQUIRED_PERMISSIONS) {
    assert.ok(manifest.permissions.includes(perm), `${ctx} missing permission "${perm}"`);
  }
  assert.ok(!manifest.permissions.includes("activeTab"), `${ctx} must not declare redundant permission "activeTab"`);

  await validateIconMap(ctx, distDir, "icons", manifest.icons);
  const actionObj = manifest[actionKey];
  await validateIconMap(ctx, distDir, `${actionKey}.default_icon`, actionObj?.default_icon);

  assert.equal(typeof actionObj?.default_popup, "string", `${ctx} ${actionKey}.default_popup required`);
  const popupPath = path.join(distDir, actionObj.default_popup);
  await assertNonEmptyFile(popupPath, `${ctx} popup HTML`);
  const popupHtml = await readFile(popupPath, "utf8");
  assert.ok(!popupHtml.includes("127.0.0.1"), `${ctx} popup HTML must not expose 127.0.0.1 clutter`);
  assert.ok(
    !popupHtml.includes("instant-capture-btn"),
    `${ctx} popup HTML must not include optional instant-capture opt-in button`
  );

  assert.equal(typeof manifest.options_ui?.page, "string", `${ctx} options_ui.page required`);
  await assertNonEmptyFile(path.join(distDir, manifest.options_ui.page), `${ctx} options HTML`);

  for (const asset of ["popup.js", "options.js", "styles.css"]) {
    await assertNonEmptyFile(path.join(distDir, asset), `${ctx} ${asset}`);
  }
}

async function loadAndValidateManifest(target, actionKey) {
  const distDir = path.join(rootDir, "dist", target);
  const manifestPath = path.join(distDir, "manifest.json");
  await assertNonEmptyFile(manifestPath, `[${target}] manifest.json`);
  const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
  await validateCommonManifest(target, distDir, manifest, actionKey);
  return { distDir, manifest };
}

async function validateChrome() {
  const { distDir, manifest } = await loadAndValidateManifest("chrome", "action");
  assert.equal(manifest.manifest_version, 3, "[chrome] manifest_version must be 3");
  assert.equal(
    manifest.minimum_chrome_version,
    "123",
    '[chrome] minimum_chrome_version must be "123"'
  );
  assert.equal(manifest.browser_action, undefined, "[chrome] MV3 manifest must not declare browser_action");
  assert.ok(Array.isArray(manifest.host_permissions), "[chrome] host_permissions must be an array");
  for (const host of REQUIRED_HOST_PERMISSIONS) {
    assert.ok(manifest.host_permissions.includes(host), `[chrome] missing host_permission "${host}"`);
  }
  assert.ok(
    !manifest.permissions.includes("nativeMessaging"),
    '[chrome] must not declare "nativeMessaging" permission'
  );
  assert.equal(
    typeof manifest.background?.service_worker,
    "string",
    "[chrome] background.service_worker must be a string"
  );
  assert.equal(
    manifest.background?.scripts,
    undefined,
    "[chrome] background.scripts must not be set in Chrome MV3 manifest"
  );
  await assertNonEmptyFile(
    path.join(distDir, manifest.background.service_worker),
    "[chrome] service worker bundle"
  );
  console.log("PASS dist/chrome/manifest.json schema & assets valid");
  return manifest.version;
}

async function validateFirefox() {
  const { distDir, manifest } = await loadAndValidateManifest("firefox", "browser_action");
  assert.equal(manifest.manifest_version, 2, "[firefox] manifest_version must be 2");
  assert.equal(manifest.action, undefined, "[firefox] MV2 manifest must use browser_action, not action");
  assert.equal(
    manifest.host_permissions,
    undefined,
    "[firefox] MV2 manifest must declare <all_urls> in permissions, not host_permissions"
  );
  for (const perm of ["<all_urls>", "webRequestBlocking", "tabs", "nativeMessaging"]) {
    assert.ok(manifest.permissions.includes(perm), `[firefox] missing permission "${perm}"`);
  }
  assert.ok(
    Array.isArray(manifest.background?.scripts) && manifest.background.scripts.length > 0,
    "[firefox] background.scripts must be a non-empty array"
  );
  assert.equal(
    manifest.background?.service_worker,
    undefined,
    "[firefox] background.service_worker must not be set in Firefox MV2 manifest"
  );
  assert.equal(
    manifest.background?.persistent,
    true,
    "[firefox] MV2 manifest must declare background.persistent: true for webRequestBlocking"
  );
  for (const script of manifest.background.scripts) {
    await assertNonEmptyFile(path.join(distDir, script), `[firefox] background script ${script}`);
  }
  assert.equal(
    manifest.browser_specific_settings?.gecko?.id,
    EXPECTED_GECKO_ID,
    `[firefox] browser_specific_settings.gecko.id must equal "${EXPECTED_GECKO_ID}"`
  );
  assert.equal(
    typeof manifest.browser_specific_settings?.gecko?.strict_min_version,
    "string",
    "[firefox] browser_specific_settings.gecko.strict_min_version must be set"
  );
  assert.deepEqual(
    manifest.browser_specific_settings?.gecko?.data_collection_permissions?.required,
    ["none"],
    '[firefox] browser_specific_settings.gecko.data_collection_permissions.required must be ["none"]'
  );
  assert.equal(
    manifest.browser_specific_settings?.gecko_android,
    undefined,
    "[firefox] desktop extension manifest must not declare browser_specific_settings.gecko_android"
  );
  console.log("PASS dist/firefox/manifest.json schema & assets valid");
  return manifest.version;
}

async function validateVersionParity(chromeVersion, firefoxVersion) {
  const pkgJson = JSON.parse(await readFile(path.join(rootDir, "package.json"), "utf8"));
  const cargoToml = await readFile(path.resolve(rootDir, "..", "Cargo.toml"), "utf8");
  const wsSection = cargoToml.split("[workspace.package]")[1] ?? "";
  const cargoMatch = /^\s*version\s*=\s*"([^"]+)"/m.exec(wsSection);
  assert.ok(cargoMatch?.[1], "Failed to read [workspace.package].version from Cargo.toml");
  const cargoVersion = cargoMatch[1];

  assert.equal(
    chromeVersion,
    firefoxVersion,
    `Manifest version mismatch: chrome=${chromeVersion} vs firefox=${firefoxVersion}`
  );
  assert.equal(
    chromeVersion,
    pkgJson.version,
    `Version mismatch: manifest=${chromeVersion} vs extension/package.json=${pkgJson.version}`
  );
  assert.equal(
    chromeVersion,
    cargoVersion,
    `Version mismatch: manifest=${chromeVersion} vs Cargo.toml=${cargoVersion}`
  );
  console.log(`PASS version parity verified (${cargoVersion})`);
}

const chromeVersion = await validateChrome();
const firefoxVersion = await validateFirefox();
await validateVersionParity(chromeVersion, firefoxVersion);
