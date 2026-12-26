#!/usr/bin/env node
/**
 * Palex macOS arm64 Release Packager (Plan B local Apple Silicon builder).
 *
 * Builds (unless --skip-build) Palex.app and palex-relay, signs Palex.app via
 * scripts/sign_macos_local.sh (or explicit --identity), and emits:
 *   - palex-v{version}-aarch64-macos.zip
 *   - palex-relay-v{version}-aarch64-macos.tar.gz
 *   - SHA256SUMS.txt
 */

import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const ROOT = path.resolve(__dirname, "..");

function parseArgs(argv) {
  const opts = {
    skipBuild: false,
    outDir: path.join(ROOT, "dist-release"),
    identity: process.env.PALEX_CODESIGN_IDENTITY || "",
    version: "",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "-h" || arg === "--help") {
      console.log("Usage: node scripts/package-macos.mjs [--out-dir DIR] [--version X.Y.Z] [--skip-build] [--identity ID]");
      process.exit(0);
    } else if (arg === "--skip-build") {
      opts.skipBuild = true;
    } else if (arg === "--out-dir" && argv[i + 1]) {
      opts.outDir = path.resolve(ROOT, argv[++i]);
    } else if (arg === "--identity" && argv[i + 1]) {
      opts.identity = argv[++i];
    } else if (arg === "--version" && argv[i + 1]) {
      opts.version = argv[++i].replace(/^v/, "");
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function readWorkspaceVersion() {
  const cargoToml = fs.readFileSync(path.join(ROOT, "Cargo.toml"), "utf8");
  const match = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);
  if (!match) throw new Error("Could not parse version from Cargo.toml");
  const version = match[1].trim();
  const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8"));
  const tauriConf = JSON.parse(
    fs.readFileSync(path.join(ROOT, "src-tauri", "tauri.conf.json"), "utf8"),
  );
  if (pkg.version !== version || tauriConf.version !== version) {
    throw new Error(
      `Version mismatch: Cargo.toml=${version}, package.json=${pkg.version}, tauri.conf.json=${tauriConf.version}`,
    );
  }
  return version;
}

function run(cmd, args, options = {}) {
  console.log(`[package-macos] $ ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { cwd: ROOT, stdio: "inherit", ...options });
}

function sha256File(filePath) {
  return crypto.createHash("sha256").update(fs.readFileSync(filePath)).digest("hex");
}

function main() {
  if (process.platform !== "darwin") {
    throw new Error("scripts/package-macos.mjs must run on macOS.");
  }

  const opts = parseArgs(process.argv.slice(2));
  const version = opts.version || readWorkspaceVersion();
  const tag = `v${version}`;

  if (!opts.skipBuild) {
    run("pnpm", ["tauri", "build", "--bundles", "app"]);
    run("cargo", ["build", "-p", "palex-relay", "--release"]);
  }

  const appBundle = path.join(ROOT, "target", "release", "bundle", "macos", "Palex.app");
  const relayBin = path.join(ROOT, "target", "release", "palex-relay");
  if (!fs.existsSync(appBundle)) {
    throw new Error(`Expected app bundle missing at ${appBundle}`);
  }
  if (!fs.existsSync(relayBin)) {
    throw new Error(`Expected palex-relay binary missing at ${relayBin}`);
  }

  const localSignScript = path.join(ROOT, "scripts", "sign_macos_local.sh");
  if (!opts.identity && fs.existsSync(localSignScript)) {
    run("bash", [localSignScript, appBundle]);
  } else {
    const id = opts.identity || "-";
    run("codesign", ["--force", "--deep", "--sign", id, appBundle]);
    run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", appBundle]);
  }

  fs.mkdirSync(opts.outDir, { recursive: true });
  const zipName = `palex-${tag}-aarch64-macos.zip`;
  const relayName = `palex-relay-${tag}-aarch64-macos.tar.gz`;
  const zipPath = path.join(opts.outDir, zipName);
  const relayTarPath = path.join(opts.outDir, relayName);

  fs.rmSync(zipPath, { force: true });
  fs.rmSync(relayTarPath, { force: true });

  run("ditto", ["-c", "-k", "--sequesterRsrc", "--keepParent", appBundle, zipPath]);

  const relayStage = fs.mkdtempSync(path.join(os.tmpdir(), "palex-relay-"));
  try {
    fs.copyFileSync(relayBin, path.join(relayStage, "palex-relay"));
    fs.chmodSync(path.join(relayStage, "palex-relay"), 0o755);
    for (const extra of ["LICENSE-MIT", "LICENSE-APACHE", ".env.example"]) {
      const src = path.join(ROOT, extra);
      if (fs.existsSync(src)) {
        fs.copyFileSync(src, path.join(relayStage, path.basename(extra)));
      }
    }
    run("tar", ["-czf", relayTarPath, "-C", relayStage, "."]);
  } finally {
    fs.rmSync(relayStage, { recursive: true, force: true });
  }

  const files = [zipName, relayName].sort();
  const sums = files.map((name) => `${sha256File(path.join(opts.outDir, name))}  ${name}`);
  fs.writeFileSync(path.join(opts.outDir, "SHA256SUMS.txt"), `${sums.join("\n")}\n`, "utf8");
  for (const name of files) {
    const stat = fs.statSync(path.join(opts.outDir, name));
    console.log(`[package-macos] Artifact: ${name} (${(stat.size / (1024 * 1024)).toFixed(2)} MB)`);
  }
}

main();
