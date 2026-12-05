#!/usr/bin/env node
/**
 * Deterministic zero-dependency Palex brand asset generator.
 *
 * Visual metaphor: Sunlit Command Knot (L4) -- classic command emblem rendered as
 * a luminous sunrise ribbon (#fbbf24 -> #fb923c -> #f43f5e -> #ec4899) on the
 * unified Ceramic-White G2 Squircle Tile (#ffffff -> #fff8f3).
 *
 * Generates and synchronizes all brand surfaces in one pass:
 *   - src-tauri/icons/logo.svg                    (1024x1024 master vector)
 *   - src-tauri/icons/palex-tray.svg              (24x24 currentColor monochrome glyph)
 *   - src-tauri/icons/{icon,32x32,64x64,128x128,128x128@2x}.png
 *   - src-tauri/icons/icon.ico                    (16, 24, 32, 48, 64, 128, 256px)
 *   - src-tauri/icons/icon.icns                   (16..1024px Apple ICNS)
 *   - src-tauri/icons/tray-color{,-2x}{,-active,-warn}.png (all-platform full-color tray)
 *   - public/favicon.svg                          (full-bleed optical web favicon)
 *   - assets/social-preview.png                   (1280x640 rasterized from social-preview.svg)
 *
 * Usage:
 *   node scripts/generate_icons.mjs
 */

import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, "..");

// Unified family macOS G2 continuous-curvature squircles (shared geometry with Bypax & Pinex)
const SQUIRCLE_MACOS =
  "M 512 100 L 702 100 C 842 100 924 182 924 322 L 924 702 C 924 842 842 924 702 924 L 322 924 C 182 924 100 842 100 702 L 100 322 C 100 182 182 100 322 100 Z";
const SQUIRCLE_WIN11 =
  "M 512 64 L 718 64 C 868 64 960 156 960 306 L 960 718 C 960 868 868 960 718 960 L 306 960 C 156 960 64 868 64 718 L 64 306 C 64 156 156 64 306 64 Z";
const SQUIRCLE_FULL =
  "M 512 40 L 730 40 C 890 40 984 134 984 294 L 984 730 C 984 890 890 984 730 984 L 294 984 C 134 984 40 890 40 730 L 40 294 C 40 134 134 40 294 40 Z";

// Command knot (U+2318) geometry: center square (512 +/- a) + 4 outer corner loops of radius r
const CMD_PATH_MACOS =
  "M 416 684 A 76 76 0 1 1 340 608 L 684 608 A 76 76 0 1 1 608 684 L 608 340 A 76 76 0 1 1 684 416 L 340 416 A 76 76 0 1 1 416 340 Z";
const CMD_PATH_WIN11 =
  "M 410 698 A 82 82 0 1 1 328 616 L 696 616 A 82 82 0 1 1 614 698 L 614 326 A 82 82 0 1 1 696 408 L 328 408 A 82 82 0 1 1 410 326 Z";
const CMD_PATH_FULL =
  "M 402 718 A 92 92 0 1 1 310 626 L 714 626 A 92 92 0 1 1 622 718 L 622 306 A 92 92 0 1 1 714 398 L 310 398 A 92 92 0 1 1 402 306 Z";
const CMD_PATH_TRAY =
  "M 9.2 17.75 A 2.95 2.95 0 1 1 6.25 14.8 L 17.75 14.8 A 2.95 2.95 0 1 1 14.8 17.75 L 14.8 6.25 A 2.95 2.95 0 1 1 17.75 9.2 L 6.25 9.2 A 2.95 2.95 0 1 1 9.2 6.25 Z";

function buildMasterLogoSvg({
  uid = "palex",
  size = 1024,
  shape = "macos",
} = {}) {
  const isFull = shape === "full";
  const squircle = isFull
    ? SQUIRCLE_FULL
    : shape === "win11"
      ? SQUIRCLE_WIN11
      : SQUIRCLE_MACOS;
  const cmdPath = isFull
    ? CMD_PATH_FULL
    : shape === "win11"
      ? CMD_PATH_WIN11
      : CMD_PATH_MACOS;
  const rimWidth = isFull ? 18 : shape === "win11" ? 8 : 7;
  const strokeW = isFull ? 96 : shape === "win11" ? 82 : 76;

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 1024 1024" fill="none">
  <defs>
    <linearGradient id="${uid}-bg" x1="120" y1="100" x2="900" y2="924" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#ffffff" />
      <stop offset="72%" stop-color="#feffff" />
      <stop offset="100%" stop-color="#fff8f3" />
    </linearGradient>
    <radialGradient id="${uid}-glow" cx="680" cy="280" r="520" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#fb923c" stop-opacity="0.11" />
      <stop offset="100%" stop-color="#fb923c" stop-opacity="0" />
    </radialGradient>
    <linearGradient id="${uid}-knot" x1="240" y1="240" x2="784" y2="784" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#fbbf24" />
      <stop offset="45%" stop-color="#fb923c" />
      <stop offset="78%" stop-color="#f43f5e" />
      <stop offset="100%" stop-color="#ec4899" />
    </linearGradient>
  </defs>
  <path d="${squircle}" fill="url(#${uid}-bg)" />
  <path d="${squircle}" fill="url(#${uid}-glow)" />
  <path d="${squircle}" fill="none" stroke="#e7d8cc" stroke-opacity="0.78" stroke-width="${rimWidth}" />
  <!-- Sunlit Command Knot emblem -->
  <path d="${cmdPath}" stroke="url(#${uid}-knot)" stroke-width="${strokeW}" stroke-linecap="round" stroke-linejoin="round" />
</svg>
`;
}

function buildMonoTraySvg() {
  return `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none">
  <path d="${CMD_PATH_TRAY}" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round" />
</svg>
`;
}

function buildColorTraySvg(size = 48, badge = "none", idPrefix = "palex-tray") {
  const dotColor =
    badge === "active"
      ? "#10b981"
      : badge === "warn"
        ? "#f59e0b"
        : null;
  const maskDef = dotColor
    ? `
    <mask id="${idPrefix}-dotcut" maskUnits="userSpaceOnUse" x="0" y="0" width="24" height="24">
      <rect x="0" y="0" width="24" height="24" fill="#ffffff" />
      <circle cx="19.8" cy="19.8" r="3.9" fill="#000000" />
    </mask>`
    : "";
  const maskAttr = dotColor ? ` mask="url(#${idPrefix}-dotcut)"` : "";
  const shiftAttr = dotColor ? ' transform="translate(-0.55 -0.55) scale(0.93)"' : "";
  const dotMarkup = dotColor
    ? `\n  <circle cx="19.8" cy="19.8" r="2.75" fill="${dotColor}" />`
    : "";

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none">
  <defs>
    <linearGradient id="${idPrefix}-knot" x1="3" y1="3" x2="21" y2="21" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#f59e0b" />
      <stop offset="48%" stop-color="#f97316" />
      <stop offset="100%" stop-color="#ec4899" />
    </linearGradient>${maskDef}
  </defs>
  <g${maskAttr}>
    <g${shiftAttr}>
      <path d="${CMD_PATH_TRAY}" stroke="url(#${idPrefix}-knot)" stroke-width="2.45" stroke-linecap="round" stroke-linejoin="round" />
    </g>
  </g>${dotMarkup}
</svg>
`;
}

function findBrowserBinary() {
  const candidates =
    process.platform === "win32"
      ? [
          "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
          "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
          "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
          "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
        ]
      : process.platform === "darwin"
        ? [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
          ]
        : [
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/microsoft-edge",
          ];

  for (const bin of candidates) {
    if (fs.existsSync(bin)) return bin;
  }
  throw new Error(
    "No local Chromium/Edge/Chrome binary found for headless SVG rasterization.",
  );
}

async function rasterizeBatch(jobs) {
  const browserBin = findBrowserBinary();
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "palex-raster-"));
  const results = new Map();

  let resolveDone;
  let rejectDone;
  const donePromise = new Promise((resolve, reject) => {
    resolveDone = resolve;
    rejectDone = reject;
  });

  const jobsPayload = JSON.stringify(
    jobs.map((j) => ({
      id: j.id,
      width: j.width,
      height: j.height,
      svg: j.svg,
      wantRgba: Boolean(j.wantRgba),
    })),
  );

  const html = `<!doctype html>
<html>
<head><meta charset="utf-8" /></head>
<body style="margin:0;background:transparent;">
<script>
const JOBS = ${jobsPayload};
function rasterizeOne(job) {
  return new Promise((resolve, reject) => {
    const xml = '<?xml version="1.0" encoding="UTF-8"?>\\n' + job.svg;
    const blob = new Blob([xml], { type: 'image/svg+xml;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const img = new Image();
    img.width = job.width;
    img.height = job.height;
    img.onload = () => {
      try {
        const canvas = document.createElement('canvas');
        canvas.width = job.width;
        canvas.height = job.height;
        const ctx = canvas.getContext('2d');
        ctx.clearRect(0, 0, job.width, job.height);
        ctx.imageSmoothingEnabled = true;
        ctx.imageSmoothingQuality = 'high';
        ctx.drawImage(img, 0, 0, job.width, job.height);
        const pngBase64 = canvas.toDataURL('image/png').split(',')[1];
        let rgbaBase64 = null;
        if (job.wantRgba) {
          const data = ctx.getImageData(0, 0, job.width, job.height).data;
          let binary = '';
          const chunk = 0x8000;
          for (let i = 0; i < data.length; i += chunk) {
            binary += String.fromCharCode.apply(null, data.subarray(i, i + chunk));
          }
          rgbaBase64 = btoa(binary);
        }
        URL.revokeObjectURL(url);
        resolve({ id: job.id, pngBase64, rgbaBase64 });
      } catch (err) {
        URL.revokeObjectURL(url);
        reject(err);
      }
    };
    img.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error('Image load failed for ' + job.id));
    };
    img.src = url;
  });
}
(async () => {
  try {
    for (const job of JOBS) {
      const out = await rasterizeOne(job);
      await fetch('/result', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(out),
      });
    }
    await fetch('/done', { method: 'POST', body: 'ok' });
  } catch (err) {
    await fetch('/error', { method: 'POST', body: String(err && err.stack ? err.stack : err) });
  }
})();
</script>
</body>
</html>`;

  const server = http.createServer((req, res) => {
    if (req.method === "GET" && req.url === "/") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(html);
      return;
    }
    if (req.method === "POST") {
      const chunks = [];
      req.on("data", (c) => chunks.push(c));
      req.on("end", () => {
        const body = Buffer.concat(chunks).toString("utf8");
        res.writeHead(200, { "Content-Type": "text/plain" });
        res.end("ok");
        if (req.url === "/result") {
          const parsed = JSON.parse(body);
          results.set(parsed.id, {
            png: Buffer.from(parsed.pngBase64, "base64"),
            rgba: parsed.rgbaBase64
              ? Buffer.from(parsed.rgbaBase64, "base64")
              : null,
          });
        } else if (req.url === "/done") {
          resolveDone();
        } else if (req.url === "/error") {
          rejectDone(new Error(`Browser rasterizer error: ${body}`));
        }
      });
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const child = spawn(
    browserBin,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-background-networking",
      "--disable-extensions",
      `--user-data-dir=${userDataDir}`,
      "--window-size=1280,720",
      `http://127.0.0.1:${port}/`,
    ],
    { stdio: "ignore" },
  );

  const timeout = setTimeout(() => {
    rejectDone(new Error("Headless browser rasterization timed out after 30s"));
  }, 30000);

  try {
    await donePromise;
  } finally {
    clearTimeout(timeout);
    try {
      child.kill();
    } catch {
      // ignore
    }
    server.close();
    setTimeout(() => {
      try {
        fs.rmSync(userDataDir, { recursive: true, force: true });
      } catch {
        // ignore
      }
    }, 300);
  }

  return results;
}

function encodeIcoBmpDib(width, height, rgba) {
  const headerSize = 40;
  const pixelBytes = width * height * 4;
  const andRowStride = Math.ceil(width / 32) * 4;
  const andMaskBytes = andRowStride * height;
  const buf = Buffer.alloc(headerSize + pixelBytes + andMaskBytes);

  buf.writeUInt32LE(headerSize, 0);
  buf.writeInt32LE(width, 4);
  buf.writeInt32LE(height * 2, 8);
  buf.writeUInt16LE(1, 12);
  buf.writeUInt16LE(32, 14);
  buf.writeUInt32LE(0, 16);
  buf.writeUInt32LE(pixelBytes + andMaskBytes, 20);

  let dst = headerSize;
  for (let y = height - 1; y >= 0; y--) {
    for (let x = 0; x < width; x++) {
      const src = (y * width + x) * 4;
      buf[dst++] = rgba[src + 2];
      buf[dst++] = rgba[src + 1];
      buf[dst++] = rgba[src];
      buf[dst++] = rgba[src + 3];
    }
  }

  const andStart = headerSize + pixelBytes;
  for (let y = height - 1; y >= 0; y--) {
    const rowOffset = andStart + (height - 1 - y) * andRowStride;
    for (let x = 0; x < width; x++) {
      if (rgba[(y * width + x) * 4 + 3] === 0) {
        buf[rowOffset + (x >> 3)] |= 0x80 >> (x & 7);
      }
    }
  }

  return buf;
}

function buildIcoBuffer(entries) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(entries.length, 4);

  const dirEntries = [];
  let offset = 6 + entries.length * 16;
  for (const entry of entries) {
    const dir = Buffer.alloc(16);
    dir.writeUInt8(entry.size >= 256 ? 0 : entry.size, 0);
    dir.writeUInt8(entry.size >= 256 ? 0 : entry.size, 1);
    dir.writeUInt8(0, 2);
    dir.writeUInt8(0, 3);
    dir.writeUInt16LE(1, 4);
    dir.writeUInt16LE(32, 6);
    dir.writeUInt32LE(entry.data.length, 8);
    dir.writeUInt32LE(offset, 12);
    dirEntries.push(dir);
    offset += entry.data.length;
  }

  return Buffer.concat([header, ...dirEntries, ...entries.map((e) => e.data)]);
}

function buildIcnsBuffer(chunks) {
  const blocks = chunks.map(({ type, data }) => {
    const head = Buffer.alloc(8);
    head.write(type, 0, 4, "ascii");
    head.writeUInt32BE(8 + data.length, 4);
    return Buffer.concat([head, data]);
  });
  const totalLen = 8 + blocks.reduce((acc, b) => acc + b.length, 0);
  const fileHead = Buffer.alloc(8);
  fileHead.write("icns", 0, 4, "ascii");
  fileHead.writeUInt32BE(totalLen, 4);
  return Buffer.concat([fileHead, ...blocks]);
}

function writeText(relPath, content) {
  const fullPath = path.join(REPO_ROOT, relPath);
  fs.mkdirSync(path.dirname(fullPath), { recursive: true });
  fs.writeFileSync(fullPath, content, "utf8");
}

function writeBin(relPath, buf) {
  const fullPath = path.join(REPO_ROOT, relPath);
  fs.mkdirSync(path.dirname(fullPath), { recursive: true });
  fs.writeFileSync(fullPath, buf);
}

async function main() {
  const masterSvg = buildMasterLogoSvg({ uid: "palex-master", size: 1024, shape: "macos" });
  const winTileSvg = buildMasterLogoSvg({ uid: "palex-win", size: 1024, shape: "win11" });
  const faviconSvg = buildMasterLogoSvg({ uid: "palex-fav", size: 32, shape: "full" });
  const monoTraySvg = buildMonoTraySvg();

  writeText("src-tauri/icons/logo.svg", masterSvg);
  writeText("src-tauri/icons/palex-tray.svg", monoTraySvg);
  writeText("public/favicon.svg", faviconSvg);

  const socialSvgPath = path.join(REPO_ROOT, "assets", "social-preview.svg");
  const hasSocialSvg = fs.existsSync(socialSvgPath);
  const socialSvg = hasSocialSvg ? fs.readFileSync(socialSvgPath, "utf8") : null;

  const jobs = [
    // macOS ICNS + Tauri PNGs (squircle optical framing)
    { id: "mac-16", width: 16, height: 16, svg: faviconSvg },
    { id: "mac-32", width: 32, height: 32, svg: masterSvg },
    { id: "mac-64", width: 64, height: 64, svg: masterSvg },
    { id: "mac-128", width: 128, height: 128, svg: masterSvg },
    { id: "mac-256", width: 256, height: 256, svg: masterSvg },
    { id: "mac-512", width: 512, height: 512, svg: masterSvg },
    { id: "mac-1024", width: 1024, height: 1024, svg: masterSvg },
    // Windows ICO layers (Win11 framing; 16-64px DIB + 128-256px PNG)
    { id: "ico-16", width: 16, height: 16, svg: faviconSvg, wantRgba: true },
    { id: "ico-24", width: 24, height: 24, svg: faviconSvg, wantRgba: true },
    { id: "ico-32", width: 32, height: 32, svg: winTileSvg, wantRgba: true },
    { id: "ico-48", width: 48, height: 48, svg: winTileSvg, wantRgba: true },
    { id: "ico-64", width: 64, height: 64, svg: winTileSvg, wantRgba: true },
    { id: "ico-128", width: 128, height: 128, svg: winTileSvg },
    { id: "ico-256", width: 256, height: 256, svg: winTileSvg },
    // All-platform full-color transparent tray icons (48x48 Win/Linux high-DPI + 44x44 @2x macOS)
    { id: "tray-color", width: 48, height: 48, svg: buildColorTraySvg(48, "none", "plt-idle") },
    { id: "tray-color-active", width: 48, height: 48, svg: buildColorTraySvg(48, "active", "plt-act") },
    { id: "tray-color-warn", width: 48, height: 48, svg: buildColorTraySvg(48, "warn", "plt-warn") },
    { id: "tray-color-2x", width: 44, height: 44, svg: buildColorTraySvg(44, "none", "plt2-idle") },
    { id: "tray-color-2x-active", width: 44, height: 44, svg: buildColorTraySvg(44, "active", "plt2-act") },
    { id: "tray-color-2x-warn", width: 44, height: 44, svg: buildColorTraySvg(44, "warn", "plt2-warn") },
  ];

  if (socialSvg) {
    jobs.push({ id: "social-preview", width: 1280, height: 640, svg: socialSvg });
  }

  const rendered = await rasterizeBatch(jobs);

  writeBin("src-tauri/icons/icon.png", rendered.get("mac-1024").png);
  writeBin("src-tauri/icons/32x32.png", rendered.get("mac-32").png);
  writeBin("src-tauri/icons/64x64.png", rendered.get("mac-64").png);
  writeBin("src-tauri/icons/128x128.png", rendered.get("mac-128").png);
  writeBin("src-tauri/icons/128x128@2x.png", rendered.get("mac-256").png);
  writeBin("src-tauri/icons/tray-color.png", rendered.get("tray-color").png);
  writeBin("src-tauri/icons/tray-color-active.png", rendered.get("tray-color-active").png);
  writeBin("src-tauri/icons/tray-color-warn.png", rendered.get("tray-color-warn").png);
  writeBin("src-tauri/icons/tray-color-2x.png", rendered.get("tray-color-2x").png);
  writeBin("src-tauri/icons/tray-color-2x-active.png", rendered.get("tray-color-2x-active").png);
  writeBin("src-tauri/icons/tray-color-2x-warn.png", rendered.get("tray-color-2x-warn").png);

  if (socialSvg && rendered.has("social-preview")) {
    writeBin("assets/social-preview.png", rendered.get("social-preview").png);
  }

  // Clean up legacy monochrome tray PNGs so only active brand assets remain
  for (const stale of [
    "tray-icon.png",
    "tray-template.png",
    "tray-template-active.png",
    "tray-template-warn.png",
    "tray-light.png",
    "tray-light-active.png",
    "tray-light-warn.png",
    "tray-dark.png",
    "tray-dark-active.png",
    "tray-dark-warn.png",
  ]) {
    const p = path.join(REPO_ROOT, "src-tauri", "icons", stale);
    if (fs.existsSync(p)) fs.unlinkSync(p);
  }

  const icoBuf = buildIcoBuffer([
    { size: 16, data: encodeIcoBmpDib(16, 16, rendered.get("ico-16").rgba) },
    { size: 24, data: encodeIcoBmpDib(24, 24, rendered.get("ico-24").rgba) },
    { size: 32, data: encodeIcoBmpDib(32, 32, rendered.get("ico-32").rgba) },
    { size: 48, data: encodeIcoBmpDib(48, 48, rendered.get("ico-48").rgba) },
    { size: 64, data: encodeIcoBmpDib(64, 64, rendered.get("ico-64").rgba) },
    { size: 128, data: rendered.get("ico-128").png },
    { size: 256, data: rendered.get("ico-256").png },
  ]);
  writeBin("src-tauri/icons/icon.ico", icoBuf);

  let icnsSize = 0;
  if (process.platform === "darwin") {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "palex-icns-"));
    const iconsetDir = path.join(tmpDir, "Palex.iconset");
    fs.mkdirSync(iconsetDir, { recursive: true });
    const iconsetFiles = {
      "icon_16x16.png": rendered.get("mac-16").png,
      "icon_16x16@2x.png": rendered.get("mac-32").png,
      "icon_32x32.png": rendered.get("mac-32").png,
      "icon_32x32@2x.png": rendered.get("mac-64").png,
      "icon_128x128.png": rendered.get("mac-128").png,
      "icon_128x128@2x.png": rendered.get("mac-256").png,
      "icon_256x256.png": rendered.get("mac-256").png,
      "icon_256x256@2x.png": rendered.get("mac-512").png,
      "icon_512x512.png": rendered.get("mac-512").png,
      "icon_512x512@2x.png": rendered.get("mac-1024").png,
    };
    for (const [name, buf] of Object.entries(iconsetFiles)) {
      fs.writeFileSync(path.join(iconsetDir, name), buf);
    }
    const outIcns = path.join(REPO_ROOT, "src-tauri", "icons", "icon.icns");
    execFileSync("iconutil", ["-c", "icns", "-o", outIcns, iconsetDir], {
      stdio: "inherit",
    });
    icnsSize = fs.statSync(outIcns).size;
    fs.rmSync(tmpDir, { recursive: true, force: true });
  } else {
    const icnsBuf = buildIcnsBuffer([
      { type: "ic11", data: rendered.get("mac-32").png },
      { type: "ic12", data: rendered.get("mac-64").png },
      { type: "ic07", data: rendered.get("mac-128").png },
      { type: "ic13", data: rendered.get("mac-256").png },
      { type: "ic08", data: rendered.get("mac-256").png },
      { type: "ic14", data: rendered.get("mac-512").png },
      { type: "ic09", data: rendered.get("mac-512").png },
      { type: "ic10", data: rendered.get("mac-1024").png },
    ]);
    writeBin("src-tauri/icons/icon.icns", icnsBuf);
    icnsSize = icnsBuf.length;
  }

  console.log(
    `Generated Palex assets successfully: logo.svg, palex-tray.svg, favicon.svg, 5 PNG sizes, icon.ico (${icoBuf.length} B), icon.icns (${icnsSize} B), 6 full-color tray PNGs${socialSvg ? ", social-preview.png" : ""}.`,
  );
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
