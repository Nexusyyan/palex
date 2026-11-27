# palex -- Repository Agent Guide

Low-memory cross-platform command palette launcher and cross-device clipboard sync utility for macOS, Windows, and iOS Shortcuts.

## Stack & Layout

- **Stack**: Rust + Tauri v2 + React + TypeScript + `pnpm` (single root Cargo Workspace)
- **License**: Dual-licensed under `MIT` OR `Apache-2.0`
- **Key paths**:
  - `crates/palex-protocol/` -- Shared wire types (`ClipItem`), hashing, sync messages
  - `crates/palex-core/` -- Launcher engine, `nucleo` fuzzy search, app/command providers, 64px icon disk cache
  - `crates/palex-clipboard/` -- OS event clipboard watcher, privacy denylist, WebP thumbnailer, blob store
  - `crates/palex-sync/` -- WebSocket sync client, offline cursor catch-up, lazy blob fetcher
  - `crates/palex-relay/` -- Standalone `axum` + SQLite private relay binary for NetBird mesh
  - `src-tauri/` -- Tauri v2 desktop host (macOS + Windows) and IPC commands
  - `src/` -- React + TypeScript UI (`src/styles/tokens.css`, `src/locales/{en,zh-CN}.json`)
  - `DESIGN.md` -- Canonical UI design system locked to `04-notion-arc-warm` (`pinned: true`)

## Verification Commands

```bash
# 1. Pure 7-bit ASCII source audit & UI style-drift gate
node ~/.agents/skills/project-pipeline/scripts/check_ascii.mjs --root "."
node ~/.agents/skills/ui-style-presets/scripts/check_style_drift.mjs --root "."

# 2. Frontend typecheck, tests, and build
pnpm typecheck
pnpm test
pnpm build

# 3. Rust strict lint and full workspace tests
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 4. Standalone relay binary (example)
cargo build -p palex-relay --release
```

## Project-Specific Constraints

- Keep all `*.rs`, `*.ts`, `*.tsx`, `*.js`, `*.jsx`, `*.mjs`, `*.css`, `*.ps1`, and `*.yml` files 100% pure 7-bit ASCII English; isolate Simplified Chinese UI copy strictly in `src/locales/zh-CN.json`.
- Follow `DESIGN.md` (locked to `04-notion-arc-warm`, `pinned: true`) for all colors, warm-tinted alpha borders/shadows, 9 calibrated pastel tag pairs, radii, and hover-reveal row discipline; never introduce cool `slate-*` grays or pure `#000000`.
- Enforce hard memory and power budgets: zero persistent Node/Python plugin hosts, explicit `autoreleasepool` around macOS Objective-C FFI calls, no uncompressed full-screen RGBA bitmaps retained in RAM (disk WebP + <= 16 MB thumbnail LRU only), and `< 1.5` background idle wakeups/s.
- Always honor OS privacy clipboard markers (`org.nspasteboard.ConcealedType` / `TransientType` on macOS; `CanIncludeInClipboardHistory` / `ExcludeClipboardContentFromMonitorProcessing` on Windows) and password-manager denylists before storing or syncing.
- Never commit real relay URLs, private IPs, tokens, or personal absolute paths; configure sync endpoints and Bearer tokens via runtime config and OS Keychain / Credential Manager.
