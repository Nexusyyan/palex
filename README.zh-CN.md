![Palex](./assets/social-preview.png)

# Palex

低内存、低唤醒的跨平台命令面板启动器与跨设备剪贴板同步工具，覆盖 macOS、Windows 与 iOS 快捷指令。

[English](./README.md) | [简体中文](./README.zh-CN.md) | [设计系统](./DESIGN.md)

[![Latest Release](https://img.shields.io/github/v/release/Nexusyyan/palex?style=flat-square&label=release&color=2b2926&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Nexusyyan/palex/ci.yml?branch=main&style=flat-square&label=CI&labelColor=2b2926)](https://github.com/Nexusyyan/palex/actions/workflows/ci.yml)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Windows-2b2926?style=flat-square&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![Stack](https://img.shields.io/badge/stack-Rust%20%2B%20Tauri%20v2-2b2926?style=flat-square&labelColor=57534e)](./Cargo.toml)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-2b2926?style=flat-square&labelColor=57534e)](./LICENSE-MIT)

---

## 下载安装

所有预编译发行包与校验文件均由 GitHub Actions 从源码透明构建并发布至 [GitHub Releases](https://github.com/Nexusyyan/palex/releases)。

| 平台 | 发行包 | 说明 |
| --- | --- | --- |
| **macOS (Apple Silicon)** | `palex-vX.Y.Z-aarch64-macos.zip` | 内含 `Palex.app`，解压后拖入 `/Applications` 即可运行。若未公证开源构建触发 Gatekeeper 提示，执行一次 `xattr -dr com.apple.quarantine /Applications/Palex.app` 即可解除隔离标记。 |
| **Windows (x64) 绿色便携版** | `palex-vX.Y.Z-x86_64-windows-portable.zip` | 扁平根目录压缩包，内置 `palex.exe`、`portable.json`、许可证与文档。解压即用，配置、SQLite 剪贴板历史与缓存全部保存在同级 `./palex-data/` 目录中。 |
| **Windows (x64) 单文件版** | `palex-vX.Y.Z-x86_64-windows.exe` | 单文件可执行程序，默认使用系统 AppData 目录；随时在同级目录放置内容为 `{"portable":true}` 的 `portable.json` 即可启用便携模式。 |
| **Linux / macOS / Windows 中继服务** | `palex-relay-vX.Y.Z-<arch>.tar.gz` / `.exe` | 独立 `palex-relay` 私有同步中继二进制（`axum` + SQLite WAL），可部署于私有组网与 TLS 反向代理之后。 |

### 校验下载文件（`SHA256SUMS.txt`）

请一并从 [GitHub Releases](https://github.com/Nexusyyan/palex/releases) 下载 `SHA256SUMS.txt` 并核对 SHA-256 摘要：

```bash
# macOS / Linux
shasum -a 256 -c SHA256SUMS.txt --ignore-missing
# 或单独计算某个归档的摘要
shasum -a 256 palex-v0.1.0-aarch64-macos.zip
```

```powershell
# Windows (PowerShell)
Get-FileHash -Algorithm SHA256 .\palex-v0.1.0-x86_64-windows-portable.zip
Get-Content .\SHA256SUMS.txt
```

---

## 核心特性

- **极速本地启动器、内联计算器与 64px 磁盘图标缓存**
  - 统一 Rust Workspace 架构，无 JVM、无常驻 Node/Python 插件宿主。
  - 基于 `nucleo-matcher` 的亚毫秒模糊搜索与频率/近期度（Frecency）排序，内置快捷指令与内联数学表达式求值。
  - 纯 Rust `.icns`/PNG 图标提取与缩放，严格落盘为 `<= 64px` PNG 缓存（默认上限 512 项 / 16 MiB），不在内存中滞留未压缩大图。
- **低功耗、隐私优先剪贴板引擎**
  - 轻量后台监听（`750 ms` O(1) 系统变更计数检测，空闲唤醒 `< 1.5 次/秒`），macOS Objective-C FFI 调用均严格包裹在 `objc2::rc::autoreleasepool` 中防止内存泄漏。
  - 在存储与同步前严格遵守系统隐私标记（`org.nspasteboard.ConcealedType`、`org.nspasteboard.TransientType`、`CanIncludeInClipboardHistory`、`ExcludeClipboardContentFromMonitorProcessing`）与可自定义密码管理器黑名单。
  - 内容寻址磁盘大对象存储 + `<= 16 MiB` 压缩缩略图 LRU 缓存 + `EchoGuard` 防回环抑制。
- **双模跨设备同步：私有中继 & 加密局域网直连（LAN P2P）**
  - **私有中继模式（Private Relay）**：通过 WebSocket + HTTP 连接自托管 `palex-relay`（部署于私有组网 VPN 与 TLS 之后），支持单调 `last_seq` 离线游标补齐、图片原图按需懒加载，并原生兼容 iOS 快捷指令。
  - **加密局域网直连（Encrypted LAN P2P）**：无需服务器即可在同局域网设备间直接同步——采用两轮 HKDF-SHA256 + HMAC-SHA256 双向认证握手与 ChaCha20-Poly1305 AEAD 加密 TCP 帧传输（默认端口 `48787`），低功耗 UDP 组播仅广播 HMAC 群组指纹（`239.255.77.88:48788`，绝不广播明文密钥），支持手动添加 `host:port` 对端及分片加密图片懒加载与增量 SHA-256 校验。
  - **系统钥匙串凭据隔离**：中继 Bearer 令牌与局域网配对密钥分别独立安全存储在 macOS 钥匙串或 Windows 凭据管理器（`keyring`）中，绝不写入 `settings.json`，双模实时切换时互不覆盖。
- **暖纸工作室双主题界面**
  - 严格锁定 `04-notion-arc-warm` 视觉体系（详见 `DESIGN.md`），提供暖纸浅色与暖炭深色双主题、9 组柔和低饱和标签配色、中英双语切换；设置窗口按需惰性创建、关闭即彻底销毁 WebView 回收内存。

---

## 仓库架构

```text
palex/
├── .github/workflows/
│   ├── ci.yml                  # macOS arm64 + Windows x64 + Linux 中继 CI 门禁
│   └── release.yml             # 跨平台幂等发布与统一 SHA256SUMS 生成
├── assets/
│   ├── social-preview.svg      # 矢量项目封面
│   └── social-preview.png      # 1280x640 预览图
├── crates/
│   ├── palex-protocol/         # 同步协议类型（ClipItem）、校验与 EchoGuard 防回环
│   ├── palex-core/             # 启动器引擎、nucleo 模糊排序、计算器、64px 图标缓存
│   ├── palex-clipboard/        # 剪贴板监听、隐私过滤、SQLite WAL 与大对象/缩略图 LRU
│   ├── palex-sync/             # 中继 WebSocket 客户端与加密 LAN P2P 发现/传输引擎
│   └── palex-relay/            # 独立 axum + SQLite 私有中继服务端二进制
├── src-tauri/                  # Tauri v2 桌面宿主、托盘、全局快捷键、钥匙串与便携模式
├── src/                        # React + TypeScript 界面、tokens.css、EN/zh-CN 语言包
├── Cargo.toml                  # 统一根目录 Cargo Workspace
├── DESIGN.md                   # 双主题设计系统规范
└── package.json                # 前端脚本与 Tauri CLI
```

---

## 开发与构建

### 环境依赖

- **Rust** stable 工具链（edition 2024），含 `clippy` 与 `rustfmt`
- **Node.js** 22+ 与 **pnpm** 12+
- **平台编译工具**：
  - macOS：Xcode Command Line Tools（`xcode-select --install`）
  - Windows：Visual Studio C++ Build Tools（MSVC）与 WebView2 Runtime

### 本地开发运行

```bash
pnpm install --frozen-lockfile --config.strict-dep-builds=false
pnpm tauri dev
```

### 质量门禁命令

提交变更前请确保以下全部检查通过：

```bash
pnpm typecheck
pnpm test
pnpm build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### 本地发行构建与自动发布

```bash
# macOS Apple Silicon（.app 应用包）
pnpm tauri build --bundles app

# Windows x64 单文件可执行程序（便携版 / 单文件版）
pnpm tauri build --no-bundle

# 独立私有中继服务端二进制
cargo build -p palex-relay --release
```

推送语义化版本标签（例如 `git tag v0.1.0 && git push origin v0.1.0`）或手动触发 **Release** 工作流后，GitHub Actions 会自动并行构建 macOS、Windows 与 Linux 中继发行产物，生成统一 `SHA256SUMS.txt` 并以幂等方式创建或更新 GitHub Release。

---

## 自托管 `palex-relay` 私有中继

推荐将 `palex-relay` 部署在私有组网（如 NetBird / WireGuard）中的反向代理（Caddy / Nginx + TLS）之后。请参考 `.env.example` 并配置高强度随机 Bearer 令牌——服务端会拒绝缺失、含空白字符或示例占位符的令牌启动。

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `PALEX_RELAY_BIND` | `127.0.0.1:8787` | 监听地址（`host:port`），建议仅绑定本地回环并由 TLS 反向代理暴露。 |
| `PALEX_RELAY_DATA_DIR` | `./palex-relay-data` | SQLite WAL 元数据（`relay.db`）与内容寻址大对象存储目录。 |
| `PALEX_RELAY_MAX_BLOB_MB` | `500` | 磁盘大对象配额上限（MiB），超出后按 LRU 自动淘汰。 |
| `PALEX_RELAY_TTL_DAYS` | `7` | 剪贴板记录与未引用大对象的过期保留天数。 |
| `PALEX_RELAY_TOKEN` | *（必填）* | 桌面客户端与 iOS 快捷指令使用的共享 Bearer 认证令牌。 |

```bash
export PALEX_RELAY_BIND="127.0.0.1:8787"
export PALEX_RELAY_DATA_DIR="/var/lib/palex-relay"
export PALEX_RELAY_TOKEN="$(openssl rand -hex 32)"
./palex-relay
```

在桌面端 **设置 -> 同步** 中填入你的 HTTPS 中继地址（例如 `https://relay.example.com`）并将令牌存入系统钥匙串即可启用。若仅在局域网内同步，可直接切换至 **加密局域网直连（LAN P2P）**，设置共享配对口令（同样存入系统钥匙串），并可按需添加手动节点如 `198.51.100.10:48787` 或 `workstation.local:48787`。

---

## 开源协议

本项目采用以下双协议开源，您可任选其一遵守：

- [MIT License](./LICENSE-MIT)
- [Apache License, Version 2.0](./LICENSE-APACHE)
