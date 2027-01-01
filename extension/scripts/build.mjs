import { cp, mkdir, rm } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const targetArg = process.argv[2] ?? "all";
const targets = targetArg === "all" ? ["chrome", "firefox"] : [targetArg];

const VALID_TARGETS = new Set(["chrome", "firefox"]);
const ENTRY_POINTS = ["src/background.ts", "src/popup.ts", "src/options.ts"];
const STATIC_FILES = ["popup.html", "options.html", "styles.css"];
const ICON_FILES = [
  "icons/icon-16.png",
  "icons/icon-32.png",
  "icons/icon-48.png",
  "icons/icon-128.png",
];

for (const target of targets) {
  if (!VALID_TARGETS.has(target)) {
    console.error(`Unknown build target "${target}". Expected chrome, firefox, or all.`);
    process.exit(1);
  }
}

async function buildTarget(target) {
  const outDir = path.join(rootDir, "dist", target);
  await rm(outDir, { recursive: true, force: true });
  await mkdir(outDir, { recursive: true });

  await esbuild.build({
    entryPoints: ENTRY_POINTS.map((entry) => path.join(rootDir, entry)),
    outdir: outDir,
    bundle: true,
    minify: false,
    format: "iife",
    platform: "browser",
    target: target === "firefox" ? ["firefox140"] : ["chrome123"],
    sourcemap: false,
    logLevel: "info",
    define: {
      __RUSTDOWNLOAD_TARGET__: JSON.stringify(target),
    },
  });

  await cp(path.join(rootDir, `manifest.${target}.json`), path.join(outDir, "manifest.json"));
  for (const file of STATIC_FILES) {
    await cp(path.join(rootDir, file), path.join(outDir, file));
  }
  await mkdir(path.join(outDir, "icons"), { recursive: true });
  for (const file of ICON_FILES) {
    await cp(path.join(rootDir, file), path.join(outDir, file));
  }
}

await Promise.all(targets.map((target) => buildTarget(target)));
console.log(`Built extension targets: ${targets.join(", ")}`);
