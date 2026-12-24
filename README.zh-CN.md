![Palex](./assets/social-preview.png)

# Palex

低内存、低唤醒的跨平台命令面板启动器、可扩展日常工具中枢与跨设备剪贴板同步工具，覆盖 macOS、Windows 与 iOS 快捷指令。

[English](./README.md) | [简体中文](./README.zh-CN.md) | [设计系统](./DESIGN.md)

[![Latest Release](https://img.shields.io/github/v/release/Nexusyyan/palex?style=flat-square&label=release&color=2b2926&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Nexusyyan/palex/ci.yml?branch=main&style=flat-square&label=CI&labelColor=2b2926)](https://github.com/Nexusyyan/palex/actions/workflows/ci.yml)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Windows-2b2926?style=flat-square&labelColor=57534e)](https://github.com/Nexusyyan/palex/releases)
[![Stack](https://img.shields.io/badge/stack-Rust%20%2B%20Tauri%20v2-2b2926?style=flat-square&labelColor=57534e)](./Cargo.toml)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-2b2926?style=flat-square&labelColor=57534e)](./LICENSE-MIT)

---

## 下载安装

所有预编译发行包与校验文件均由 GitHub Actions 从源码透明构建并发布至 [GitHub Releases](https://github.com/Nexusyyan/palex/releases)。桌面端内置**应用内自更新**（**设置 -> 通用 -> 软件更新**），支持系统代理与直连回退检测、强制 `SHA256SUMS.txt` 校验、PE64 / Mach-O 与 `codesign` 完整性校验、随时取消下载，以及基于独立 `--apply-update --plan` 助手的可回滚原子替换与重启提示。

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

- **极速本地启动器、渐进式 Provider 中枢与 64px 磁盘图标缓存**
  - 统一 10 个 crate 的 Rust Workspace 架构，无 JVM、无常驻 Node/Python 插件宿主、无常驻内存全盘文件索引。
  - 两阶段渐进式搜索：本地结果亚毫秒返回，异步 Provider 通过 `palex://search-patch` 流式补齐，支持单调 `queryId` 取消与作用域前缀胶囊（`f `、`tr `、`> `、`ssh ` 等）。
  - 基于 `nucleo-matcher` 的模糊匹配与 Frecency 排序，配备统一右侧详情预览面板（`PaletteDetailPane`）；纯 Rust `.icns`/PNG 与 Win32 `SHGetFileInfoW` 图标缩放严格落盘为 `<= 64px` 应用及扩展名缓存（默认上限 512 项 / 16 MiB），不在内存中滞留未压缩大图。
- **Tier 1 内置日常 Provider（`palex-files` 与 `palex-tools`）**
  - **跨平台文件搜索（`f ` / `file ` + 可选全局混排）**：
    - **Windows**：通过纯 Rust `everything-ipc` 直连 voidtools Everything 1.5（`Named Pipe`）与 Everything 1.4（`WM_COPYDATA`）IPC，未运行 Everything 时自动退回有界浅层目录扫描。
    - **macOS**：异步调用系统 Spotlight（`mdfind`），输入变化或取消时立即终止子进程。
    - 支持多动作快捷操作（`Enter` 打开、`Shift+Enter` 在访达/资源管理器中显示、`Cmd/Ctrl+C` 复制路径、`Alt+Enter` 在终端打开）以及右侧文件元数据预览。
  - **智能求值（Smart Eval）**：统一内联求值卡片，覆盖四则运算、离线优先汇率换算（内置 30+ 常用货币基准表 + 12 小时 SQLite `KvCache` 过期后台刷新）、单位换算（数据容量、长度、重量、温度、CSS）、时间戳/时区转换、进制转换（`0x` / `0b` / `0o`）以及色板预览（`#hex`、`rgb()`、`hsl()`）。
  - **网页快捷搜索（Web Quicklinks）**：支持可自定义的 `{query}` URL 模板（默认内置 `g`、`gh`、`ddg`、`wiki`、`mdn`、`crates`、`yt`，可在 **设置 -> 扩展与插件** 自由增删），带 URL 编码与 Frecency 排序。
  - **快捷终端与 SSH 配置（`> ` / `$ `、`ssh `）**：严格采用 `OnSubmitOnly` 策略（输入过程绝不自动执行命令），内置危险命令分类与内联两步确认保护（如 `rm -rf`、`mkfs`、`dd`、管道直连 shell 等），支持右侧面板有界流式输出（`Shift+Enter` 可在外部终端运行）；`ssh ` 自动解析 `~/.ssh/config`（基于文件 mtime 缓存）并一键唤起终端连接。
  - **双模翻译（`tr ` / `fy `）**：默认隐私优先的显式前缀触发（`ambient = false`，绝不将普通本地查询意外外发），开箱即用内置免密钥 MyMemory 免费通道，也支持在设置中切换 OpenAI 兼容接口（含本地 Ollama）或 DeepL Free/Pro，API Key 独立保存在系统钥匙串中，并提供 7 天 SQLite 本地缓存。
  - **系统操作（System Actions）**：支持锁屏、休眠、清空废纸篓/回收站（两步高危确认）、切换系统深浅色外观、复制本机局域网 IP（零外发数据包）以及重启访达/资源管理器。
  - **开发者与文本工具（Dev & Text Utilities）**：100% 离线运行 `uuid`（v4/v7）、`b64`、`url`、`jwt`（解码 Header/Payload 并检查 `exp` 过期状态）、`sha256`、`json` 格式化/压缩以及隐私安全密码生成器 `pw`（CSPRNG 随机生成并以 `record_history = false` 隐秘复制，绝不进入剪贴板历史与同步），无内联参数时自动回退读取最新剪贴板文本。
- **Tier 2 外部进程插件引擎（`palex-plugins`）**
  - 按深度 1 扫描 `<data_dir>/plugins/<id>/manifest.json`（上限 64 个，严格限制入口相对路径防止目录穿越，`apiVersion: 1`），**启动阶段零子进程**。
  - 基于 stdio 的 NDJSON JSON-RPC 2.0 协议（`initialize`、`query`、`cancel`、`execute`、`shutdown`），首次命中时懒启动，空闲超过 `idleTimeoutMs` 自动回收（静默状态 `0 MB` 内存 / `0` 唤醒），内置连续 3 次故障熔断保护，并可在 **设置 -> 扩展与插件** 自动渲染 `settingsSchema` 表单。
- **低功耗、隐私优先剪贴板引擎**
  - 轻量后台监听（`750 ms` O(1) 系统变更计数检测，空闲唤醒 `< 1.5 次/秒`），macOS Objective-C FFI 调用均严格包裹在 `objc2::rc::autoreleasepool` 中防止内存泄漏。
  - 在存储与同步前严格遵守系统隐私标记（`org.nspasteboard.ConcealedType`、`org.nspasteboard.TransientType`、`CanIncludeInClipboardHistory`、`ExcludeClipboardContentFromMonitorProcessing`）与可自定义密码管理器黑名单。
  - 内容寻址磁盘大对象存储 + `<= 16 MiB` 压缩缩略图 LRU 缓存 + `EchoGuard` 防回环抑制。
- **双模跨设备同步：私有中继 & 加密局域网直连（LAN P2P）**
  - **私有中继模式（Private Relay）**：通过 WebSocket + HTTP 连接自托管 `palex-relay`（部署于私有组网 VPN 与 TLS 之后），支持单调 `last_seq` 离线游标补齐、图片原图按需懒加载，并原生兼容 iOS 快捷指令。
  - **加密局域网直连（Encrypted LAN P2P）**：无需服务器即可在同局域网设备间直接同步——采用两轮 HKDF-SHA256 + HMAC-SHA256 双向认证握手与 ChaCha20-Poly1305 AEAD 加密 TCP 帧传输（默认端口 `48787`），低功耗 UDP 组播仅广播 HMAC 群组指纹（`239.255.77.88:48788`，绝不广播明文密钥），支持手动添加 `host:port` 对端及分片加密图片懒加载与增量 SHA-256 校验。
  - **系统钥匙串凭据隔离**：中继 Bearer 令牌、局域网配对密钥与翻译/插件 API Key 均分别独立安全存储在 macOS 钥匙串或 Windows 凭据管理器（`keyring`）中，绝不写入 `settings.json`，双模实时切换时互不覆盖。
- **原生系统集成与暖纸工作室双主题界面**
  - 原生 **开机自启（Launch at Login）**：macOS 原子写入/清理 `~/Library/LaunchAgents/io.github.nexusyyan.palex.plist`，Windows 维护 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`（检测到 `PALEX_DATA_DIR` 时自动隔离跳过，不污染宿主自启项）。
  - 严格锁定 `04-notion-arc-warm` 视觉体系（详见 `DESIGN.md`），提供暖纸浅色与暖炭深色双主题、9 组柔和低饱和标签配色、中英双语切换；设置窗口按需惰性创建、关闭即彻底销毁 WebView 回收内存。

---

## 常用前缀与快捷触发

| 触发前缀 / 语法 | 所属 Provider | 示例 | 说明 |
| --- | --- | --- | --- |
| `f <关键词>` / `file <关键词>` | 文件搜索 | `f quarterly` | Windows 使用 Everything 1.5/1.4 IPC，macOS 使用 Spotlight；支持可选全局混排 |
| *（直接输入）* | 智能求值 | `100 usd to cny`、`256 MiB to MB`、`now`、`#cf4529` | 高亮卡片即时展示；汇率采用内置基准表 + 12 小时缓存后台刷新 |
| `g` / `gh` / `mdn` / `crates` ... | 网页快捷搜索 | `gh tauri v2` | 可在 **设置 -> 扩展与插件** 自定义 `{query}` URL 模板 |
| `> <命令>` / `$ <命令>` | 快捷终端 | `> git status` | `OnSubmitOnly` 模式；危险命令两步确认；支持面板内联流式输出 |
| `ssh <别名>` | SSH 配置 | `ssh prod` | 解析 `~/.ssh/config`（mtime 缓存），回车直接在外部终端连接 |
| `tr <文本>` / `fy <文本>` | 双模翻译 | `tr ->ja hello world` | 显式前缀防误传（`ambient = false`）；支持免费 / OpenAI 兼容 / DeepL |
| `uuid`、`b64`、`url`、`jwt`、`sha256`、`json`、`pw` | 开发者与文本工具 | `jwt`、`pw 24` | 100% 离线；无参数时自动取剪贴板文本；`pw` 隐秘复制不留历史 |

---

## AI 集成

Palex 在同一桌面端二进制中原生提供结构化 **CLI（`--json`）** 与官方 **stdio MCP Server（`palex mcp`）**，方便 AI 代理（AGY、Claude Code、Codex、Pi）在不操作 GUI 的前提下完成健康诊断、状态检查、剪贴板/工具查询与受保护写入。

### CLI（`--json`）与 `--profile` 隔离

所有 CLI 子命令均在无头模式下直接执行，不创建窗口、不抢占桌面单实例锁。开启 `--json` 后 stdout 严格输出单个 JSON 信封（`{"ok":true,"data":...}` 或 `{"ok":false,"error":{"code","message","hint"}}`；退出码 `0` 成功、`1` 业务错误、`2` 参数错误）。自动化测试请始终传入 `--profile <DIR>`（或 `PALEX_PROFILE`，同时兼容旧版 `PALEX_DATA_DIR`）：

```bash
# 健康诊断、脱敏运行状态、按日滚动 JSONL 日志与诊断包导出
palex --profile /tmp/palex-test --json doctor
palex --profile /tmp/palex-test --json status
palex --profile /tmp/palex-test --json logs --lines 50
palex --profile /tmp/palex-test --json debug-bundle --out /tmp/palex-debug.zip

# 无头搜索、离线求值、剪贴板、网页直达、设置与 SSH 主机查询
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

### MCP 服务（`palex mcp`）

一键打印指向当前可执行文件的客户端配置片段：

```bash
palex mcp --print-config
```

MCP 服务内置 18 个带完整注解的工具（`doctor`、`status`、`tail_logs`、`create_debug_bundle`、`search_palette`、`eval_expression`、`list_clipboard`、`add_clipboard_text`、`toggle_pin_clip`、`delete_clip`、`clear_unpinned_clips`、`get_settings`、`update_settings`、`list_quicklinks`、`add_quicklink`、`remove_quicklink`、`list_ssh_hosts`、`list_extensions`）。写操作均支持 `dry_run: true` 预览，删除/清空类高危操作强制要求 `confirm: true`，全部变更自动写入 `<profile>/logs/app.jsonl.YYYY-MM-DD` 的 `target: "audit"` 审计日志。

**AGY**（`~/.gemini/config/mcp_config.json`）/ **Claude Code**（`.mcp.json`）：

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

**Claude Code CLI**：

```bash
claude mcp add palex -- /Applications/Palex.app/Contents/MacOS/palex mcp
```

**Codex**（`~/.codex/config.toml`）：

```toml
[mcp_servers.palex]
command = "/Applications/Palex.app/Contents/MacOS/palex"
args = ["mcp"]
```

---

## 外部进程插件（Tier 2）

在 `<data_dir>/plugins/<id>/` 目录下放置 `manifest.json` 及可执行脚本/二进制程序，随后在 **设置 -> 扩展与插件** 中点击 **重新加载** 即可发现：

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

外部插件在应用启动阶段不会拉起任何子进程，仅在首次匹配查询时按需启动，通过 `stdin`/`stdout` 传输换行分隔的 JSON-RPC 2.0 消息（`initialize`、`query`、`cancel`、`execute`、`shutdown`），空闲超过 `idleTimeoutMs` 后自动回收进程。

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
│   ├── palex-plugin-api/       # SearchProvider/HostContext 契约、DetailView/HostEffect DTO、KvCache 与 RPC 协议
│   ├── palex-plugins/          # Tier 2 清单发现、懒启动 stdio JSON-RPC 运行时与空闲进程回收
│   ├── palex-core/             # 启动器引擎、nucleo 模糊排序、系统打开/定位/终端工具与 64px 图标缓存
│   ├── palex-files/            # 跨平台文件搜索（Win Everything 1.4/1.5 IPC + 兜底扫描，macOS Spotlight）
│   ├── palex-tools/            # SmartEval、Quicklinks、QuickShell+SSH、Translator、SystemActions 与 DevUtils
│   ├── palex-clipboard/        # 剪贴板监听、隐私过滤、SQLite WAL 与大对象/缩略图 LRU
│   ├── palex-sync/             # 中继 WebSocket 客户端与加密 LAN P2P 发现/传输引擎
│   └── palex-relay/            # 独立 axum + SQLite 私有中继服务端二进制
├── src-tauri/                  # Tauri v2 桌面宿主、ProviderHub、开机自启、钥匙串、托盘与便携模式
├── src/                        # React + TypeScript 界面、PaletteDetailPane、扩展设置、tokens.css、EN/zh-CN
├── Cargo.toml                  # 统一根目录 Cargo Workspace（10 个 crate）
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
