# Palex

低内存、低唤醒的跨平台命令面板启动器与跨设备剪贴板同步工具，覆盖 macOS、Windows 与 iOS 快捷指令。

[English](./README.md) | [简体中文](./README.zh-CN.md)

## 核心设计目标

- **极致轻量化**：统一 Rust 核心 Workspace，无 JVM、无常驻 Node/Python 插件宿主。
- **低功耗与防泄漏**：事件驱动剪贴板监听、图片压缩落盘 + 缩略图 LRU 缓存、macOS 原生调用严格管理 `autoreleasepool`，目标后台空闲唤醒 `< 1.5 次/秒`。
- **私有内网优先同步**：自建轻量 Rust 中继（`palex-relay`）运行于私有组网 + TLS 之后，文本实时推送、图片按需懒加载，原生兼容 iOS 快捷指令。
- **暖纸工作室视觉**：双主题（浅色/深色）锁定 `04-notion-arc-warm` 预设（详见 `DESIGN.md`）。

## 仓库结构

- `crates/palex-protocol` —— 同步协议数据结构（`ClipItem`）、校验、隐私标记与防回环逻辑。
- `crates/palex-core` —— 启动器索引、模糊匹配与缓存核心。
- `crates/palex-clipboard` —— 系统剪贴板监听、隐私过滤与磁盘大对象存储。
- `crates/palex-sync` —— WebSocket 同步客户端、离线游标补齐与图片懒加载。
- `crates/palex-relay` —— 私有组网轻量中继服务端二进制。
- `DESIGN.md` —— 锁定的双主题设计系统规范。

## 开源协议

采用 [MIT](./LICENSE-MIT) 或 [Apache-2.0](./LICENSE-APACHE) 双协议开源。
