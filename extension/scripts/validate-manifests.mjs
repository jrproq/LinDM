import assert from "node:assert/strict";
import { access, readFile, stat } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const REQUIRED_PERMISSIONS = ["downloads", "cookies", "storage", "webRequest", "contextMenus", "alarms"];
const REQUIRED_HOST_PERMISSIONS = ["http://*/*", "https://*/*"];
const REQUIRED_ICON_SIZES = ["16", "32", "48", "128"];
const EXPECTED_GECKO_ID = "lindm@local.dev";

async function assertNonEmptyFile(filePath, label) {
  await access(filePath);
  const info = await stat(filePath);
  assert.ok(info.isFile() && info.size > 0, `${label} must be a non-empty file: ${filePath}`);
}

async function validateCommonManifest(target, distDir, manifest) {
  const ctx = `[${target}]`;
  assert.equal(manifest.manifest_version, 3, `${ctx} manifest_version must be 3`);
  assert.equal(typeof manifest.name, "string", `${ctx} name must be a string`);
  assert.ok(manifest.name.trim().length > 0, `${ctx} name must be non-empty`);
  assert.match(manifest.version ?? "", /^\d+\.\d+\.\d+$/, `${ctx} version must be semver`);
  assert.equal(typeof manifest.description, "string", `${ctx} description must be a string`);

  assert.ok(Array.isArray(manifest.permissions), `${ctx} permissions must be an array`);
  for (const perm of REQUIRED_PERMISSIONS) {
    assert.ok(manifest.permissions.includes(perm), `${ctx} missing permission "${perm}"`);
  }
  assert.ok(!manifest.permissions.includes("activeTab"), `${ctx} must not declare redundant permission "activeTab"`);

  assert.ok(Array.isArray(manifest.host_permissions), `${ctx} host_permissions must be an array`);
  for (const host of REQUIRED_HOST_PERMISSIONS) {
    assert.ok(manifest.host_permissions.includes(host), `${ctx} missing host_permission "${host}"`);
  }

  for (const [label, iconMap] of [
    ["icons", manifest.icons],
    ["action.default_icon", manifest.action?.default_icon],
  ]) {
    assert.ok(iconMap && typeof iconMap === "object", `${ctx} ${label} must be an object`);
    for (const size of REQUIRED_ICON_SIZES) {
      const iconPath = iconMap[size];
      assert.equal(typeof iconPath, "string", `${ctx} ${label}.${size} must be a string`);
      assert.ok(iconPath.endsWith(".png"), `${ctx} ${label}.${size} must reference a PNG`);
      await assertNonEmptyFile(path.join(distDir, iconPath), `${ctx} ${label}.${size}`);
    }
  }

  assert.equal(typeof manifest.action?.default_popup, "string", `${ctx} action.default_popup required`);
  await assertNonEmptyFile(path.join(distDir, manifest.action.default_popup), `${ctx} popup HTML`);

  assert.equal(typeof manifest.options_ui?.page, "string", `${ctx} options_ui.page required`);
  await assertNonEmptyFile(path.join(distDir, manifest.options_ui.page), `${ctx} options HTML`);

  for (const asset of ["popup.js", "options.js", "styles.css"]) {
    await assertNonEmptyFile(path.join(distDir, asset), `${ctx} ${asset}`);
  }
}

async function validateChrome() {
  const distDir = path.join(rootDir, "dist", "chrome");
  const manifestPath = path.join(distDir, "manifest.json");
  await assertNonEmptyFile(manifestPath, "[chrome] manifest.json");
  const manifest = JSON.parse(await readFile(manifestPath, "utf8"));

  await validateCommonManifest("chrome", distDir, manifest);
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
}

async function validateFirefox() {
  const distDir = path.join(rootDir, "dist", "firefox");
  const manifestPath = path.join(distDir, "manifest.json");
  await assertNonEmptyFile(manifestPath, "[firefox] manifest.json");
  const manifest = JSON.parse(await readFile(manifestPath, "utf8"));

  await validateCommonManifest("firefox", distDir, manifest);
  assert.ok(
    manifest.permissions.includes("nativeMessaging"),
    '[firefox] missing permission "nativeMessaging"'
  );
  assert.ok(
    Array.isArray(manifest.background?.scripts) && manifest.background.scripts.length > 0,
    "[firefox] background.scripts must be a non-empty array"
  );
  assert.equal(
    manifest.background?.service_worker,
    undefined,
    "[firefox] background.service_worker must not be set in Firefox event page manifest"
  );
  assert.equal(
    manifest.background?.persistent,
    undefined,
    "[firefox] MV3 event page must not declare persistent flag"
  );
  for (const script of manifest.background.scripts) {
    await assertNonEmptyFile(path.join(distDir, script), `[firefox] background script ${script}`);
  }
  assert.equal(
    manifest.browser_specific_settings?.gecko?.id,
    EXPECTED_GECKO_ID,
    `[firefox] browser_specific_settings.gecko.id must equal "${EXPECTED_GECKO_ID}"`
  );
  assert.deepEqual(
    manifest.browser_specific_settings?.gecko?.data_collection_permissions?.required,
    ["none"],
    '[firefox] browser_specific_settings.gecko.data_collection_permissions.required must be ["none"]'
  );
  console.log("PASS dist/firefox/manifest.json schema & assets valid");
}

await validateChrome();
await validateFirefox();
