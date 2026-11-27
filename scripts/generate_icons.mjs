#!/usr/bin/env node
// Deterministic zero-dependency Palex brand icon & tray asset generator.
// Renders the approved Option 3 Twin-Sync Interlock emblem on the Terracotta
// Accent Tile to:
//   - src-tauri/icons/logo.svg                 (1024x1024 master vector)
//   - public/favicon.svg                       (32x32 full-bleed web favicon vector)
//   - src-tauri/icons/icon.png                 (1024x1024 4x4 MSAA master PNG)
//   - src-tauri/icons/tray-icon.png            (44x44 6x6 MSAA monochrome template PNG)
//   - src-tauri/icons/tray-{template,light,dark}{,-active,-warn}.png (9 tray variants)

import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..");
const ICONS_DIR = path.join(ROOT, "src-tauri", "icons");
const PUBLIC_DIR = path.join(ROOT, "public");

// --- Minimal pure-JS PNG encoder (RGBA8) ---

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const typeBuf = Buffer.from(type, "ascii");
  const lenBuf = Buffer.alloc(4);
  lenBuf.writeUInt32BE(data.length, 0);
  const crcInput = Buffer.concat([typeBuf, data]);
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(crcInput), 0);
  return Buffer.concat([lenBuf, typeBuf, data, crcBuf]);
}

function encodeRgbaPng(width, height, rgba) {
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const stride = width * 4;
  const raw = Buffer.alloc((stride + 1) * height);
  for (let y = 0; y < height; y++) {
    const dst = y * (stride + 1);
    raw[dst] = 0; // filter: None
    rgba.copy(raw, dst + 1, y * stride, (y + 1) * stride);
  }
  const compressed = zlib.deflateSync(raw, { level: 9 });

  return Buffer.concat([
    sig,
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", compressed),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

function encodeIco(entries) {
  const count = entries.length;
  const headerSize = 6 + count * 16;
  const header = Buffer.alloc(headerSize);
  header.writeUInt16LE(0, 0); // reserved
  header.writeUInt16LE(1, 2); // type: ICO
  header.writeUInt16LE(count, 4);

  let offset = headerSize;
  const payloads = [];
  for (let i = 0; i < count; i++) {
    const { size, png } = entries[i];
    const dirOff = 6 + i * 16;
    header[dirOff] = size >= 256 ? 0 : size;
    header[dirOff + 1] = size >= 256 ? 0 : size;
    header[dirOff + 2] = 0; // color palette
    header[dirOff + 3] = 0; // reserved
    header.writeUInt16LE(1, dirOff + 4); // planes
    header.writeUInt16LE(32, dirOff + 6); // bits per pixel
    header.writeUInt32LE(png.length, dirOff + 8);
    header.writeUInt32LE(offset, dirOff + 12);
    offset += png.length;
    payloads.push(png);
  }

  return Buffer.concat([header, ...payloads]);
}

// --- Exact 2D geometry primitives ---

function clamp(v, lo, hi) {
  return v < lo ? lo : v > hi ? hi : v;
}

function lerp(a, b, t) {
  return a + (b - a) * t;
}

function sdRoundedBox(px, py, cx, cy, hx, hy, r) {
  const qx = Math.abs(px - cx) - (hx - r);
  const qy = Math.abs(py - cy) - (hy - r);
  const outDist = Math.hypot(Math.max(qx, 0), Math.max(qy, 0));
  const inDist = Math.min(Math.max(qx, qy), 0);
  return outDist + inDist - r;
}

function sdCircle(px, py, cx, cy, r) {
  return Math.hypot(px - cx, py - cy) - r;
}

// Exact point-in-Bezier test for a 4-fold symmetric cubic Bezier 4-point spark
// centered at (cx, cy) with tip radius r and quadrant control points
// P0=(0, r), P1=(c1, c2), P2=(c2, c1), P3=(r, 0).
function isInsideFourPointSpark(px, py, cx, cy, r, c1, c2) {
  const ax = Math.abs(px - cx);
  const ay = Math.abs(py - cy);
  if (ax > r || ay > r || ax + ay > r) return false;
  if (ax === 0) return ay <= r;
  if (ay === 0) return ax <= r;

  let lo = 0;
  let hi = 1;
  for (let i = 0; i < 16; i++) {
    const t = (lo + hi) * 0.5;
    const u = 1 - t;
    const x = 3 * u * u * t * c1 + 3 * u * t * t * c2 + t * t * t * r;
    if (x < ax) {
      lo = t;
    } else {
      hi = t;
    }
  }
  const t = (lo + hi) * 0.5;
  const u = 1 - t;
  const y = u * u * u * r + 3 * u * u * t * c2 + 3 * u * t * t * c1;
  return ay <= y;
}

// Renders the exact 1024x1024 Twin-Sync Interlock master icon with 4x4 MSAA.
function renderAppIconPng(size) {
  const rgba = Buffer.alloc(size * size * 4);
  const samples = 4;
  const invSamples = 1 / (samples * samples);
  const invScale = 1024 / size;

  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let accR = 0;
      let accG = 0;
      let accB = 0;
      let accA = 0;

      for (let sy = 0; sy < samples; sy++) {
        const v = (y + (sy + 0.5) / samples) * invScale;
        for (let sx = 0; sx < samples; sx++) {
          const u = (x + (sx + 0.5) / samples) * invScale;

          // 832x832 Terracotta Accent Tile squircle (rx=196, centered at 512,512)
          const tileDist = sdRoundedBox(u, v, 512, 512, 416, 416, 196);
          if (tileDist > 0) {
            continue;
          }

          // Base vertical terracotta gradient (#e25d3f -> #ba391f)
          const tBg = clamp((v - 96) / 832, 0, 1);
          let r = lerp(226, 186, tBg);
          let g = lerp(93, 57, tBg);
          let b = lerp(63, 31, tBg);

          // Soft upper-left warm radial glow (#ffd5bc)
          const glowD = Math.hypot(u - 340, v - 260) / 540;
          if (glowD < 1) {
            const glowA = (1 - glowD) * 0.24;
            r = lerp(r, 255, glowA);
            g = lerp(g, 213, glowA);
            b = lerp(b, 188, glowA);
          }

          // Subtle warm inner rim (#fff6ee at 0.20 opacity, 4px stroke inside edge)
          if (tileDist >= -4) {
            r = lerp(r, 255, 0.2);
            g = lerp(g, 246, 0.2);
            b = lerp(b, 238, 0.2);
          }

          // Upper-left frosted warm-paper rounded card (218..606, 226..614, rx=108)
          if (sdRoundedBox(u, v, 412, 420, 194, 194, 108) <= 0) {
            r = lerp(r, 251, 0.48);
            g = lerp(g, 250, 0.48);
            b = lerp(b, 248, 0.48);
          }

          // Subtle accent dot on upper-left card (cx=342, cy=346, r=34)
          if (sdCircle(u, v, 342, 346, 34) <= 0) {
            r = lerp(r, 251, 0.92);
            g = lerp(g, 250, 0.92);
            b = lerp(b, 248, 0.92);
          }

          // Soft warm drop shadow under lower-right card (418..806, 428..816, rx=108)
          if (sdRoundedBox(u, v, 612, 622, 194, 194, 108) <= 0) {
            r = lerp(r, 124, 0.22);
            g = lerp(g, 33, 0.22);
            b = lerp(b, 16, 0.22);
          }

          // Lower-right primary warm-paper rounded card (#ffffff -> #f6f0e6)
          if (sdRoundedBox(u, v, 612, 604, 194, 194, 108) <= 0) {
            const tPaper = clamp((v - 410) / 388, 0, 1);
            r = lerp(255, 246, tPaper);
            g = lerp(255, 240, tPaper);
            b = lerp(255, 230, tPaper);
          }

          // Warm overlap tint lens (418..606, 410..614, rx=64, #df583b at 0.14)
          if (sdRoundedBox(u, v, 512, 512, 94, 102, 64) <= 0) {
            r = lerp(r, 223, 0.14);
            g = lerp(g, 88, 0.14);
            b = lerp(b, 59, 0.14);
          }

          // Central terracotta 4-point sync spark (#cf4529)
          if (isInsideFourPointSpark(u, v, 512, 510, 80, 9, 23)) {
            r = 207;
            g = 69;
            b = 41;
          }

          // Subtle lower-right content bar (498..722, 654..698, rx=22, #cf4529 at 0.28)
          if (sdRoundedBox(u, v, 610, 676, 112, 22, 22) <= 0) {
            r = lerp(r, 207, 0.28);
            g = lerp(g, 69, 0.28);
            b = lerp(b, 41, 0.28);
          }

          accR += r;
          accG += g;
          accB += b;
          accA += 255;
        }
      }

      const idx = (y * size + x) * 4;
      const alpha = accA * invSamples;
      if (alpha > 0.5) {
        const weight = accA > 0 ? 255 / accA : 0;
        rgba[idx] = clamp(Math.round(accR * weight), 0, 255);
        rgba[idx + 1] = clamp(Math.round(accG * weight), 0, 255);
        rgba[idx + 2] = clamp(Math.round(accB * weight), 0, 255);
        rgba[idx + 3] = clamp(Math.round(alpha), 0, 255);
      }
    }
  }

  return encodeRgbaPng(size, size, rgba);
}

// Renders a crisp MSAA Twin-Sync Interlock tray PNG with optional bottom-right
// status indicator dot carved cleanly out of the mark for high-DPI legibility.
function renderTrayVariantPng(size, options = {}) {
  const {
    inkRgb = [43, 41, 38],
    dotRgb = null,
    secondaryAlpha = 0.45,
  } = options;
  const rgba = Buffer.alloc(size * size * 4);
  const samples = 6;
  const invSamples = 1 / (samples * samples);
  const invScale = 24 / size;

  const dotCx = 19.2;
  const dotCy = 19.2;
  const dotR = 3.1;
  const cutoutR = 4.45;

  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let accR = 0;
      let accG = 0;
      let accB = 0;
      let accA = 0;

      for (let sy = 0; sy < samples; sy++) {
        const v = (y + (sy + 0.5) / samples) * invScale;
        for (let sx = 0; sx < samples; sx++) {
          const u = (x + (sx + 0.5) / samples) * invScale;

          if (dotRgb) {
            const distDot = sdCircle(u, v, dotCx, dotCy, dotR);
            if (distDot <= 0) {
              accR += dotRgb[0] * 255;
              accG += dotRgb[1] * 255;
              accB += dotRgb[2] * 255;
              accA += 255;
              continue;
            }
            // Transparent cutout ring around the status dot for contrast on any bar.
            if (sdCircle(u, v, dotCx, dotCy, cutoutR) <= 0) {
              continue;
            }
          }

          // Upper-left card (x=3.2..14.4, y=3.4..14.6, rx=3.2)
          const inUpperLeft = sdRoundedBox(u, v, 8.8, 9.0, 5.6, 5.6, 3.2) <= 0;

          // Lower-right card (x=9.2..20.8, y=9.4..21.0, rx=3.4) with 4-point spark cutout
          const inLowerRightBox = sdRoundedBox(u, v, 15.0, 15.2, 5.8, 5.8, 3.4) <= 0;
          const inSparkHole =
            inLowerRightBox && isInsideFourPointSpark(u, v, 15.0, 14.4, 2.6, 0.35, 0.8);
          const inLowerRight = inLowerRightBox && !inSparkHole;

          let sampleAlpha = 0;
          if (inUpperLeft) sampleAlpha = secondaryAlpha;
          if (inLowerRight) sampleAlpha = 1.0;

          if (sampleAlpha > 0) {
            const a255 = sampleAlpha * 255;
            accR += inkRgb[0] * a255;
            accG += inkRgb[1] * a255;
            accB += inkRgb[2] * a255;
            accA += a255;
          }
        }
      }

      const idx = (y * size + x) * 4;
      const alpha = accA * invSamples;
      if (alpha > 0.5) {
        rgba[idx] = clamp(Math.round(accR / accA), 0, 255);
        rgba[idx + 1] = clamp(Math.round(accG / accA), 0, 255);
        rgba[idx + 2] = clamp(Math.round(accB / accA), 0, 255);
        rgba[idx + 3] = clamp(Math.round(alpha), 0, 255);
      }
    }
  }

  return encodeRgbaPng(size, size, rgba);
}

function renderTrayTemplatePng(size) {
  return renderTrayVariantPng(size, {
    inkRgb: [43, 41, 38],
    dotRgb: null,
    secondaryAlpha: 0.45,
  });
}

function buildMasterSvgBody() {
  return [
    "  <defs>",
    '    <linearGradient id="palex-bg" x1="512" y1="96" x2="512" y2="928" gradientUnits="userSpaceOnUse">',
    '      <stop offset="0%" stop-color="#e25d3f" />',
    '      <stop offset="100%" stop-color="#ba391f" />',
    "    </linearGradient>",
    '    <radialGradient id="palex-glow" cx="340" cy="260" r="540" gradientUnits="userSpaceOnUse">',
    '      <stop offset="0%" stop-color="#ffd5bc" stop-opacity="0.24" />',
    '      <stop offset="100%" stop-color="#ffd5bc" stop-opacity="0" />',
    "    </radialGradient>",
    '    <linearGradient id="palex-paper" x1="612" y1="410" x2="612" y2="798" gradientUnits="userSpaceOnUse">',
    '      <stop offset="0%" stop-color="#ffffff" />',
    '      <stop offset="100%" stop-color="#f6f0e6" />',
    "    </linearGradient>",
    "  </defs>",
    '  <rect x="96" y="96" width="832" height="832" rx="196" fill="url(#palex-bg)" />',
    '  <rect x="96" y="96" width="832" height="832" rx="196" fill="url(#palex-glow)" />',
    '  <rect x="98" y="98" width="828" height="828" rx="194" stroke="#fff6ee" stroke-opacity="0.20" stroke-width="4" />',
    '  <rect x="218" y="226" width="388" height="388" rx="108" fill="#fbfaf8" opacity="0.48" />',
    '  <circle cx="342" cy="346" r="34" fill="#fbfaf8" opacity="0.92" />',
    '  <rect x="418" y="428" width="388" height="388" rx="108" fill="#7c2110" opacity="0.22" />',
    '  <rect x="418" y="410" width="388" height="388" rx="108" fill="url(#palex-paper)" />',
    '  <rect x="418" y="410" width="188" height="204" rx="64" fill="#df583b" opacity="0.14" />',
    '  <path d="M512 430 C521 487 535 501 592 510 C535 519 521 533 512 590 C503 533 489 519 432 510 C489 501 503 487 512 430 Z" fill="#cf4529" />',
    '  <rect x="498" y="654" width="224" height="44" rx="22" fill="#cf4529" opacity="0.28" />',
  ];
}

function buildMasterSvg() {
  return [
    '<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024" fill="none">',
    ...buildMasterSvgBody(),
    "</svg>",
    "",
  ].join("\n");
}

function buildFaviconSvg() {
  return [
    '<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="96 96 832 832" fill="none">',
    ...buildMasterSvgBody(),
    "</svg>",
    "",
  ].join("\n");
}

function main() {
  fs.mkdirSync(ICONS_DIR, { recursive: true });
  fs.mkdirSync(PUBLIC_DIR, { recursive: true });

  const svgPath = path.join(ICONS_DIR, "logo.svg");
  const faviconPath = path.join(PUBLIC_DIR, "favicon.svg");
  const masterPngPath = path.join(ICONS_DIR, "icon.png");
  const trayPngPath = path.join(ICONS_DIR, "tray-icon.png");
  const icoPath = path.join(ICONS_DIR, "icon.ico");

  fs.writeFileSync(svgPath, buildMasterSvg(), "utf8");
  fs.writeFileSync(faviconPath, buildFaviconSvg(), "utf8");
  fs.writeFileSync(masterPngPath, renderAppIconPng(1024));
  fs.writeFileSync(trayPngPath, renderTrayTemplatePng(44));

  // 9 state-aware tray icon variants (macOS template + light/dark taskbar x idle/active/warn).
  const trayVariants = [
    { name: "tray-template.png", size: 44, inkRgb: [43, 41, 38], dotRgb: null, secondaryAlpha: 0.45 },
    { name: "tray-template-active.png", size: 44, inkRgb: [43, 41, 38], dotRgb: [45, 134, 83], secondaryAlpha: 0.48 },
    { name: "tray-template-warn.png", size: 44, inkRgb: [43, 41, 38], dotRgb: [217, 119, 6], secondaryAlpha: 0.48 },
    { name: "tray-light.png", size: 44, inkRgb: [43, 41, 38], dotRgb: null, secondaryAlpha: 0.48 },
    { name: "tray-light-active.png", size: 44, inkRgb: [43, 41, 38], dotRgb: [45, 134, 83], secondaryAlpha: 0.48 },
    { name: "tray-light-warn.png", size: 44, inkRgb: [43, 41, 38], dotRgb: [217, 119, 6], secondaryAlpha: 0.48 },
    { name: "tray-dark.png", size: 44, inkRgb: [251, 250, 248], dotRgb: null, secondaryAlpha: 0.56 },
    { name: "tray-dark-active.png", size: 44, inkRgb: [251, 250, 248], dotRgb: [74, 222, 128], secondaryAlpha: 0.56 },
    { name: "tray-dark-warn.png", size: 44, inkRgb: [251, 250, 248], dotRgb: [251, 191, 36], secondaryAlpha: 0.56 },
  ];
  for (const variant of trayVariants) {
    const outPath = path.join(ICONS_DIR, variant.name);
    fs.writeFileSync(
      outPath,
      renderTrayVariantPng(variant.size, {
        inkRgb: variant.inkRgb,
        dotRgb: variant.dotRgb,
        secondaryAlpha: variant.secondaryAlpha,
      }),
    );
    console.log(`Generated ${path.relative(ROOT, outPath)} (${variant.size}x${variant.size})`);
  }

  const icoSizes = [16, 24, 32, 48, 64, 128, 256];
  const icoEntries = icoSizes.map((size) => ({
    size,
    png: renderAppIconPng(size),
  }));
  fs.writeFileSync(icoPath, encodeIco(icoEntries));

  console.log(`Generated ${path.relative(ROOT, svgPath)}`);
  console.log(`Generated ${path.relative(ROOT, faviconPath)}`);
  console.log(`Generated ${path.relative(ROOT, masterPngPath)} (1024x1024)`);
  console.log(`Generated ${path.relative(ROOT, trayPngPath)} (44x44 template)`);
  console.log(`Generated ${path.relative(ROOT, icoPath)} (${icoSizes.join(",")})`);
}

main();
