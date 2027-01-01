<div align="center">

<h1>SyncClipboard-rs</h1>

<p><strong>轻量、开箱即用的跨平台自托管剪贴板同步工具（Windows · macOS · Linux · Android）</strong></p>

<p><a href="README.md">English</a> · <strong>简体中文</strong></p>

<p>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml"><img src="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/releases"><img src="https://img.shields.io/github/v/release/Xauryan/SyncClipboard-rs?display_name=tag&sort=semver&color=2ea44f" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Rust-2024-DEA584?logo=rust&logoColor=white" alt="Rust">
  <img src="https://img.shields.io/badge/Platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-4c1" alt="Platforms">
</p>

<p>
  <img src="https://img.shields.io/badge/Protocol-CBOR%20%2B%20WSS%20%2B%20HTTP%2F2-1f6feb" alt="Protocol">
  <img src="https://img.shields.io/badge/TLS%201.3-SPKI%20Pinning-0969da" alt="TLS 1.3">
  <img src="https://img.shields.io/badge/E2EE-HPKE%20%2B%20XChaCha20-d73a49" alt="E2EE">
  <img src="https://img.shields.io/badge/Storage-SQLite%20WAL%20%2B%20BLAKE3-003B57?logo=sqlite&logoColor=white" alt="Storage">
  <img src="https://img.shields.io/badge/UI-Win32%20%7C%20AppKit%20%7C%20GTK4%20%7C%20MIUIX-6f42c1" alt="Native UI">
</p>

</div>

**SyncClipboard-rs** 在 Windows、macOS、Linux 与 Android 之间实时同步文本、富文本、图片、文件、目录及可检索剪贴板历史。项目基于 Rust 核心与四端原生界面构建，守护进程常驻内存约 10 MiB，既可由桌面端一键启用内置服务，也可通过单容器多账号 Docker 部署。

## 核心特性

- **原生轻量** — Windows（Win32/Direct2D + Win11 原生深色模式）、macOS（Swift/AppKit 毛玻璃 + SF Symbols）、Linux（GTK4）与 Android（Kotlin/MIUIX）全原生客户端，Rust 后台常驻约 10 MiB。
- **开箱即用** — 首次启动引导向导支持一键建服或扫码配对，提供局域网 mDNS 发现、Android 多服务器档案一键切换、系统托盘控制与开机自启。
- **顺手高频工作流** — 实时同步文本、HTML、图片、文件与文件夹；桌面端支持悬停快捷操作与 `Alt`/`⌘` + `1–9` 键帽秒贴，Android 端支持下拉半屏浮窗磁贴、截屏自动上传与可选验证码自动同步。
- **端到端加密（E2EE）** — 可选独立加密空间，基于 Ed25519、RFC 9180 HPKE 密钥轮换、单条独立密钥与 64 KiB 流式 XChaCha20-Poly1305 加密，支持系统钥匙串与口令双槽解锁。
- **断点续传与流量/缓存治理** — 基于 BLAKE3 内容寻址存储，支持 2 MiB 分块续传、HTTP `Range` 续下、真实字节进度与取消、大媒体自动下载上限及本地 CAS LRU 磁盘配额。
- **多账号自托管** — `10.7 MiB` 静态 Docker 镜像，内置账号/实例双层存储配额、保留策略、可选嵌入式 Web 管理台与可选自托管 Android 唤醒推送。

## 快速开始

### 1. 下载发行包

前往 [GitHub Releases](https://github.com/Xauryan/SyncClipboard-rs/releases) 下载对应平台的发布文件：

| 平台 | 发布文件 |
| --- | --- |
| Windows x86_64 | `syncclipboard-windows-x86_64.zip` |
| macOS 13+（Apple Silicon / Intel） | `syncclipboard-macos-arm64.zip` / `syncclipboard-macos-x86_64.zip` |
| Linux x86_64 | `syncclipboard-linux-x86_64.tar.gz` |
| Android 9+（arm64-v8a） | `syncclipboard-android-arm64.apk` |

解压后将桌面端程序（`scd`、`sc-server`、`sc-worker`、`sc-ui-*`）放在同一目录；macOS 将 `SyncClipboard.app` 拖入 `/Applications`。

### 2. 配对设备

1. 直接打开客户端（`sc-ui-win.exe`、`SyncClipboard.app` 或 `sc-ui-linux`），后台守护进程自动拉起。
2. 选择 **在本机创建同步服务**（标准空间或加密空间），在可信局域网下确认开启局域网访问。
3. 点击 **添加新设备** 展示一次性二维码或复制邀请链接。
4. 在手机或另一台电脑上选择 **加入已有服务**，扫码或粘贴链接即可开始同步。

三端桌面托盘均提供历史面板、手动上传/拉取、定时暂停、添加设备、设置、锁库与开机自启。

## 平台支持

| 功能 | Windows | macOS | Linux | Android | iOS 快捷指令 |
| --- | :---: | :---: | :---: | :---: | :---: |
| 原生界面、向导与扫码配对 | Win32 / D2D | Swift / AppKit | GTK4 | Kotlin / MIUIX | — |
| 文本、HTML 与图片 | ✅ | ✅ | X11 / Wayland | ✅（含 Root/Shizuku 后台） | 明文空间 |
| 文件与目录自动同步（按需开启） | ✅ | ✅ | ✅ | 单文件（分享/导出/可选后台） | 单文件读取 |
| 极速粘贴与快捷入口 | 自动粘贴 + `Alt+1–9` | 复制 + `⌘+1–9` | 可选 X11 + `Alt+1–9` | 半屏浮窗与暂停磁贴 | — |
| 截屏与验证码同步（按需开启） | — | — | — | MediaStore/Root + 通知监听 | — |
| 系统托盘 / 后台与多档案 | 托盘 + HKCU Run | `NSMenu` + `SMAppService` | `dbusmenu` + `systemd`/XDG | Root/Shizuku + 多服务器档案 | — |
| 局域网发现（mDNS） | ✅ | ✅ | ✅ | ✅ | — |
| 图形化 E2EE 与系统钥匙串 | DPAPI / CredMan | Keychain | Secret Service | AndroidKeyStore | — |
| 可选 Doze 推送唤醒 | — | — | — | 自托管 FCM | — |

<details>
<summary><strong>平台说明（macOS Gatekeeper、GNOME 扩展、文件同步与 APK 验签）</strong></summary>

- **macOS 13+**：发行版 `.app` 为 ad-hoc 签名。首次启动可在 **系统设置 → 隐私与安全 → 仍要打开** 中放行；加密空间在此构建下使用口令槽解锁。
- **Linux / GNOME Shell 45–49**：Wayland 优先使用 `ext-data-control-v1` / `zwlr-data-control-v1`。缺少该协议的 GNOME Shell 可安装附带的 D-Bus 扩展以同步文本（锁屏自动暂停）：
  ```sh
  dest="$HOME/.local/share/gnome-shell/extensions/gnome-bridge@syncclipboard.org"
  mkdir -p "$dest" && cp platform/gnome-extension/extension.js platform/gnome-extension/metadata.json "$dest/"
  # 注销重新登录后执行：
  gnome-extensions enable gnome-bridge@syncclipboard.org
  ```
- **文件与目录同步**：在 **设置** 中可分别开启单文件（默认 ≤16 MiB）和目录（默认 ≤32 MiB）自动同步；剪切操作与云占位符（OneDrive/iCloud）会自动跳过。加密空间的文件通过界面或 `scd pull-file` 显式导出。
- **Android 验签与校验和**：官方发布 APK 经 V1/V2/V3 签名且 16 KiB 对齐，证书 SHA-256 指纹为：
  ```text
  7D:D2:25:12:8B:ED:07:4E:4C:84:F7:2D:65:D1:B9:96:B3:FF:61:28:A2:9B:C1:BD:9E:76:0C:C3:56:B5:A3:BB
  ```
  可使用 `apksigner verify --print-certs syncclipboard-android-arm64.apk` 验签，使用 `sha256sum --ignore-missing -c SHA256SUMS` 校验发布包。

</details>

## 端到端加密（E2EE）

加密空间与明文空间独立存储，每条记录和附件均使用独立随机密钥加密：

- **密码学方案**：Ed25519 设备身份签名、RFC 9180 HPKE（X25519）密钥纪元轮换、64 KiB `XChaCha20-Poly1305` 流式附件加密。
- **双槽本地解锁**：随机 256-bit `LocalVaultKey` 同时由系统钥匙串与 Argon2id 口令槽独立封装，修改口令或切换本机记住密钥即时生效，无需重写本地加密库。
- **恢复与清理**：Bech32m 恢复码可跨密钥纪元恢复加密历史；保留策略与永久删除直接作用于密文元数据。

## 自托管部署

使用静态 `FROM scratch` 镜像（`10.7 MiB`，非特权用户 `65532:65532`）部署多账号服务端：

```sh
docker build -f packaging/docker/Dockerfile -t syncclipboard-server .
docker run --rm \
  -p 8765:8765 \
  -p 127.0.0.1:8766:8766 \
  -e SC_LISTEN=0.0.0.0:8765 \
  -e SC_ENDPOINT=sync.example.org:8765 \
  -e SC_WEBUI_LISTEN=0.0.0.0:8766 \
  -e SC_WEBUI_BEHIND_PROXY=1 \
  -e SC_ADMIN_USER=admin \
  -e SC_ADMIN_PASSWORD='change-me-strong-password' \
  -e SC_INSTANCE_QUOTA_BYTES=10737418240 \
  -v syncclip-data:/data \
  syncclipboard-server
```

- **嵌入式 Web 管理台**：通过独立端口环境变量 `SC_WEBUI_LISTEN` 开启（gzip 后 `12.9 KiB`），用于管理多账号、存储配额、保留策略、二维码邀请、设备吊销、iOS Bridge 令牌与垃圾回收。
- **可选 Android Doze 唤醒推送**：可在 `sc-server` 直接配置自有 Firebase 项目（`FcmDirect`），或部署仓库附带的 Cloudflare Worker 模板 [tools/sc-push-relay/](tools/sc-push-relay/README.md)（`FcmRelay`），仅发送无正文同步唤醒信号。
- **命令行自动化**：全部桌面与服务端能力均支持通过 `scd`（`daemon`、`pair`、`push`、`pull`、`search`、`push-file`、`pull-file`、`push-dir`、`pull-dir`、`vault ...`）与 `sc-server invite` 脚本调用。

完整环境变量与运维说明见 [packaging/docker/deploy.md](packaging/docker/deploy.md)。

## 资源占用与性能

基于 `v1.2.0` Release 构建实测（Ubuntu x86_64，真实 TLS 1.3 / WSS / HTTP/2 回环）：

| 指标 | 实测值 |
| --- | ---: |
| `scd` 空载常驻内存（明文 / E2EE） | **9.7 MiB** / **10.1 MiB** |
| `sc-server` 空载常驻内存（明文 / E2EE） | **8.0 MiB** / **7.9 MiB** |
| 桌面 UI 二进制（`sc-ui-win.exe` / `sc-ui-linux`） | **838.5 KiB** / **863.3 KiB** |
| Android arm64 R8 发布 APK | **11.22 MiB** |
| `sc-server` Docker 镜像 | **10.7 MiB** |
| 嵌入式 WebUI（gzip） | **12.9 KiB** |
| 同步延迟 P50（文本 / 4K PNG / 8 MiB 加密文件） | **~1 ms** / **44.7 ms** / **181.9 ms** |

## 系统架构

```mermaid
flowchart LR
    UI["Win32/D2D · AppKit · GTK4"] <-->|IPC| D["scd"]
    D <-->|jobs| W["sc-worker"]
    D -.->|"受控托管"| S["sc-server :8765"]
    D <-->|WSS + HTTP/2 TLS 1.3| S
    A["Android 应用"] <-->|JNI| R["sc-ffi-android"]
    R <-->|WSS + HTTP/2 TLS 1.3| S
    S -.->|"可选唤醒"| F["自托管 FCM / Worker"]
    B["管理浏览器"] <-->|"可选 WebUI 端口"| S
    I["iOS 快捷指令"] <-->|HTTPS| S
```

## 从源码构建

需要稳定版 Rust（Edition 2024）：

| 平台 | 构建依赖 | 构建命令 |
| --- | --- | --- |
| Linux x86_64 | C 编译器、`pkg-config`、`libgtk-4-dev` | `cargo build --release --locked -p scd -p sc-worker -p sc-server -p sc-ui-linux` |
| Windows x86_64 | Rust MSVC、VS C++ Build Tools | `./packaging/windows/build.ps1` |
| macOS 13+ | Xcode、Swift 5.9+、对应 Rust 目标 | `bash packaging/macos/build.sh x86_64` / `arm64` |
| Android arm64 | JDK 21、Gradle 9.5、SDK 36、NDK 28.2 | `bash .github/scripts/android-native.sh && bash .github/scripts/build-android.sh` |

## 文档与许可

- [架构设计](docs/architecture.md) · [Docker 部署指南](packaging/docker/deploy.md) · [FCM 中继模板](tools/sc-push-relay/README.md) · [更新日志](CHANGELOG.md) · [贡献指南](CONTRIBUTING.md) · [安全说明](SECURITY.md)
- 灵感源自 [SyncClipboard](https://github.com/Jeric-X/SyncClipboard)，基于 [MIT 许可证](LICENSE) 开源。
