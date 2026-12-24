#!/usr/bin/env node
import { existsSync, lstatSync, mkdirSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const appName = "Agent Halo.app";
const previewAppName = "Agent Halo Native Preview.app";
const nativeTargetDir = join(root, "apps/native/target");
const bundleScript = join(root, "apps/native/packaging/preview.sh");
const installDir = process.env.AGENT_HALO_INSTALL_DIR || "/Applications";
const installPath = join(installDir, appName);
const userApplicationsPath = join(homedir(), "Applications", appName);

const sleep = (ms) => {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
};

const isRunning = (name) =>
  spawnSync("pgrep", ["-x", name], { stdio: "ignore" }).status === 0;

if (existsSync(installDir) && lstatSync(installDir).isSymbolicLink()) {
  console.error(`Refusing to install into symlink directory: ${installDir}`);
  process.exit(1);
}

const build = spawnSync(bundleScript, ["build"], {
  cwd: root,
  encoding: "utf8",
  stdio: ["ignore", "pipe", "inherit"],
});
if (build.status !== 0) {
  process.exit(build.status ?? 1);
}

const sourceApp = build.stdout
  .trim()
  .split(/\r?\n/)
  .filter(Boolean)
  .at(-1);
if (!sourceApp || !existsSync(sourceApp)) {
  console.error("Built Agent Halo.app bundle path was not returned by packaging script.");
  process.exit(1);
}
const sourceDir = dirname(sourceApp);
if (
  dirname(sourceDir) !== nativeTargetDir ||
  !basename(sourceDir).startsWith("native-bundle.")
) {
  console.error(`Unexpected bundle build directory: ${sourceDir}`);
  process.exit(1);
}

// Stop any running Agent Halo / legacy bridge instances and wait briefly for clean exit.
for (const proc of ["halo-app", "halo-bridge", "agent-halo-desktop"]) {
  spawnSync("pkill", ["-x", proc], { stdio: "ignore" });
}
const deadline = Date.now() + 3000;
while (
  Date.now() < deadline &&
  ["halo-app", "halo-bridge", "agent-halo-desktop"].some(isRunning)
) {
  sleep(100);
}

try {
  mkdirSync(installDir, { recursive: true });
  rmSync(installPath, { recursive: true, force: true });
  rmSync(join(installDir, previewAppName), { recursive: true, force: true });
  const copy = spawnSync("ditto", [sourceApp, installPath], { stdio: "inherit" });
  if (copy.status !== 0) {
    process.exit(copy.status ?? 1);
  }
} catch (error) {
  console.error(`Failed to install ${appName} → ${installPath}`);
  console.error(error instanceof Error ? error.message : error);
  if (!process.env.AGENT_HALO_INSTALL_DIR && installDir === "/Applications") {
    console.error(
      `If /Applications is not writable from your shell, rerun with AGENT_HALO_INSTALL_DIR=${join(
        homedir(),
        "Applications",
      )} pnpm desktop:install`,
    );
  }
  process.exit(1);
}

const validate = spawnSync(bundleScript, ["validate", installPath], {
  cwd: root,
  stdio: "inherit",
});
if (validate.status !== 0) {
  process.exit(validate.status ?? 1);
}

rmSync(sourceDir, { recursive: true, force: true });
if (installPath !== userApplicationsPath) {
  rmSync(userApplicationsPath, { recursive: true, force: true });
  rmSync(join(homedir(), "Applications", previewAppName), { recursive: true, force: true });
}

spawnSync(
  "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
  ["-f", installPath],
  { stdio: "ignore" },
);
spawnSync("mdimport", [installPath], { stdio: "ignore" });
const cleanLaunchEnv = Object.fromEntries(
  Object.entries(process.env).filter(
    ([key]) =>
      !key.startsWith("AGY_") &&
      !key.startsWith("ANTIGRAVITY_") &&
      !key.startsWith("T3_") &&
      !key.startsWith("T3CODE_") &&
      key !== "GEMINI_HOME",
  ),
);
const open = spawnSync("open", ["-g", installPath], {
  env: cleanLaunchEnv,
  stdio: "inherit",
});
if (open.status !== 0) {
  process.exit(open.status ?? 1);
}

console.log(`Installed and launched native ${appName} → ${installPath}`);
