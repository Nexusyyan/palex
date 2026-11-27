![Palex](./assets/social-preview.png)

# Palex

Low-memory cross-platform command palette launcher and cross-device clipboard sync utility for macOS, Windows, and iOS Shortcuts.

[English](./README.md) | [简体中文](./README.zh-CN.md) | [Design System](./DESIGN.md)

[![Latest Release](https://img.shields.io/github/v/release/Nexusyyan/palex?style=flat-square&label=release&color=2b2926&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Nexusyyan/palex/ci.yml?branch=main&style=flat-square&label=CI&labelColor=2b2926)](https://github.com/Nexusyyan/palex/actions/workflows/ci.yml)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Windows-2b2926?style=flat-square&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![Stack](https://img.shields.io/badge/stack-Rust%20%2B%20Tauri%20v2-2b2926?style=flat-square&labelColor=57534e)](./Cargo.toml)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-2b2926?style=flat-square&labelColor=57534e)](./LICENSE-MIT)

---

## Downloads

Pre-built binaries and checksums are published transparently from source on [GitHub Releases](https://github.com/Nexusyyan/palex/releases).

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

- **Instant Local Launcher, Calculator & 64px Icon Cache**
  - Single Rust workspace with zero JVM and zero persistent Node/Python plugin hosts.
  - Sub-millisecond fuzzy search powered by `nucleo-matcher` with frecency ranking, built-in system commands, and an inline math expression evaluator.
  - Pure-Rust `.icns`/PNG downscaling caches bounded `<= 64px` icons on disk (up to 512 entries / 16 MiB) without holding raw uncompressed bitmaps in RAM.
- **Low-Power, Privacy-Aware Clipboard Engine**
  - Calm background capture (`750 ms` O(1) OS change-token polling, `< 1.5` idle wakeups/s) with explicit `objc2::rc::autoreleasepool` scoping around macOS FFI calls.
  - Strictly honors OS concealed and transient markers (`org.nspasteboard.ConcealedType`, `org.nspasteboard.TransientType`, `CanIncludeInClipboardHistory`, `ExcludeClipboardContentFromMonitorProcessing`) plus a customizable password-manager denylist before storing or syncing.
  - Content-addressed disk blobs + `<= 16 MiB` bounded encoded thumbnail LRU cache + `EchoGuard` loop suppression.
- **Dual-Mode Cross-Device Sync: Private Relay & Encrypted LAN P2P**
  - **Private Relay Mode**: Connects over WebSocket + HTTP to a self-hosted `palex-relay` behind your private mesh VPN and TLS, with monotonic `last_seq` offline catch-up, lazy image blob fetching, and clean REST compatibility for iOS Shortcuts.
  - **Encrypted LAN P2P Mode**: Zero-server peer sync over local networks using a 2-roundtrip HKDF-SHA256 + HMAC-SHA256 mutual authentication handshake, ChaCha20-Poly1305 AEAD encrypted TCP framing (default port `48787`), low-power UDP multicast group-fingerprint discovery (`239.255.77.88:48788`, never broadcasting raw secrets), manual `host:port` peers, and lazy chunked image transfers with incremental SHA-256 verification.
  - **OS Keychain Secret Isolation**: Relay Bearer tokens and LAN pairing keys are stored independently in macOS Keychain or Windows Credential Manager (`keyring`), never written to `settings.json`, and preserved seamlessly when switching modes live.
- **Warm Paper Studio Dual-Theme UI**
  - Locked to `04-notion-arc-warm` (`DESIGN.md`) with warm parchment Light and warm charcoal Dark themes, 9 calibrated pastel tag pairs, bilingual `EN / 简体中文` interface, and a lazily spawned Settings window hard-destroyed on close to reclaim WebView memory.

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
│   ├── palex-core/             # Launcher engine, nucleo fuzzy ranking, calculator, 64px icon cache
│   ├── palex-clipboard/        # OS clipboard watcher, privacy filter, SQLite WAL, blob/thumb LRU
│   ├── palex-sync/             # Relay WebSocket client + encrypted LAN P2P discovery & transport
│   └── palex-relay/            # Standalone axum + SQLite private relay server binary
├── src-tauri/                  # Tauri v2 desktop host, tray, hotkey, Keychain, Portable Mode
├── src/                        # React + TypeScript UI, tokens.css, EN/zh-CN locales
├── Cargo.toml                  # Unified root Cargo workspace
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

`palex-relay` is designed to run behind a reverse proxy (Caddy/Nginx) with TLS on a private mesh network (such as NetBird or WireGuard). Copy `.env.example` and provide a strong random Bearer token — the server refuses to start with a missing, whitespace, or placeholder token.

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
