# Palex

Low-memory cross-platform command palette launcher and cross-device clipboard sync utility for macOS, Windows, and iOS Shortcuts.

[English](./README.md) | [简体中文](./README.zh-CN.md)

## Design Goals

- **Ultra-low idle footprint**: Single Rust core workspace with zero JVM and zero persistent Node/Python plugin hosts.
- **Calm power profile**: Event-driven OS clipboard listeners, bounded on-disk WebP thumbnails, and `< 1.5` idle wakeups/s.
- **Private-first sync**: Self-hosted Rust relay (`palex-relay`) over a private mesh VPN + TLS with lazy image fetching and native iOS Shortcuts endpoints.
- **Warm Studio UI**: Dual-theme Light/Dark interface locked to `04-notion-arc-warm` (`DESIGN.md`).

## Workspace Structure

- `crates/palex-protocol` -- Wire schema (`ClipItem`), validation, privacy markers, and echo suppression.
- `crates/palex-core` -- Launcher indexing and ranking primitives.
- `crates/palex-clipboard` -- OS clipboard listener, privacy filter, and blob store.
- `crates/palex-sync` -- WebSocket sync client and lazy blob fetcher.
- `crates/palex-relay` -- Lightweight private relay binary (`axum` + SQLite).
- `DESIGN.md` -- Canonical dual-theme UI design system.

## License

Dual-licensed under [MIT](./LICENSE-MIT) or [Apache-2.0](./LICENSE-APACHE).
