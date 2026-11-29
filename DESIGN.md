---
name: "Palex"
description: "Low-memory cross-platform command palette launcher and cross-device clipboard sync utility"
preset: "04-notion-arc-warm"
pinned: true
accent_override: null
colors:
  bg-canvas-light: "#fbfaf8"
  bg-canvas-dark: "#1f1e1c"
  accent-light: "#cf4529"
  accent-dark: "#f0785d"
  text-primary-light: "#2b2926"
  text-primary-dark: "#eeeae3"
typography:
  body:
    fontFamily: "\"Segoe UI Variable Text\", \"Segoe UI Variable\", \"Segoe UI\", \"Inter\", \"Microsoft YaHei UI\", \"PingFang SC\", system-ui, sans-serif"
    fontSize: "13.5px"
    fontWeight: 400
    lineHeight: 1.45
  mono:
    fontFamily: "ui-monospace, \"Cascadia Mono\", Consolas, monospace"
    fontSize: "12px"
    fontWeight: 400
rounded:
  sm: "9px"
  md: "10px"
  lg: "14px"
spacing:
  unit: "4px"
---

# Design System: Palex

## Overview

**Pinned Visual World:** Locked to `ui-style-presets/04-notion-arc-warm` (`pinned: true`).
Do not re-roll or substitute this aesthetic in `impeccable` or `interface-design`.
Use those skills strictly for craft quality, states, accessibility, and audits.

**Creative North Star:** "Warm Paper Studio Workspace" -- approachable, organic warmth where warm parchment neutrals, soft rounded surfaces, harmonious low-saturation pastel tags, gentle hover-reveal actions, and tactile spring micro-motion make a daily launcher and clipboard companion feel calm and human.

## Colors

Canonical token source: `src/styles/tokens.css` (copied verbatim from `ui-style-presets/resources/tokens/04-notion-arc-warm.css`).

- **Light surfaces**: warm cream paper canvas `#fbfaf8`, warm linen chrome/sidebar `#f5f3ef`, crisp card surface `#ffffff`, subtle surface `#f8f6f2`, warm selected row `#f1ede6`.
- **Dark surfaces**: warm espresso charcoal canvas `#1f1e1c`, warm stone chrome/sidebar `#262523`, elevated card `#2a2927`, subtle surface `#302e2b`, selected row `#34322e`.
- **Accent**: Terracotta `#cf4529` (dot `#e2573a`, on-accent `#ffffff`) in Light; Coral `#f0785d` (on-accent `#1f1e1c`) in Dark.
- **Warm-tinted alpha hairlines**: Light uses `rgba(70, 52, 28, 0.055-0.20)`; Dark uses `rgba(255, 240, 220, 0.055-0.17)`.
- **9 calibrated pastel tag pairs**: `--notion-{sand,sage,sky,lilac,butter,rose,teal,peach,gray}-{bg,fg}` mapped to item categories (Apps, Commands, Text, Images, Links, Devices, Pinned, Sync Status).

## Typography

- **Sans**: `"Segoe UI Variable Text", "Segoe UI Variable", "Segoe UI", "Inter", "Microsoft YaHei UI", "PingFang SC", system-ui, sans-serif`, `13.5px / 1.45` body with `600`/`700` headings and control labels.
- **Mono**: `ui-monospace, "Cascadia Mono", Consolas, monospace`, `12px` for keycap shortcuts, SHA-256 digests, byte sizes, and sync cursors.
- **Scale**: `11.5px-12px` tags/metadata (`600`), `13px-13.5px` controls/body, `14px` result row titles (`600`), `17px` dialog titles (`700`), `25px` settings page titles (`700`, `-0.02em`).
- **Numeric discipline**: `font-variant-numeric: tabular-nums` (`.ui-tabular`) on all counts, byte sizes, timestamps, and sync latencies.

## Layout

- **Command Palette Window (Primary Hotkey Overlay)**:
  - Compact floating warm-paper panel (`680px` wide, `460px` max height, `18px` outer radius, `--ui-shadow-modal`).
  - Top `48px` borderless search bar with mode pills (`All`, `Apps`, `Clipboard`) and `<kbd>` hints.
  - Split body when previewing clipboard items: virtualized `54px` airy result rows on the left + warm preview pane on the right (lazy thumbnail/text preview, origin device pastel pill, timestamp).
  - Calm footer strip (`32px`) with sync status breathing dot (`--ui-ok`) and keyboard hints (`Enter` open/paste, `Cmd/Ctrl+C` copy, `Esc` dismiss).
- **Settings & Sync Window (Secondary, Hard-Destroyed on Close)**:
  - Frameless `48px` titlebar (`--ui-bg-chrome`), `240px` cozy sidebar (`216px` below `1300px`) with `28x28px` pastel SVG icon tiles, `24px 28px` generous page padding, `16px`-rounded setting cards.

## Elevation & Depth

- **Single depth strategy**: Warm hairline borders + whisper warm-tinted shadows (`rgba(60, 40, 10, 0.07)` in Light; soft dark shadows in Dark) for tactile paper cards, active pills, and floating overlays. Never mix with heavy neon glows or sharp flat brutalism.

## Shapes

- **Radius ladder**: `6px` small `<kbd>` keycaps & chips -> `9px-10px` buttons, inputs, switches, icon tiles -> `11px-12px` search bar, nav items, segmented controls, toasts -> `14px` cards & banners -> `16px` main list/table cards -> `18px-20px` command palette, popovers & modal dialogs -> `9999px` filter pills, category tags, status dots.

## Components

1. **Frameless TitleBar (Settings Window)**: `48px` on `--ui-bg-chrome` with warm hairline bottom border, `28x28px` (`9px` radius) terracotta Palex icon tile, sage sync status pill, spring-animated theme/locale segmented control, native-fit window controls.
2. **Cozy Sidebar**: `42px` tall `12px`-rounded nav rows with `28x28px` pastel monochrome SVG icon tiles (zero emojis); active item lifts into `--ui-bg-surface` with `--ui-shadow-card`.
3. **Command Search Bar & Pill Mode Tabs**: `36px` tall `11px`-rounded input with `--ui-shadow-control`, `/` keycap hint, and `32px` full-pill mode filters (`All`, `Apps`, `Clipboard`, `Pinned`, `Commands`).
4. **Airy Result & Clipboard Rows**: `54px` rows inside a `16px`-rounded card; selected row receives `--notion-accent-row` tint. Secondary row actions (Pin, Copy Plain, Delete) stay hidden (`opacity: 0; translateX(6px)`) until hover, keyboard selection, or `:focus-within`.
5. **Buttons & Terracotta Primary CTA**: `34px` default (`30px` sm), `10px` radius, `:active { transform: scale(0.97) }`. Primary CTA uses `--ui-accent` with `--ui-on-accent`.
6. **Segmented Controls & Pill Switches**: Spring sliding thumb (`--notion-spring: cubic-bezier(0.34, 1.45, 0.64, 1)`), disabled cleanly under `prefers-reduced-motion`.
7. **Pastel Category & Device Tags**: `20px` (`9999px` pill) tags mapped across the 9 `--notion-*-bg/fg` pairs (e.g., `sage` = synced, `sky` = macOS, `lilac` = Windows, `peach` = iOS, `sand` = Text, `teal` = Image).
8. **Dialogs, Popovers & Warm Inverted Toast**: `18px-20px` floating containers with `--ui-shadow-modal`; bottom-center `38px` `12px`-rounded warm inverted toast (`--ui-toast-bg` / `--ui-toast-fg`).

## Brand Identity & Icon Assets

- **Brand Name**: `Palex` (lowercase repository, crate, and binary identifier: `palex`).
- **Locked Logo Motif (Option 3 -- Twin-Sync Interlock)**: Two interlocking warm-paper rounded clipboard/palette cards joined at center by a crisp 4-point terracotta sync spark (`#cf4529`), framed inside a macOS/desktop Terracotta Accent Tile squircle (`832x832`, `rx=196`, centered at `(512, 512)` on a `1024x1024` canvas).
- **Terracotta Accent Tile Palette**:
  - Vertical tile gradient: `#e25d3f` -> `#ba391f`
  - Soft upper-left radial highlight: `#ffd5bc` (`0.24` -> `0` opacity)
  - Warm inner rim stroke: `#fff6ee` at `0.20` opacity (`4px` stroke inside the squircle edge)
  - Frosted upper-left card: `#fbfaf8` at `0.48` opacity with `#fbfaf8` (`0.92`) upper-left dot
  - Lower-right primary card: `#ffffff` -> `#f6f0e6` vertical warm-paper gradient over `#7c2110` (`0.22`) drop shadow
  - Center overlap lens & accents: `#df583b` (`0.14`) overlap tint, `#cf4529` 4-point sync spark, `#cf4529` (`0.28`) bottom content bar
- **Monochrome Tray & In-App Mark**: `24x24` `currentColor` geometric silhouette pairing a crisp hollow-outline upper-left rounded card (separated by a clean breathing gap, zero muddy semi-transparent fills) with a solid lower-right card punched by a bold 4-point spark, adapting seamlessly to Windows 11 Light/Dark taskbars and macOS `NSAppearance` / template menu-bar rendering.
- **Canonical Master Vector & Reproducible Generator**:
  - Master SVG: `src-tauri/icons/logo.svg` (`1024x1024`)
  - Deterministic zero-dependency generator: `node scripts/generate_icons.mjs` (writes `src-tauri/icons/logo.svg`, `public/favicon.svg`, `src-tauri/icons/icon.png`, `src-tauri/icons/tray-icon.png`, and the 9-variant state-aware tray set `src-tauri/icons/tray-{template,light,dark}{,-active,-warn}.png`)
  - Multi-size desktop bundle generation: `pnpm tauri icon src-tauri/icons/icon.png` (desktop targets only; remove mobile/StoreLogo extras if generated)
- **Synchronized Brand Surfaces**:
  - Desktop & taskbar bundles: `src-tauri/icons/{logo.svg, icon.png, 32x32.png, 64x64.png, 128x128.png, 128x128@2x.png, icon.icns, icon.ico}`
  - Menu bar / system tray icons & custom popover: `src-tauri/icons/tray-icon.png` + 9 state-aware variants `tray-{template,light,dark}{,-active,-warn}.png` (`48x48` high-DPI PNGs) backing the custom `312x456` Warm Paper frameless tray popover (`src/components/TrayPopup.tsx`, `src-tauri/src/tray.rs`)
  - Web favicon: `public/favicon.svg` (`32x32` full-bleed `viewBox="96 96 832 832"`) linked from `index.html`
  - In-app brand component: `src/components/BrandLogo.tsx` (`variant="mono" | "tile"`, re-exported as `PalexLogoMark` from `src/components/Icons.tsx`) used in the Settings TitleBar (`src/components/SettingsView.tsx`)
  - GitHub Social Preview: `assets/social-preview.svg` and `assets/social-preview.png` (`1280x640`)

## Do's and Don'ts

### Named Invariants
- **The Warm-Temperature Purity Rule**: Every neutral surface, ink, border alpha (`rgba(70,52,28,...)` / `rgba(255,240,220,...)`), and shadow tint MUST carry warm brown/parchment undertones.
- **The Hover-Reveal Calm Rule**: Secondary row actions remain quiet until hover, selection, or keyboard focus (`:focus-within`).
- **The Calibrated Pastel Rule**: Multi-category and device tags MUST pull exclusively from the 9 dual-theme `--notion-*-bg/fg` pairs.
- **The Friendly Geometry Rule**: Controls stay at `9px-12px` radius and panels/dialogs at `14px-20px` radius with generous padding.

### Do
- Use warm paper (`#fbfaf8`/`#f5f3ef`) in Light and warm charcoal (`#1f1e1c`/`#262523`) in Dark.
- Use pastel monochrome SVG icon tiles in sidebar navigation and headers.
- Disable spring/transition animations under `prefers-reduced-motion`.

### Don't
- Never introduce cool Tailwind grays (`slate-*`, `gray-900`, `#0f172a`, `#000000`).
- Never use sharp `0px-4px` technical corners or neon glow effects.
- Never place emojis in UI chrome.
- Never render raw full-resolution clipboard images in list rows (use bounded thumbnails only).
