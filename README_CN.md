<div align="center">

<h1>SyncClipboard-rs</h1>

<p><strong>面向 Windows、macOS、Linux 与 Android 的零 CLI 开箱即用自托管剪贴板同步工具</strong></p>

<p><a href="README.md">English</a> · <strong>简体中文</strong></p>

<p>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml"><img src="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/releases"><img src="https://img.shields.io/github/v/release/Xauryan/SyncClipboard-rs?display_name=tag&sort=semver&color=2ea44f" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Rust-Edition%202024-DEA584?logo=rust&logoColor=white" alt="Rust Edition 2024">
  <img src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-4c1" alt="Platforms">
</p>

<p>
  <img src="https://img.shields.io/badge/Tokio-Async-000000?logo=rust&logoColor=white" alt="Tokio">
  <img src="https://img.shields.io/badge/Axum-HTTP%2F2%20%2B%20WSS-1f6feb" alt="Axum">
  <img src="https://img.shields.io/badge/TLS%201.3-rustls%20SPKI%20Pinning-0969da" alt="TLS 1.3">
  <img src="https://img.shields.io/badge/BLAKE3-Content%20Addressed-6f42c1" alt="BLAKE3">
  <img src="https://img.shields.io/badge/E2EE-XChaCha20--Poly1305%20%2B%20HPKE-d73a49" alt="E2EE">
  <img src="https://img.shields.io/badge/SQLite-WAL%20%2B%20FTS5-003B57?logo=sqlite&logoColor=white" alt="SQLite">
</p>

<p>
  <img src="https://img.shields.io/badge/Windows-Win32%20%2B%20Direct2D-0078D6?logo=windows&logoColor=white" alt="Windows">
  <img src="https://img.shields.io/badge/macOS-Swift%20%2B%20AppKit-000000?logo=apple&logoColor=white" alt="macOS">
  <img src="https://img.shields.io/badge/Linux-GTK4%20%2B%20X11%2FWayland-FCC624?logo=linux&logoColor=black" alt="Linux">
  <img src="https://img.shields.io/badge/Android-Jetpack%20Compose%20%2B%20JNI-3DDC84?logo=android&logoColor=white" alt="Android">
</p>

</div>

**SyncClipboard-rs** 是一套基于 Rust 核心与四端原生界面的轻量级自托管剪贴板同步套件。支持在 Windows、macOS、Linux 和 Android 之间同步文本、富文本、图片、文件、目录与可检索历史——既支持桌面端一键创建内置服务开箱即用，也支持单容器多账号 Docker 部署与轻量 Web 管理台——同时将后台常驻守护进程内存控制在 10 MiB 左右。

**SyncClip vNext** 协议使用整型键 CBOR + WSS 传输实时事件，使用 TLS 1.3 + HTTP/2 传输 BLAKE3 内容寻址对象，与原版 .NET SyncClipboard、SignalR 和 WebDAV 服务端不兼容。

## 30 秒零 CLI 快速上手

### 1. 下载发行包

前往 [GitHub Releases](https://github.com/Xauryan/SyncClipboard-rs/releases) 下载对应平台的压缩包或安装包以及 `SHA256SUMS`。

| 平台 | 发布文件 |
| --- | --- |
| Linux x86_64 | `syncclipboard-linux-x86_64.tar.gz` |
| Windows x86_64 | `syncclipboard-windows-x86_64.zip` |
| macOS 13+ (Intel) | `syncclipboard-macos-x86_64.zip` |
| macOS 13+ (Apple Silicon) | `syncclipboard-macos-arm64.zip` |
| Android 9+ (arm64-v8a) | `syncclipboard-android-arm64.apk` |

运行前核验校验和：
- Linux：`sha256sum --ignore-missing -c SHA256SUMS`
- macOS：`shasum -a 256 <file>`
- Windows：`Get-FileHash <file> -Algorithm SHA256`

请将解压后的桌面程序（`scd`、`sc-server`、`sc-worker`、`sc-ui-*`）保留在同一目录；macOS 将 `SyncClipboard.app` 拖入 `/Applications`。

### 2. 图形化向导两步完成双端同步

1. **直接打开客户端**（`sc-ui-win.exe`、`sc-ui-linux` 或 `SyncClipboard.app`），程序会自动拉起后台 `scd` 并进入首次引导向导。
2. 选择 **在本机创建同步服务**（可选标准空间或端到端加密空间），在可信局域网下确认开启局域网 TLS 1.3 访问。
3. 点击 **添加新设备** 生成一次性配对二维码（复制邀请链接时自动附带系统敏感排除标记，不进入剪贴板历史）。
4. 在手机或第二台电脑上选择 **加入已有服务**，使用 Android 离线扫码（Camera2 + ZXing）或粘贴邀请码完成配对；也支持按需 mDNS 发现局域网匿名服务（`_syncclip._tcp.local.`），配对前始终强制核验 SPKI SHA-256 指纹。

### 3. 系统托盘与富历史面板

三端桌面托盘（Windows `WS_POPUP`、macOS `NSStatusItem`、Linux `com.canonical.dbusmenu`）统一提供：实时状态、打开历史、上传当前剪贴板、拉取并应用最新、暂停同步（15 分钟 / 1 小时 / 手动恢复）、添加新设备、设置、锁定加密空间和退出，并支持原生开机自启。

四端历史界面均支持：
- **全部 / 文本 / 图片 / 文件 / 链接 / 星标 / 回收站** 筛选条，以及明文 FTS5 全文检索 / 加密空间有界内存检索；
- **图片网格视图**、**跨页多选批量操作**（星标 / 置顶 / 软删 / 永久删除）与 **50%–200% 缩放**。

## 平台能力矩阵

| 能力 | Windows | macOS | Linux | Android | iOS 快捷指令 |
| --- | --- | --- | --- | --- | --- |
| 零 CLI 向导、二维码与设置 | Win32 + Direct2D | Swift + AppKit | GTK4 | Compose M3 + 离线扫码 | — |
| 文本、HTML 与图片 | 文本、`CF_HTML`、PNG、JPEG、GIF、WebP | NSPasteboard | X11 / Wayland¹ | 分享、快捷入口、图片网格 | 上传 / 读取（明文） |
| 显式开启的文件/目录自动同步 | 单文件 ≤16 MiB，目录 ≤32 MiB² | 单文件 ≤16 MiB，目录 ≤32 MiB² | 单文件 ≤16 MiB，目录 ≤32 MiB² | 分享 / 导出（单文件） | 单文件读取 |
| 历史面板激活后自动粘贴 | 原生 `Ctrl+V` | 复制 + 快捷键 | 可选 X11 `xtest`³ / Wayland 提示 | — | — |
| 系统托盘与开机自启 | 托盘 + HKCU Run | `NSMenu` + `SMAppService` | `dbusmenu` + `systemd`/XDG | 前台服务（Root/Shizuku） | — |
| 按需局域网发现（mDNS） | 纯 Rust UDP | 纯 Rust UDP | 纯 Rust UDP | `NsdManager` | — |
| 完整图形化 E2EE + OS 钥匙串 | DPAPI / CredMan | Keychain `ThisDeviceOnly` | `zbus` Secret Service | AndroidKeyStore AES-GCM | — |
| 可选自托管 Doze 推送唤醒 | — | — | — | 隔离 `:push-fcm`⁴ | — |

### ¹ Linux、Wayland 与 GNOME Shell
使用 `sc-ui-linux` 或 X11 热键 `Ctrl+Alt+V` 打开历史面板。Wayland 依次尝试 `ext-data-control-v1` 与 `zwlr-data-control-v1`。若 GNOME Shell 45–49 缺少 data-control，可安装可选扩展通过 D-Bus 桥接纯文本（锁屏自动暂停、解锁自动恢复）：

```sh
dest="$HOME/.local/share/gnome-shell/extensions/gnome-bridge@syncclipboard.org"
mkdir -p "$dest"
cp platform/gnome-extension/extension.js platform/gnome-extension/metadata.json "$dest/"
```

注销重新登录后运行 `gnome-extensions enable gnome-bridge@syncclipboard.org`。

### ² 显式开启的文件与目录剪贴板同步
文件同步**默认关闭**，需在设置中显式开启。开启后，不超过 16 MiB（可配）的单文件会自动上传并在接收端安全物化，写回剪贴板（`CF_HDROP`、`public.file-url`、`text/uri-list`）前双重校验 `local_clipboard_generation` 与 `head_rev` 防止覆盖本地新复制内容。目录同步为独立开关（默认 32 MiB / 256 项 / 深度 8 / 250 ms 只读预检）。本地捕获始终忽略剪切操作（Windows `DROPEFFECT_MOVE`、GNOME 与 KDE Dolphin 剪切标记）和云占位符（OneDrive/iCloud），且绝不改写本地剪贴板。加密空间严禁自动落盘明文文件，需使用显式 `pull-file` 或 Android 活跃会话导出。

### ³ X11 可选自动粘贴与 Wayland
Linux 绝不注入 `Ctrl+C`（避免终端误发 `SIGINT`）。X11 开启自动粘贴后使用纯 Rust `x11rb::xtest`，校验焦点与修饰键释放后向普通窗口发送 `Ctrl+V`、向识别出的终端发送 `Ctrl+Shift+V`。Wayland 绝不使用 `/dev/uinput`，激活条目后写入剪贴板并展示温和的粘贴提示。

### ⁴ Android 签名校验、E2EE 与可选自托管推送
正式 Release 生成经 V1/V2/V3 签名且 16 KiB 对齐的可直接安装 APK，可用以下指纹验签：

```sh
"$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --verbose --print-certs syncclipboard-android-arm64.apk
```

官方签名指纹：`7D:D2:25:12:8B:ED:07:4E:4C:84:F7:2D:65:D1:B9:96:B3:FF:61:28:A2:9B:C1:BD:9E:76:0C:C3:56:B5:A3:BB`

- **零 GMS 可用**：离线扫码采用系统 Camera2 + R8 裁剪后的 `zxing:core`（无 ML Kit / Play Services Vision）。`:push-fcm` 模块移除 `FirebaseInitProvider` 且排除全部 Firebase Analytics/Measurement 依赖，仅在自建服务端下发公开的 4 项客户端参数时才动态初始化 `FirebaseOptions`；非 GMS 设备（如华为 / AOSP / GrapheneOS）优雅降级、零崩溃。
- **Android E2EE**：基于硬件 `AndroidKeyStore` AES-GCM 与 Argon2id 双槽封装本地密钥；加密图片预览全程在内存中解码渲染（零明文写盘），锁定空间时立即撤销全部 `FileProvider` 临时授权并清空导出缓存。

### macOS 13+
两份 macOS 归档最低支持 `MACOSX_DEPLOYMENT_TARGET=13.0`，采用由内向外 ad-hoc 签名（未经 Apple 公证）。首次启动如遇 Gatekeeper 提示，请在**系统设置 → 隐私与安全 → 安全性**点击 **仍要打开**。由于 `kSecUseDataProtectionKeychain` 需要带钥匙串权限的正式签名，未签名构建会自动回退至 Argon2id 口令槽解锁。

## 端到端加密（E2EE）

可在首次引导向导、设置页或通过 `sc-server --encrypted` 创建独立的端到端加密空间。加密空间与明文空间物理隔离，采用 Ed25519 设备签名、RFC 9180 HPKE（X25519）密钥轮换、每条记录独立随机 DEK 与 64 KiB XChaCha20-Poly1305 流式附件加密。

- **双槽密钥封装**：随机 256-bit `LocalVaultKey` 同时由系统钥匙串（槽 1）与 Argon2id 口令 KEK（槽 2）独立封装；修改口令或开关“本机记住密钥”**无需重写加密数据库**。普通成员可用 OS 钥匙串零口令自动解锁；唯一空间管理员强制保留口令兜底。
- **恢复码边界**：Bech32m 恢复码用于恢复各代加密剪贴板内容；管理员签名身份需单独妥善保管口令或管理员设备以保留成员审批与轮换权限。
- **服务端清理兼容**：加密空间支持不解密前提下的原子永久删除（`PurgeItems`）与空间保留策略；目录同步与 iOS 快捷指令桥接保持明文空间专用。

## 自托管多账号服务端、轻量 WebUI 与可选推送

使用静态 musl `FROM scratch` 镜像（**10.69 MiB**，非特权用户 `65532:65532`）部署单容器多账号服务：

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

- **严格端口隔离**：同步端口 `8765` 仅运行 `SyncClip vNext`（TLS 1.3 + SPKI Pin + 全局 `Origin -> 403`）。零构建嵌入式 WebUI（裸体积 `<36 KiB` / gzip `<13.5 KiB`）仅通过可选环境变量 `SC_WEBUI_LISTEN` 开启，非回环地址强制要求 TLS 或显式声明 `SC_WEBUI_BEHIND_PROXY=1`。WebUI 仅提供控制面管理（多账号、单账号逻辑配额与实例物理配额及 `507` 拦截、保留策略、动态二维码邀请、设备吊销、iOS Bridge 令牌、GC 与用量对账），绝不接触剪贴板正文或 E2EE 私钥。
- **可选自托管 Android 推送**：本项目**不运营任何官方公共推送中继**。需要 Android Doze 后台唤醒的自托管用户，可直接在 `sc-server` 配置自己的免费 Firebase 项目（`FcmDirect`，零 Firebase Admin SDK），或自行部署仓库附带的 Cloudflare Worker 模板 [tools/sc-push-relay/](tools/sc-push-relay/README.md)（`FcmRelay`）。全部唤醒载荷严格无正文（固定 `{"v":"1","type":"sync"}`，高优先级，60s TTL）。
- 完整环境变量、多账号管理与双层配额说明见 [packaging/docker/deploy.md](packaging/docker/deploy.md)。

## CLI 速查

桌面全功能同样支持命令行自动化：
- `scd daemon [--builtin-server]` / `scd stop` / `scd status` / `scd pair <URI>`
- `scd push <text>` / `scd pull` / `scd search <query>` / `scd push-file <path>` / `scd pull-file <dir>` / `scd push-dir <dir>` / `scd pull-dir <dir>`
- `scd vault create | join | admit | unlock | rotate | revoke | recovery | recover | info`
- `sc-server invite --home <dir> --endpoint <host:port>`（服务端运行期间也可离线动态签发 `v=2` 邀请）

## 系统架构

```mermaid
flowchart LR
    UI["Win32/D2D · GTK4 · Swift/AppKit"] <-->|IPC| D["scd"]
    D <-->|jobs| W["sc-worker"]
    D -.->|"--supervised CBOR"| S["sc-server :8765"]
    D <-->|WSS + HTTPS TLS 1.3| S
    A["Android Compose / Quick Entry"] <-->|JNI| R["sc-ffi-android"]
    R <-->|WSS + HTTPS TLS 1.3| S
    S -.->|"可选无正文唤醒"| F["自托管 FCM / Worker"]
    B["管理浏览器"] <-->|可选 SC_WEBUI_LISTEN| S
    I["iOS 快捷指令（明文）"] <-->|HTTPS| S
```

CI 通过 [check-dependencies.sh](.github/scripts/check-dependencies.sh) 与 [check-android.sh](.github/scripts/check-android.sh) 严格守护依赖隔离：`sc-model` 零 I/O、`sc-core` 零 Tokio/HTTP/GUI、`sc-ipc` 默认零 Tokio、`sc-ui-core`/`sc-ffi-ui` 零数据库/TLS/媒体编解码、`scd` 零 GUI/媒体/OpenSSL、`sc-server` 零 `sc-ipc`/Firebase Admin SDK/OpenSSL/GUI，Android `:quick-entry` 与 `:push-fcm` 零 Compose。

## 实测数据（`v1.1.0`）

### Linux 已连接空载 RSS（`tests/idle.py`，20 次采样中位数）
| 进程 | 明文模式 | 加密模式 | 目标门禁 |
| --- | ---: | ---: | ---: |
| `scd` | **9.73 MiB** | **10.13 MiB** | < 10.5 MiB |
| `sc-server` | **7.95 MiB** | **7.88 MiB** | < 9.0 MiB |

### 发行产物体积
| 产物 | 实测体积 | 预算门禁 |
| --- | ---: | ---: |
| `sc-ui-win.exe`（Windows GNU Release） | **783.0 KiB** | < 800 KiB |
| `sc-ui-linux`（Linux GTK4 Release） | **783.0 KiB** | < 950 KiB |
| 嵌入式 WebUI（`index.html` + `app.css` + `app.js`） | **34.5 KiB** 裸 / **12.9 KiB** gzip | < 60 KiB / < 25 KiB |
| `sc-server` `FROM scratch` Docker 镜像 | **10.69 MiB** | < 12 MiB |
| `app-release-unsigned.apk`（Android arm64） | **9.78 MiB** | — |

回环同步延迟（Ubuntu x86_64 Release，真实 TCP/TLS 1.3/WSS/HTTPS，100 样本，见 `docs/milestone-5.md`）：明文短文本 **0.98 ms** P50、加密短文本 **0.93 ms** P50、4K PNG **44.7 ms** P50、加密 8 MiB 文件 **181.9 ms** P50。

## 从源码构建

在仓库根目录使用稳定版 Rust（Edition 2024）与仓库锁定的 `Cargo.lock` 构建：

| 平台 | 构建依赖 | 构建命令 |
| --- | --- | --- |
| Linux x86_64 | C 编译器、`pkg-config`、`libgtk-4-dev` | `cargo build --release --locked -p scd -p sc-worker -p sc-server -p sc-ui-linux` |
| Windows x86_64 | Rust MSVC、VS C++ Build Tools、PowerShell | `./packaging/windows/build.ps1` |
| macOS 13+ | Xcode、Swift 5.9+、对应 Rust 目标 | `bash packaging/macos/build.sh x86_64` / `arm64` |
| Android arm64 | JDK 21、Gradle 9.5.0、Android SDK 36、NDK 28.2.13676358 | `bash .github/scripts/android-native.sh && bash .github/scripts/build-android.sh` |

## 相关文档

- [架构设计](docs/architecture.md) · [v1.1 消费级路线图](docs/roadmap-v1.1-v1.4.md) · [Docker 与多账号部署](packaging/docker/deploy.md) · [可选自托管 FCM 中继](tools/sc-push-relay/README.md)
- [更新日志](CHANGELOG.md) · [贡献指南](CONTRIBUTING.md) · [安全报告](SECURITY.md)

## 致谢与许可

受 [Jeric-X/SyncClipboard](https://github.com/Jeric-X/SyncClipboard) 和 [Jeric-X/syncclipboard-mobile](https://github.com/Jeric-X/syncclipboard-mobile) 启发，基于 [MIT 许可证](LICENSE) 开源。
