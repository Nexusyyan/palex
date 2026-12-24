![Palex](./assets/social-preview.png)

# Palex

Low-memory cross-platform command palette launcher, extensible everyday provider hub, and cross-device clipboard sync utility for macOS, Windows, and iOS Shortcuts.

[English](./README.md) | [简体中文](./README.zh-CN.md) | [Design System](./DESIGN.md)

[![Latest Release](https://img.shields.io/github/v/release/Nexusyyan/palex?style=flat-square&label=release&color=2b2926&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Nexusyyan/palex/ci.yml?branch=main&style=flat-square&label=CI&labelColor=2b2926)](https://github.com/Nexusyyan/palex/actions/workflows/ci.yml)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Windows-2b2926?style=flat-square&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![Stack](https://img.shields.io/badge/stack-Rust%20%2B%20Tauri%20v2-2b2926?style=flat-square&labelColor=57534e)](./Cargo.toml)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-2b2926?style=flat-square&labelColor=57534e)](./LICENSE-MIT)

---

## Downloads

Pre-built binaries and checksums are published transparently from source on [GitHub Releases](https://github.com/Nexusyyan/palex/releases). Desktop builds include **built-in in-app self-update** (**Settings -> General -> Software Updates**) with proxy-resilient GitHub Releases discovery, mandatory `SHA256SUMS.txt` verification, PE64 / Mach-O + `codesign` validation, download cancellation, and rollback-safe detached atomic replacement (`--apply-update --plan`).

| Platform | Package | Notes |
| --- | --- | --- |
| **macOS (Apple Silicon)** | `palex-vX.Y.Z-aarch64-macos.zip` | Contains `Palex.app`. Extract and drag into `/Applications`. On unsigned open-source builds, clear quarantine once if Gatekeeper prompts: `xattr -dr com.apple.quarantine /Applications/Palex.app`. |
| **Windows (x64) Portable** | `palex-vX.Y.Z-x86_64-windows-portable.zip` | Flat archive containing `palex.exe`, `portable.json`, licenses, and docs. Extract and run; all settings, SQLite history, and icon/blob caches stay inside `./palex-data/`. |
| **Windows (x64) Standalone** | `palex-vX.Y.Z-x86_64-windows.exe` | Single-file executable using standard Windows AppData. Drop a `portable.json` file containing `{"portable":true}` beside the `.exe` anytime to switch to Portable Mode. |
| **Linux / macOS / Windows Relay** | `palex-relay-vX.Y.Z-<arch>.tar.gz` / `.exe` | Standalone private clipboard sync relay server (`axum` + SQLite WAL) for self-hosting behind your private mesh VPN and TLS. |

### Verify Downloads (`SHA256SUMS.txt`)

Download `SHA256SUMS.txt` alongside your package from [GitHub Releases](https://github.com/Nexusyyan/palex/releases) and verify its SHA-256 digest:

```bash
# macOS / Linux
shasum -a 256 -c SHA256SUMS.txt --ignore-missing
# or inspect a single archive
shasum -a 256 palex-v0.1.0-aarch64-macos.zip
```

```powershell
# Windows (PowerShell)
Get-FileHash -Algorithm SHA256 .\palex-v0.1.0-x86_64-windows-portable.zip
Get-Content .\SHA256SUMS.txt
```

---

## Key Features

- **Instant Local Launcher, Progressive Provider Hub & 64px Icon Cache**
  - Unified 10-crate Rust workspace with zero JVM, zero persistent Node/Python plugin hosts, and zero in-RAM full-disk file indexes.
  - Two-phase progressive search: local providers return in sub-millisecond time while async providers stream updates via `palex://search-patch` with monotonic `queryId` cancellation and scoped trigger pills (`f `, `tr `, `> `, `ssh `, etc.).
  - Fuzzy ranking powered by `nucleo-matcher` with frecency scoring, unified right-hand detail previews (`PaletteDetailPane`), and bounded `<= 64px` disk icon caching (up to 512 entries / 16 MiB) for apps and file extensions.
- **Tier 1 Built-in Everyday Providers (`palex-files` & `palex-tools`)**
  - **Cross-Platform File Search (`f ` / `file ` + optional ambient)**:
    - **Windows**: Native voidtools Everything 1.5 (`Named Pipe`) and Everything 1.4 (`WM_COPYDATA`) IPC via pure-Rust `everything-ipc`, with automatic bounded shallow-folder fallback when Everything is not running.
    - **macOS**: Asynchronous Spotlight (`mdfind`) queries with instant child-process cancellation on new keystrokes.
    - Multi-action support (`Enter` Open, `Shift+Enter` Reveal in Finder/Explorer, `Cmd/Ctrl+C` Copy Path, `Alt+Enter` Open in Terminal) and rich file metadata previews.
  - **Smart Eval**: Unified instant evaluator for Arithmetic, offline-first Currency Conversion (bundled 30+ currency baseline + stale-while-revalidate 12h SQLite `KvCache`), Unit Conversion (data, length, weight, temperature, CSS), Timestamp/Timezone lookups, Radix (`0x` / `0b` / `0o`), and Color Swatch previews (`#hex`, `rgb()`, `hsl()`).
  - **Web Quicklinks**: Customizable `{query}` URL templates (`g`, `gh`, `ddg`, `wiki`, `mdn`, `crates`, `yt`, plus user-defined entries in **Settings -> Extensions**) with URL encoding and frecency ranking.
  - **Quick Shell & SSH Config (`> ` / `$ `, `ssh `)**: Strictly `OnSubmitOnly` (typing never executes shell commands), automatic destructive command classifier with inline two-step confirmation guard (`rm -rf`, `mkfs`, `dd`, pipe-to-shell, etc.), bounded inline streaming stdout/stderr output (`Shift+Enter` to run in an external terminal), and mtime-cached `~/.ssh/config` host launcher.
  - **Dual-Mode Translator (`tr ` / `fy `)**: Privacy-first explicit prefix trigger (`ambient = false` by default so local queries never leave your machine unintentionally). Supports keyless MyMemory Free out of the box, plus Settings-configurable OpenAI-compatible endpoints (including local Ollama) and DeepL Free/Pro with OS Keychain API keys and 7-day SQLite memoization.
  - **System Actions**: Lock Screen, Sleep, Empty Trash / Recycle Bin (two-step destructive confirmation), Toggle OS Dark Mode, Copy Local LAN IP (zero external packets), and Restart Finder / Explorer.
  - **Dev & Text Utilities**: 100% offline `uuid` (v4/v7), `b64`, `url`, `jwt` (header/payload + `exp` inspection), `sha256`, `json` formatter/minifier, and concealed CSPRNG `pw` (copied directly to the clipboard with `record_history = false` so generated passwords never enter clipboard history or sync). Supports inline arguments or automatic fallback to the latest clipboard text.
- **Tier 2 External Process Plugins (`palex-plugins`)**
  - Discovers `<data_dir>/plugins/<id>/manifest.json` at depth 1 (up to 64 plugins, strict relative-entry path containment, `apiVersion: 1`) with **zero startup subprocesses**.
  - Communicates over NDJSON JSON-RPC 2.0 stdio (`initialize`, `query`, `cancel`, `execute`, `shutdown`) with lazy on-demand spawning, configurable idle TTL auto-reaping (`0 MB` / `0 wakeups` at rest), 3-failure circuit breaker, and declarative `settingsSchema` inputs rendered automatically in **Settings -> Extensions**.
- **Low-Power, Privacy-Aware Clipboard Engine**
  - Calm background capture (`750 ms` O(1) OS change-token polling, `< 1.5` idle wakeups/s) with explicit `objc2::rc::autoreleasepool` scoping around macOS FFI calls.
  - Strictly honors OS concealed and transient markers (`org.nspasteboard.ConcealedType`, `org.nspasteboard.TransientType`, `CanIncludeInClipboardHistory`, `ExcludeClipboardContentFromMonitorProcessing`) plus a customizable password-manager denylist before storing or syncing.
  - Content-addressed disk blobs + `<= 16 MiB` bounded encoded thumbnail LRU cache + `EchoGuard` loop suppression.
- **Dual-Mode Cross-Device Sync: Private Relay & Encrypted LAN P2P**
  - **Private Relay Mode**: Connects over WebSocket + HTTP to a self-hosted `palex-relay` behind your private mesh VPN and TLS, with monotonic `last_seq` offline catch-up, lazy image blob fetching, and clean REST compatibility for iOS Shortcuts.
  - **Encrypted LAN P2P Mode**: Zero-server peer sync over local networks using a 2-roundtrip HKDF-SHA256 + HMAC-SHA256 mutual authentication handshake, ChaCha20-Poly1305 AEAD encrypted TCP framing (default port `48787`), low-power UDP multicast group-fingerprint discovery (`239.255.77.88:48788`, never broadcasting raw secrets), manual `host:port` peers, and lazy chunked image transfers with incremental SHA-256 verification.
  - **OS Keychain Secret Isolation**: Relay Bearer tokens, LAN pairing keys, and provider/translator API keys are stored independently in macOS Keychain or Windows Credential Manager (`keyring`), never written to `settings.json`, and preserved seamlessly when switching modes live.
- **Native OS Integration & Warm Paper Studio Dual-Theme UI**
  - Real OS **Launch at Login** support: atomically manages `~/Library/LaunchAgents/io.github.nexusyyan.palex.plist` on macOS and `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` on Windows (automatically isolated as a no-op when `PALEX_DATA_DIR` is set).
  - Locked to `04-notion-arc-warm` (`DESIGN.md`) with warm parchment Light and warm charcoal Dark themes, 9 calibrated pastel tag pairs, bilingual `EN / 简体中文` interface, and a lazily spawned Settings window hard-destroyed on close to reclaim WebView memory.

---

## Quick Scopes & Triggers

| Trigger / Syntax | Provider | Example | Notes |
| --- | --- | --- | --- |
| `f <query>` / `file <query>` | File Search | `f quarterly` | Everything 1.5/1.4 IPC (Windows) or Spotlight (macOS); optional ambient search |
| *(inline intent)* | Smart Eval | `100 usd to cny`, `256 MiB to MB`, `now`, `#cf4529` | Instant highlight card; currency uses offline baseline + 12h SWR cache |
| `g` / `gh` / `mdn` / `crates` ... | Web Quicklinks | `gh tauri v2` | Configurable `{query}` templates in **Settings -> Extensions** |
| `> <cmd>` / `$ <cmd>` | Quick Shell | `> git status` | `OnSubmitOnly`; two-step confirm for destructive commands; inline streaming |
| `ssh <alias>` | SSH Config | `ssh prod` | Parses `~/.ssh/config` (mtime-cached); launches external terminal |
| `tr <text>` / `fy <text>` | Translator | `tr ->ja hello world` | Explicit prefix only (`ambient = false`); Free / OpenAI-compatible / DeepL |
| `uuid`, `b64`, `url`, `jwt`, `sha256`, `json`, `pw` | Dev & Text Utils | `jwt`, `pw 24` | 100% offline; falls back to clipboard; `pw` copies concealed (`record_history = false`) |

---

## AI Integration

Palex exposes both a structured machine-readable **CLI (`--json`)** and an official **stdio MCP Server (`palex mcp`)** from the same desktop binary, allowing AI coding agents (AGY, Claude Code, Codex, Pi) to diagnose issues, inspect redacted state, query clipboard/tools, and perform guarded mutations without touching the GUI.

### CLI (`--json`) & Profile Isolation

Every CLI subcommand runs headlessly without creating GUI windows or stealing the running desktop instance lock. In `--json` mode, stdout prints exactly one JSON envelope (`{"ok":true,"data":...}` or `{"ok":false,"error":{"code","message","hint"}}`; exit `0` success, `1` domain error, `2` usage error). Always pass `--profile <DIR>` (or `PALEX_PROFILE`; legacy `PALEX_DATA_DIR` is also honored) during automated tests:

```bash
# Self-diagnostics, redacted runtime snapshot, and daily JSONL logs
palex --profile /tmp/palex-test --json doctor
palex --profile /tmp/palex-test --json status
palex --profile /tmp/palex-test --json logs --lines 50
palex --profile /tmp/palex-test --json debug-bundle --out /tmp/palex-debug.zip

# Headless search, offline eval, clipboard, quicklinks, settings, and SSH host queries
palex --json eval "100 usd to cny"
palex --json search "git"
palex --json clipboard list --limit 10
palex --json clipboard add "snippet" --dry-run
palex --json clipboard delete <id> --confirm
palex --json settings get
palex --json quicklinks list
palex --json ssh list
palex --json extensions list
```

### MCP Server (`palex mcp`)

Print a ready-to-paste client configuration pointing at your installed executable:

```bash
palex mcp --print-config
```

The MCP server exposes 18 annotated tools (`doctor`, `status`, `tail_logs`, `create_debug_bundle`, `search_palette`, `eval_expression`, `list_clipboard`, `add_clipboard_text`, `toggle_pin_clip`, `delete_clip`, `clear_unpinned_clips`, `get_settings`, `update_settings`, `list_quicklinks`, `add_quicklink`, `remove_quicklink`, `list_ssh_hosts`, `list_extensions`). Mutating tools support `dry_run: true`, destructive tools require explicit `confirm: true`, and all mutations write `target: "audit"` entries to `<profile>/logs/app.jsonl.YYYY-MM-DD`.

**AGY** (`~/.gemini/config/mcp_config.json`) / **Claude Code** (`.mcp.json`):

```json
{
  "mcpServers": {
    "palex": {
      "command": "/Applications/Palex.app/Contents/MacOS/palex",
      "args": ["mcp"]
    }
  }
}
```

**Claude Code CLI**:

```bash
claude mcp add palex -- /Applications/Palex.app/Contents/MacOS/palex mcp
```

**Codex** (`~/.codex/config.toml`):

```toml
[mcp_servers.palex]
command = "/Applications/Palex.app/Contents/MacOS/palex"
args = ["mcp"]
```

---

## External Plugins (Tier 2)

Drop a folder containing `manifest.json` and an executable entry script/binary under `<data_dir>/plugins/<id>/`, then click **Reload** in **Settings -> Extensions**:

```json
{
  "id": "demo-ext",
  "name": "Demo Plugin",
  "description": "Lazy-spawned stdio JSON-RPC helper",
  "version": "1.0.0",
  "apiVersion": 1,
  "entry": "./plugin.py",
  "args": ["--stdio"],
  "platforms": ["macos", "windows"],
  "triggers": [{ "prefix": ["demo"] }],
  "policy": { "debounced": { "ms": 150 } },
  "timeoutMs": 1500,
  "idleTimeoutMs": 30000,
  "permissions": [],
  "settingsSchema": [
    { "key": "mode", "label": "Mode", "kind": "string", "defaultValue": "fast" }
  ]
}
```

Plugins stay completely unloaded at startup, spawn lazily on the first matching query, exchange newline-delimited JSON-RPC 2.0 messages (`initialize`, `query`, `cancel`, `execute`, `shutdown`) over `stdin`/`stdout`, and are automatically reaped after `idleTimeoutMs` of inactivity.

---

## Architecture & Workspace Layout

```text
palex/
├── .github/workflows/
│   ├── ci.yml                  # macOS arm64 + Windows x64 + Linux relay CI
│   └── release.yml             # Cross-platform idempotent release & SHA256SUMS
├── assets/
│   ├── social-preview.svg      # Vector repository hero banner
│   └── social-preview.png      # 1280x640 raster preview for GitHub & README
├── crates/
│   ├── palex-protocol/         # Shared wire types (ClipItem), validation, EchoGuard
│   ├── palex-plugin-api/       # SearchProvider/HostContext traits, DetailView/HostEffect DTOs, KvCache, RPC schemas
│   ├── palex-plugins/          # Tier 2 manifest discovery, lazy-spawn stdio JSON-RPC runtime, idle reaper
│   ├── palex-core/             # Launcher engine, nucleo fuzzy ranking, OS open/reveal/terminal, 64px icon cache
│   ├── palex-files/            # Native file search (Win Everything 1.4/1.5 IPC + fallback, macOS Spotlight)
│   ├── palex-tools/            # SmartEval, Quicklinks, QuickShell+SSH, Translator, SystemActions, DevUtils
│   ├── palex-clipboard/        # OS clipboard watcher, privacy filter, SQLite WAL, blob/thumb LRU
│   ├── palex-sync/             # Relay WebSocket client + encrypted LAN P2P discovery & transport
│   └── palex-relay/            # Standalone axum + SQLite private relay server binary
├── src-tauri/                  # Tauri v2 host, ProviderHub, autostart, Keychain, tray, hotkey, Portable Mode
├── src/                        # React + TypeScript UI, PaletteDetailPane, Extensions settings, tokens.css, EN/zh-CN
├── Cargo.toml                  # Unified root Cargo workspace (10 crates)
├── DESIGN.md                   # Canonical dual-theme UI specification
└── package.json                # Frontend scripts & Tauri CLI
```

---

## Development & Building

### Prerequisites

- **Rust** stable toolchain (edition 2024) with `clippy` and `rustfmt`
- **Node.js** 22+ and **pnpm** 12+
- **Platform build tools**:
  - macOS: Xcode Command Line Tools (`xcode-select --install`)
  - Windows: Visual Studio C++ Build Tools (MSVC) and WebView2 Runtime

### Local Development

```bash
pnpm install --frozen-lockfile --config.strict-dep-builds=false
pnpm tauri dev
```

### Quality Gates

Run the full verification suite before opening a pull request:

```bash
pnpm typecheck
pnpm test
pnpm build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Local Release Builds & Tagged Releases

```bash
# macOS Apple Silicon (.app bundle)
pnpm tauri build --bundles app

# Windows x64 single-file executable (portable / standalone)
pnpm tauri build --no-bundle

# Standalone private relay server binary
cargo build -p palex-relay --release
```

Pushing a SemVer tag (for example `git tag v0.1.0 && git push origin v0.1.0`) or triggering the **Release** workflow manually builds all macOS, Windows, and Linux relay artifacts, generates a unified `SHA256SUMS.txt`, and publishes or updates the GitHub Release idempotently.

---

## Self-Hosting `palex-relay`

`palex-relay` is designed to run behind a reverse proxy (Caddy/Nginx) with TLS on a private mesh network (such as NetBird or WireGuard). Copy `.env.example` and provide a strong random Bearer token -- the server refuses to start with a missing, whitespace, or placeholder token.

| Environment Variable | Default | Description |
| --- | --- | --- |
| `PALEX_RELAY_BIND` | `127.0.0.1:8787` | Socket address to bind (`host:port`). Keep loopback behind TLS reverse proxy. |
| `PALEX_RELAY_DATA_DIR` | `./palex-relay-data` | Directory for SQLite WAL metadata (`relay.db`) and content-addressed blobs. |
| `PALEX_RELAY_MAX_BLOB_MB` | `500` | Maximum on-disk blob quota in MiB (LRU eviction when exceeded). |
| `PALEX_RELAY_TTL_DAYS` | `7` | Retention window in days for clipboard metadata and unreferenced blobs. |
| `PALEX_RELAY_TOKEN` | *(required)* | Shared Bearer authentication secret for desktop clients and iOS Shortcuts. |

```bash
export PALEX_RELAY_BIND="127.0.0.1:8787"
export PALEX_RELAY_DATA_DIR="/var/lib/palex-relay"
export PALEX_RELAY_TOKEN="$(openssl rand -hex 32)"
./palex-relay
```

Configure the desktop client in **Settings -> Sync** with your HTTPS endpoint (for example `https://relay.example.com`) and store the Bearer token in the OS Keychain. For zero-server local networks, switch to **Encrypted LAN P2P**, set a shared pairing passphrase (stored in the OS Keychain), and optionally add manual peers such as `198.51.100.10:48787` or `workstation.local:48787`.

---

## License

Dual-licensed under either:

- [MIT License](./LICENSE-MIT)
- [Apache License, Version 2.0](./LICENSE-APACHE)

at your option.
