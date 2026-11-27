#!/usr/bin/env node
// Deterministic zero-dependency Palex app & tray icon generator.
// Renders the warm-terracotta geometric "P" brand mark (matching Icons.tsx)
// to 1024x1024 master SVG/PNG and 44x44 monochrome macOS template tray PNG.

import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..");
const ICONS_DIR = path.join(ROOT, "src-tauri", "icons");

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

// --- Analytic 2D SDF primitives ---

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

function sdBox(px, py, x0, y0, x1, y1) {
  const cx = (x0 + x1) * 0.5;
  const cy = (y0 + y1) * 0.5;
  const hx = (x1 - x0) * 0.5;
  const hy = (y1 - y0) * 0.5;
  const dx = Math.abs(px - cx) - hx;
  const dy = Math.abs(py - cy) - hy;
  return Math.hypot(Math.max(dx, 0), Math.max(dy, 0)) + Math.min(Math.max(dx, dy), 0);
}

function sdCircle(px, py, cx, cy, r) {
  return Math.hypot(px - cx, py - cy) - r;
}

// Exact geometric Palex "P" glyph + accent dot in 24x24 viewBox coordinates
// matching PalexLogoMark in src/components/Icons.tsx.
function evalPalexMark(u, v) {
  // Vertical stem: x in [7.0, 9.6], y in [5.5, 19.8] with radius 1.3 top-left and bottom caps
  const stem = sdRoundedBox(u, v, 8.3, 12.65, 1.3, 7.15, 1.3);

  // Top-right corner of stem joins seamlessly with outer bowl
  const stemTopJoin = sdBox(u, v, 8.3, 5.5, 13.2, 14.7);
  const bowlOuterCap = sdCircle(u, v, 13.2, 10.1, 4.6);
  const outerShape = Math.min(stem, stemTopJoin, bowlOuterCap);

  // Inner counter cutout: x in [9.6, 13.1] + semicircle at (13.1, 10.1), r = 2.1
  const holeRect = sdBox(u, v, 9.6, 8.0, 13.1, 12.2);
  const holeCap = sdCircle(u, v, 13.1, 10.1, 2.1);
  const innerHole = Math.min(holeRect, holeCap);

  // Subtract inner hole from outer P silhouette
  const letterP = Math.max(outerShape, -innerHole);

  // Accent dot at (17.8, 17.6), r = 1.9
  const dot = sdCircle(u, v, 17.8, 17.6, 1.9);

  return { letterP, dot };
}

function renderAppIconPng(size) {
  const rgba = Buffer.alloc(size * size * 4);
  const samples = 4; // 4x4 MSAA per pixel
  const invSamples = 1 / (samples * samples);

  // macOS Big Sur+ squircle framing: 832x832 centered in 1024x1024 (96px margin)
  const scale = size / 1024;
  const cx = size * 0.5;
  const cy = size * 0.5;
  const halfBox = 416 * scale;
  const cornerR = 186 * scale;

  // Glyph 24x24 viewBox mapped into 600x600 centered box inside the squircle
  const glyphSpan = 600 * scale;
  const glyphX0 = cx - glyphSpan * 0.5;
  const glyphY0 = cy - glyphSpan * 0.5;

  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let accR = 0;
      let accG = 0;
      let accB = 0;
      let accA = 0;

      for (let sy = 0; sy < samples; sy++) {
        for (let sx = 0; sx < samples; sx++) {
          const px = x + (sx + 0.5) / samples;
          const py = y + (sy + 0.5) / samples;

          const tileDist = sdRoundedBox(px, py, cx, cy, halfBox, halfBox, cornerR);
          if (tileDist > 0) {
            continue;
          }

          // Vertical warm terracotta gradient (#dc5336 -> #bd3b20)
          const tGrad = clamp((py - (cy - halfBox)) / (2 * halfBox), 0, 1);
          let r = lerp(220, 189, tGrad);
          let g = lerp(83, 59, tGrad);
          let b = lerp(54, 32, tGrad);

          // Subtle warm radial glow near upper-left for studio depth
          const glowDist = Math.hypot((px - (cx - 140 * scale)) / (520 * scale), (py - (cy - 220 * scale)) / (460 * scale));
          const glow = Math.max(0, 1 - glowDist);
          const glowAmt = glow * glow * 0.14;
          r = lerp(r, 255, glowAmt);
          g = lerp(g, 198, glowAmt);
          b = lerp(b, 165, glowAmt);

          // Smooth directional inner bevel: warm light top rim fading cleanly into subtle bottom edge
          const rimFactor = clamp(1 - Math.abs(tileDist + 2 * scale) / (2.5 * scale), 0, 1);
          if (rimFactor > 0) {
            const topWeight = clamp((0.5 - tGrad) * 2.4, 0, 1);
            const bottomWeight = clamp((tGrad - 0.5) * 2.4, 0, 1);
            if (topWeight > 0) {
              const s = rimFactor * topWeight * 0.2;
              r = lerp(r, 255, s);
              g = lerp(g, 245, s);
              b = lerp(b, 236, s);
            }
            if (bottomWeight > 0) {
              const s = rimFactor * bottomWeight * 0.16;
              r = lerp(r, 98, s);
              g = lerp(g, 24, s);
              b = lerp(b, 12, s);
            }
          }

          // Soft warm drop shadow behind glyph
          const su = ((px - glyphX0) / glyphSpan) * 24;
          const sv = ((py - 10 * scale - glyphY0) / glyphSpan) * 24;
          const shadowEval = evalPalexMark(su, sv);
          const shadowD = Math.min(shadowEval.letterP, shadowEval.dot);
          if (shadowD < 0.7) {
            const sAlpha = clamp((0.7 - shadowD) / 1.4, 0, 1) * 0.18;
            r = lerp(r, 78, sAlpha);
            g = lerp(g, 22, sAlpha);
            b = lerp(b, 12, sAlpha);
          }

          // Foreground geometric P mark + accent dot in Warm Paper (#fbfaf8)
          const u = ((px - glyphX0) / glyphSpan) * 24;
          const v = ((py - glyphY0) / glyphSpan) * 24;
          const { letterP, dot } = evalPalexMark(u, v);

          if (letterP <= 0) {
            r = 251;
            g = 250;
            b = 248;
          } else if (dot <= 0) {
            // Soft warm parchment dot (90% opacity over terracotta)
            r = lerp(r, 251, 0.9);
            g = lerp(g, 246, 0.9);
            b = lerp(b, 240, 0.9);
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

// 44x44 (@2x Retina) monochrome template PNG for macOS menu bar & Windows tray.
function renderTrayTemplatePng(size) {
  const rgba = Buffer.alloc(size * size * 4);
  const samples = 4;
  const invSamples = 1 / (samples * samples);

  const margin = size * 0.12;
  const span = size - margin * 2;

  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let accA = 0;
      for (let sy = 0; sy < samples; sy++) {
        for (let sx = 0; sx < samples; sx++) {
          const px = x + (sx + 0.5) / samples;
          const py = y + (sy + 0.5) / samples;
          const u = ((px - margin) / span) * 24;
          const v = ((py - margin) / span) * 24;
          const { letterP, dot } = evalPalexMark(u, v);
          if (letterP <= 0 || dot <= 0) {
            accA += 255;
          }
        }
      }
      const idx = (y * size + x) * 4;
      const alpha = clamp(Math.round(accA * invSamples), 0, 255);
      // Warm dark ink RGB (macOS template mode uses alpha channel only; Windows uses RGB+A)
      rgba[idx] = 43;
      rgba[idx + 1] = 41;
      rgba[idx + 2] = 38;
      rgba[idx + 3] = alpha;
    }
  }

  return encodeRgbaPng(size, size, rgba);
}

function buildMasterSvg() {
  return [
    '<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024" fill="none">',
    "  <defs>",
    '    <linearGradient id="palex-bg" x1="512" y1="96" x2="512" y2="928" gradientUnits="userSpaceOnUse">',
    '      <stop offset="0%" stop-color="#dc5336" />',
    '      <stop offset="100%" stop-color="#bd3b20" />',
    "    </linearGradient>",
    '    <radialGradient id="palex-glow" cx="372" cy="292" r="500" gradientUnits="userSpaceOnUse">',
    '      <stop offset="0%" stop-color="#ffc6a5" stop-opacity="0.16" />',
    '      <stop offset="100%" stop-color="#ffc6a5" stop-opacity="0" />',
    "    </radialGradient>",
    "  </defs>",
    '  <rect x="96" y="96" width="832" height="832" rx="186" fill="url(#palex-bg)" />',
    '  <rect x="96" y="96" width="832" height="832" rx="186" fill="url(#palex-glow)" />',
    '  <rect x="98" y="98" width="828" height="828" rx="184" stroke="#fff5ec" stroke-opacity="0.16" stroke-width="4" />',
    '  <g transform="translate(212 212) scale(25)">',
    '    <path d="M7 5.5h6.2a4.6 4.6 0 0 1 0 9.2H9.6v3.8a1.3 1.3 0 0 1-2.6 0V6.8A1.3 1.3 0 0 1 8.3 5.5H7Zm2.6 2.5v4.2h3.5a2.1 2.1 0 0 0 0-4.2H9.6Z" fill="#fbfaf8" />',
    '    <circle cx="17.8" cy="17.6" r="1.9" fill="#fbf6f0" opacity="0.9" />',
    "  </g>",
    "</svg>",
    "",
  ].join("\n");
}

function main() {
  fs.mkdirSync(ICONS_DIR, { recursive: true });

  const svgPath = path.join(ICONS_DIR, "logo.svg");
  const masterPngPath = path.join(ICONS_DIR, "icon.png");
  const trayPngPath = path.join(ICONS_DIR, "tray-icon.png");

  fs.writeFileSync(svgPath, buildMasterSvg(), "utf8");
  fs.writeFileSync(masterPngPath, renderAppIconPng(1024));
  fs.writeFileSync(trayPngPath, renderTrayTemplatePng(44));

  console.log(`Generated ${path.relative(ROOT, svgPath)}`);
  console.log(`Generated ${path.relative(ROOT, masterPngPath)} (1024x1024)`);
  console.log(`Generated ${path.relative(ROOT, trayPngPath)} (44x44 template)`);
}

main();
