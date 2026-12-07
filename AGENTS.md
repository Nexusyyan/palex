# palex -- Repository Agent Guide

Low-memory cross-platform command palette launcher, extensible provider hub, and cross-device clipboard sync utility for macOS, Windows, and iOS Shortcuts.

## Stack & Layout

- **Stack**: Rust (edition 2024) + Tauri v2 + React + TypeScript + `pnpm` (single root Cargo workspace with 10 crates)
- **License**: Dual-licensed under `MIT` OR `Apache-2.0`
- **Workspace crates (10)**:
  - `crates/palex-protocol/` -- Shared wire types (`ClipItem`), validation, hashing, and `EchoGuard`
  - `crates/palex-plugin-api/` -- Unified `SearchProvider` / `HostContext` traits, wire DTOs (`DetailView`, `HostEffect`, `SearchPatchEvent`, `TaskStreamEvent`), SQLite WAL TTL `KvCache`, and NDJSON JSON-RPC 2.0 schemas
  - `crates/palex-plugins/` -- Tier 2 external process plugin engine (`<data_dir>/plugins/<id>/manifest.json` discovery with 0 startup subprocesses, lazy spawn, NDJSON JSON-RPC 2.0 over stdio, idle TTL reaping, 3-failure circuit breaker)
  - `crates/palex-core/` -- Launcher engine, `nucleo` fuzzy search + frecency, app/command providers, cross-platform open/reveal/terminal helpers, and 64px app/extension icon disk cache
  - `crates/palex-files/` -- Tier 1 native file search provider (Windows Everything 1.5 Named Pipe & 1.4 `WM_COPYDATA` IPC via `everything-ipc` + shallow folder fallback; macOS Spotlight `mdfind` with cancellation)
  - `crates/palex-tools/` -- Tier 1 everyday providers: Smart Eval (arithmetic, offline-first currency with 12h SWR cache, units, timestamp/TZ, radix, color swatch), Web Quicklinks, Quick Shell (`>` / `$`, `OnSubmitOnly`, destructive two-step guard, bounded inline streaming output) & SSH Config (`ssh `), Dual-Mode Translator (`tr ` / `fy `, privacy-first `ambient = false`, Free / OpenAI-compatible / DeepL with Keychain keys + 7-day cache), System Actions, and offline Dev & Text Utilities (`uuid`, `b64`, `url`, `jwt`, `sha256`, `json`, concealed CSPRNG `pw`)
  - `crates/palex-clipboard/` -- OS event clipboard watcher, privacy denylist, SQLite WAL store, WebP thumbnailer, and content-addressed blob store
  - `crates/palex-sync/` -- Relay WebSocket client, offline cursor catch-up, lazy blob fetcher, and encrypted LAN P2P discovery & ChaCha20-Poly1305 transport
  - `crates/palex-relay/` -- Standalone `axum` + SQLite WAL private relay binary for private mesh VPN deployments (e.g., NetBird / WireGuard)
  - `src-tauri/` -- Tauri v2 desktop host (macOS + Windows), `ProviderHub` two-phase search router, IPC commands, OS Keychain (`TokenStore` for sync + provider secrets), real OS Launch-at-Login (`~/Library/LaunchAgents/io.github.nexusyyan.palex.plist` on macOS, `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` on Windows; auto-isolated when `PALEX_DATA_DIR` is set), and Portable Mode
- **Frontend & Design**:
  - `src/` -- React + TypeScript UI (`CommandPalette`, `PaletteDetailPane`, `SettingsView`, `ExtensionsSettingsSection`, `src/styles/tokens.css`, `src/locales/{en,zh-CN}.json`)
  - `DESIGN.md` -- Canonical UI design system locked to `04-notion-arc-warm` (`pinned: true`)

## Verification Commands

```bash
# 1. Pure 7-bit ASCII source audit & privacy/secret hygiene check
node -e 'const fs=require("node:fs"),p=require("node:path"),ex=new Set(["target","node_modules","dist","dist-release","release-artifacts","release-stage",".git"]),ok=/\.(rs|ts|tsx|js|jsx|mjs|css|ps1|yml)$/i;(function w(d){for(const e of fs.readdirSync(d,{withFileTypes:true})){const f=p.join(d,e.name);if(e.isDirectory()){if(!ex.has(e.name))w(f)}else if(e.isFile()&&ok.test(e.name)&&fs.readFileSync(f).some(b=>b>127)){console.error("Non-ASCII:",f);process.exit(1)}}})(".");console.log("OK: pure 7-bit ASCII");'
node scripts/check-privacy.mjs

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
- Enforce hard memory and power budgets: zero persistent Node/Python plugin hosts, zero startup subprocesses for Tier 2 plugins (lazy spawn + idle TTL reaping), no in-RAM full-disk file index, explicit `autoreleasepool` around macOS Objective-C FFI calls, no uncompressed full-screen RGBA bitmaps retained in RAM (disk WebP + <= 16 MB thumbnail LRU only), and `< 1.5` background idle wakeups/s.
- Preserve provider privacy and safety guardrails: Translator must default to explicit prefix only (`ambient = false`), Quick Shell must remain `QueryPolicy::OnSubmitOnly` with two-step confirmation for destructive patterns, `pw` password copies must pass `record_history = false`, and OS autostart mutations must stay no-op whenever `PALEX_DATA_DIR` is set.
- Always honor OS privacy clipboard markers (`org.nspasteboard.ConcealedType` / `TransientType` on macOS; `CanIncludeInClipboardHistory` / `ExcludeClipboardContentFromMonitorProcessing` on Windows) and password-manager denylists before storing or syncing.
- Never commit real API keys, relay URLs, private IPs/hostnames, tokens, personal emails, or personal absolute paths; configure sync endpoints, Bearer tokens, pairing keys, and provider API keys via runtime config and OS Keychain / Credential Manager.
