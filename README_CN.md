<div align="center">

<h1>SyncClipboard-rs</h1>

<p><strong>Linux、Windows、macOS 与 Android 的自托管剪贴板同步工具</strong></p>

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

**SyncClipboard-rs** 通过自建服务同步剪贴板历史、图片和文件。桌面客户端使用 Rust 和各平台的原生历史面板。Android 提供独立应用，iOS 可在明文空间使用快捷指令。

**SyncClip vNext** 协议通过 WSS 传递事件，通过 HTTPS 传输内容。它与原版 .NET SyncClipboard、SignalR 和 WebDAV 服务端不兼容。

## 快速上手

### 1. 安装发行包

从同一份 [GitHub Release](https://github.com/Xauryan/SyncClipboard-rs/releases) 下载设备对应的安装包和 `SHA256SUMS`。标签发布流程会生成五个包。

| 平台 | 发布文件 |
| --- | --- |
| Linux x86_64 | `syncclipboard-linux-x86_64.tar.gz` |
| Windows x86_64 | `syncclipboard-windows-x86_64.zip` |
| macOS 13+ (Intel) | `syncclipboard-macos-x86_64.zip` |
| macOS 13+ (Apple Silicon) | `syncclipboard-macos-arm64.zip` |
| Android 9+ (arm64-v8a) | `syncclipboard-android-arm64.apk` |

在 Linux 下载目录运行 `sha256sum --ignore-missing -c SHA256SUMS`，确认所下载的文件显示 `OK`。在 macOS 或 Windows 上，分别用 `shasum -a 256 <file>` 或 `Get-FileHash <file> -Algorithm SHA256` 计算摘要，与对应行核对。

解压后将桌面程序保留在同一目录。下面的 Bash 示例假定每个终端的 `PATH` 都包含该目录。macOS 用户将 `SyncClipboard.app` 移到“应用程序”后，可用 `export PATH="/Applications/SyncClipboard.app/Contents/Helpers:$PATH"` 使用 CLI。首次打开应用和 Android 验签步骤见下方平台说明。

### 2. 每个桌面配置目录启动一个守护进程

**终端 1 · 连接已有服务端**　启动守护进程并保持运行。如果 macOS 应用或系统服务已将它启动，直接使用终端 2。

```sh
scd daemon
```

**终端 1 · 本机托管服务端**　首次在本机试用时，用下面的命令替换上一条。该命令本身就会运行守护进程，并监督同一程序目录中的 `sc-server` 子进程。请妥善保管终端输出的邀请链接。

```sh
scd daemon --builtin-server
```

内置服务默认监听 `127.0.0.1:8765`。每次服务端启动都签发 `SC_PAIR_CODES` 个一次性 `syncclip://pair?...` 邀请链接，默认 **1 个**，每个有效期 **5 分钟**。托管服务的桌面首次配对也需要一个邀请。不要重复启动 `scd daemon`，每个 `SC_HOME` 只运行一个守护进程。两个终端须使用同一配置目录，Unix 默认为 `~/.syncclip`，Windows 默认为 `%LOCALAPPDATA%\.syncclip`。

### 3. 在终端 2 配对

在首次接入明文空间的客户端运行下列命令，按提示粘贴一条完整邀请链接。输入时不会回显。其他每台设备各用一条不同的邀请。Android 用户直接将链接粘贴到应用的配对界面。

```bash
(
  set -e
  read -r -s -p 'Invite URI > ' INVITE
  printf '\n'
  scd pair "$INVITE"
  scd status
)
```

配对信息在重启后保留。建立连接期间，第一次查看状态可能短暂显示 `offline`。读取刚发送的文件或目录前，请等到状态为 `online` 且 `pending=0`。用 `scd stop` 停止守护进程时，其托管的服务端也会退出。

### 4. 试用文本、单文件和目录同步

在明文空间的终端 2 一次性执行整段命令。它会更新当前剪贴板条目，在新的临时目录中生成样例文件，并逐一比对下载结果。测试期间避免复制其他内容。两个 `cmp` 命令在比对成功时都没有输出。

```bash
(
  set -e
  wait_for_sync() {
    for attempt in {1..100}; do
      if scd status | grep -q '^online .* pending=0 '; then return 0; fi
      sleep 0.1
    done
    scd status >&2
    return 1
  }

  wait_for_sync
  scd push 'Hello from SyncClipboard-rs'
  wait_for_sync
  scd pull
  printf '\n'
  scd search Hello

  demo=$(mktemp -d)
  cd "$demo"
  mkdir -p ./project
  printf 'SyncClipboard-rs\n' > ./project/report.txt
  scd push-file ./project/report.txt
  wait_for_sync
  mkdir -p ./downloads
  scd pull-file ./downloads
  cmp ./project/report.txt ./downloads/report.txt

  scd push-dir ./project
  wait_for_sync
  scd pull-dir ./restored
  cmp ./project/report.txt ./restored/report.txt
)
```

### 5. 接入局域网中的多台设备

用 `SC_LISTEN` 指定监听地址，用 `SC_ENDPOINT` 指定设备可访问的 `host:port`，不加协议前缀，用 `SC_PAIR_CODES` 指定待配对的客户端数量。请将 `192.168.1.20` 换成服务端的局域网地址。以下启动方式任选一种。若前面的本机试用占用了该端口，请先将它停止。已配对的客户端如果改连另一台服务端，请在启动前为两个终端指定同一个新配置目录，例如 `export SC_HOME="$HOME/.syncclip-lan"`。

**桌面主机内置服务**

```sh
SC_LISTEN=0.0.0.0:8765 SC_ENDPOINT=192.168.1.20:8765 SC_PAIR_CODES=2 scd daemon --builtin-server
```

**独立终端或另一台主机上的服务端**

```sh
SC_SERVER_DIR=./sc-data SC_LISTEN=0.0.0.0:8765 SC_ENDPOINT=192.168.1.20:8765 SC_PAIR_CODES=2 sc-server
```

**在仓库根目录构建并启动 Docker 容器**

```sh
docker build -f packaging/docker/Dockerfile -t syncclipboard-server .
docker run --rm -p 8765:8765 -e SC_LISTEN=0.0.0.0:8765 \
  -e SC_ENDPOINT=192.168.1.20:8765 -e SC_PAIR_CODES=2 \
  -v syncclip-data:/data syncclipboard-server
```

镜像以 `65532:65532` 身份运行。如果改用宿主机目录绑定挂载到 `/data`，该目录的权限须为 `0700`，容器内看到的所有者须为 UID `65532`。连接独立服务或 Docker 服务的桌面设备按第 2、3 步操作。

## 平台能力

下表按当前客户端已经接入的功能列示。破折号表示该客户端暂未提供此功能。系统剪贴板能写入的格式与服务端能存储的格式可能不同。

| 能力 | Linux | Windows | macOS | Android | iOS 快捷指令 |
| --- | --- | --- | --- | --- | --- |
| 文本和图片 | X11 / Wayland¹ | 文本、PNG、JPEG² | NSPasteboard | 分享 / 快捷入口 | 上传 / 读取 |
| 单文件 | CLI | CLI | CLI | 分享 / 导出 | 仅读取 |
| 分层目录（`TreeManifest`） | 明文 CLI | 明文 CLI | 明文 CLI | — | — |
| 自动监听剪贴板 | X11 / Wayland¹ | Win32 | 自适应采样 | Root 或 Shizuku，文本 | — |
| 历史面板 | GTK4 | Win32 + Direct2D | Swift + AppKit | Compose Material 3 | — |
| 内置服务 | 支持 | 支持 | 支持 | — | — |
| 端到端加密（`vault`） | CLI | CLI | CLI | — | — |

### ¹ Linux 与 GNOME Wayland

运行 `sc-ui-linux` 打开历史面板，X11 还支持 `Ctrl+Alt+V`。Wayland 依次尝试 `ext-data-control-v1` 和 `zwlr-data-control-v1`。两者都不可用时，可安装 GNOME Shell 45–49 扩展，通过 D-Bus **仅桥接纯文本**。守护进程可先冷启动，扩展就绪后会自动接入。桥接在锁屏时暂停，解锁后恢复，期间跳过的写入不会重放。

在源码目录或解压后的 Linux 归档目录安装扩展。注销并重新登录后，再运行 `gnome-extensions enable gnome-bridge@syncclipboard.org`。

```sh
dest="$HOME/.local/share/gnome-shell/extensions/gnome-bridge@syncclipboard.org"
mkdir -p "$dest"
cp platform/gnome-extension/extension.js platform/gnome-extension/metadata.json "$dest/"
```

可选的 [systemd 用户服务](packaging/linux/syncclipd.service) 使用 `~/.local/bin/scd`。[桌面启动项](packaging/linux/syncclipboard.desktop) 会启动 `sc-ui-linux`，该程序需要在 `PATH` 中。

### ² Windows 剪贴板

用 `Ctrl+Alt+V` 或 `sc-ui-win.exe` 打开历史面板。PNG 零转码直通。明文空间收到远端 JPEG 后，`sc-worker` 会自动转成 PNG 再写入。加密空间跳过这项转换。Windows 暂不支持 GIF、WebP 或 HTML 格式写回，富文本条目仍可使用其中的纯文本。

自动粘贴需要用户在本机显式激活条目、剪贴板写入成功且能确认目标窗口。转换或写入失败时会停止粘贴，避免静默误粘贴旧剪贴板内容。单纯的远端更新不会触发 `Ctrl+V`。

### macOS 13+

两份归档都使用 `MACOSX_DEPLOYMENT_TARGET=13.0` 和 ad-hoc 签名，未经 Apple 公证。若 Gatekeeper 阻止首次启动，请先核验下载文件和来源。确认可信后，在**系统设置 → 隐私与安全 → 安全性**中找到 SyncClipboard，选择“**仍要打开**”并按提示确认。[Apple 操作说明](https://support.apple.com/zh-cn/guide/mac-help/mh40616/mac)介绍了如何为单个应用设置例外。

菜单栏应用注册全局热键 `Ctrl+Option+V` 来打开历史面板。它会先检查现有守护进程，按需拉起 `Contents/Helpers/scd`，退出时只清理自己启动的进程。CI 在 Intel 上原生构建 x86_64 并交叉构建 arm64。Mach-O 架构、最低系统版本和签名检查无法覆盖 Apple Silicon 真机上的运行行为。

### Android

Release 流程生成已签名、可直接安装的 `syncclipboard-android-arm64.apk`。本地或 PR 在没有签名凭据时会生成 `app-release-unsigned.apk`，安装前需自行签名。使用 Android Build Tools 验签后，请将签名证书的 SHA-256 摘要与下方官方指纹核对，忽略大小写和冒号分隔符。

```sh
"$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --verbose --print-certs syncclipboard-android-arm64.apk
```

`7D:D2:25:12:8B:ED:07:4E:4C:84:F7:2D:65:D1:B9:96:B3:FF:61:28:A2:9B:C1:BD:9E:76:0C:C3:56:B5:A3:BB`

标准后端仅提供快捷设置磁贴、桌面小组件、系统分享和选中文本等手动入口。后台自动监听文本需要启动前台服务，并授权 Root 或 Shizuku。Rust 核心已支持目录和端到端加密，Android 桥接和界面尚未接入这两项能力。

### 明文空间的 iOS 快捷指令

签发令牌的桌面设备和 iPhone 都需要信任 HTTPS 证书，且证书须匹配访问的主机名。默认自签名证书只覆盖 `localhost`，仅信任它仍无法匹配局域网 IP。手机访问时请使用受信任且匹配主机名的证书，或在桥接服务前配置使用此类证书的 HTTPS 反向代理。原生客户端继续使用已固定公钥指纹的服务端地址。

在已配对的 Unix 桌面上，将 `BASE_URL` 替换成自己的可信服务地址。下列 Bash 示例从明文配置的设备文件读取第 5 个字段作为设备令牌，仅用于调用 `POST /v1/devices/bridge-token`。

```bash
BASE_URL=https://clip.example.org
bridge_json=$(
  set -eu
  read -r endpoint space device pin device_token < "${SC_HOME:-$HOME/.syncclip}/device"
  printf 'Authorization: Bearer %s\n' "$device_token" |
    curl -fsS -X POST -H @- "$BASE_URL/v1/devices/bridge-token"
)
```

`$bridge_json` 中的私密 JSON 响应包含 `token` 和 `device_id`。只把返回的桥接 `token` 传给快捷指令，在“**获取 URL 内容**”中设置 `Authorization: Bearer <bridge-token>`。保留 `device_id`，以便日后用桌面设备令牌调用 `POST /v1/devices/{device_id}/revoke` 撤销授权。

- **上传**使用 `POST /bridge/v1/clipboard`。直接发送不超过 4 MiB 的原始请求体，`Content-Type` 使用 `text/plain`（UTF-8）、`image/png`、`image/jpeg`、`image/gif` 或 `image/webp`。暂不支持上传任意文件。
- **读取**当前文本、图片或单文件的原始内容使用 `GET /bridge/v1/current?format=raw`。`GET /bridge/v1/current` 返回 JSON，其中包含内联文本或相对路径 `attachment_url`。下载附件时使用同一桥接令牌。

## 桌面端加密空间

用新数据目录启动 `sc-server --encrypted`，已有明文空间无法原地转换。两台局域网客户端可使用下面的配置，请替换示例地址。如果已有明文服务在运行，使用不同的端口。

```sh
SC_SERVER_DIR=./private-space SC_LISTEN=0.0.0.0:8766 SC_ENDPOINT=192.168.1.20:8766 \
  SC_PAIR_CODES=2 sc-server --encrypted
```

在每个客户端终端执行 `export SC_HOME="$HOME/.syncclip-private"`。两台设备分别使用不同的邀请（`INVITE_A` 和 `INVITE_B`）。示例使用 Linux 的 `systemd-ask-password`。其他桌面平台可用密码管理器通过标准输入传入本机口令。

**设备 A** 创建空间。请离线备份恢复码，并通过可信渠道将 A 输出的 `signing=` 公钥交给 B。

```sh
systemd-ask-password 'Local passphrase' | scd vault create "$INVITE_A"
systemd-ask-password 'Local passphrase' | scd vault recovery
```

**设备 B** 将收到的公钥作为 `A_SIGNING` 加入，并把输出的 `device=` 标识交给 A 核对。

```sh
systemd-ask-password 'Local passphrase' | scd vault join "$INVITE_B" "$A_SIGNING"
```

**设备 A** 核对标识后批准 B 加入。

```sh
systemd-ask-password 'Local passphrase' | scd vault admit "$B_DEVICE"
```

**各桌面设备**解锁配置后即启动守护进程。请用相同 `SC_HOME` 的另一终端执行 CLI 命令。

```sh
systemd-ask-password 'Local passphrase' | scd vault unlock
```

撤销 B 时，A 可执行 `systemd-ask-password 'Local passphrase' | scd vault revoke "$B_DEVICE"`。该操作为后续内容轮换空间密钥。被撤销设备已经取得的数据和密钥仍保留在该设备上。

客户端使用 Ed25519 签名和 HPKE 轮换并分发空间密钥。客户端对本地历史和待发记录进行密封，使用 XChaCha20-Poly1305 以 64 KiB 分块加密附件，并在内存中检索加密历史。服务端仍能看到设备公钥、时间戳和密文长度等元数据。系统剪贴板、终端输出和导出文件可能包含明文。加密空间暂不支持目录同步、快捷指令桥接、历史编辑和依赖 worker 的预览。详见[加密设计与限制](docs/milestone-5.md)。

## 系统架构

```mermaid
flowchart LR
    UI["GTK4 / Win32 / AppKit"] <-->|IPC| D["scd"]
    D <-->|jobs| W["sc-worker"]
    D -.->|"--builtin-server"| S["sc-server"]
    D <-->|WSS + HTTPS| S
    A["Android"] <-->|JNI| R["sc-ffi-android"]
    R <-->|WSS + HTTPS| S
    I["iOS Shortcuts"] <-->|HTTPS| S
```

- **桌面进程**　`scd` 负责同步和剪贴板集成，不包含历史面板或图像编解码库。macOS 版链接系统 AppKit 来使用 `NSPasteboard` 和 `NSWorkspace`。原生面板共用 `sc-ui-core`。Swift 通过 `sc-ffi-ui` 接入，该桥接库不包含数据库或 HTTP 客户端。
- **历史记录**　`sc-core` 协调本地变更和远端事件，`sc-client` 负责重连和追平服务端进度。明文空间使用 SQLite FTS5 检索。桌面面板通过 `sc-ipc` 使用 Unix 域套接字或 Windows 命名管道与守护进程通信。CI 检查[各 crate 的依赖边界](.github/scripts/check-dependencies.sh)。
- **媒体处理**　`sc-worker` 按需启动，负责图像转码、缩略图和 HTML 清洗。解码前会检查像素尺寸和内存需求。Linux 用 `RLIMIT_AS` 对地址空间设置 256 MiB 硬限，Windows 用 Job Object 对进程内存设置 256 MiB 硬限。macOS 依赖解码前的像素和内存准入检查，未设置对应的操作系统硬限。
- **Android**　Compose 只用于 `ui-main`，原生快捷入口位于 `quick-entry`。分享入口从 `ParcelFileDescriptor` 分离出原始文件描述符（Raw FD），由 Rust 流式写入内容寻址存储，避免将整个文件载入 Java 或 JNI 堆。
- **同步**　配对时根据邀请链接中的 SPKI SHA-256 摘要固定 TLS 1.3 服务端公钥。CBOR 事件通过 WSS 传输。HTTPS 负责 BLAKE3 内容寻址对象、大文件的 2 MiB 分块上传和 HTTP Range 续传。内置服务使用独立存储，在 Unix 上可通过 reflink 或硬链接复用已校验的本地对象，无法复用时回退到复制。
- **目录**　`TreeManifest` 为每层目录保存一份清单。客户端分页探测对象是否存在，每页最多 4,096 个 ID，跳过已知子树并上传缺失对象。一次 `POST /v1/trees/{root}/plan` 请求返回包含清单和叶块 ID 的闭包计划。缺失的叶块内容随后单独下载。

## 实测数据

### 回环延迟

[里程碑 5](docs/milestone-5.md) 在提交 `32f6cef` 上采样，环境为 Ubuntu 26.04.1 x86_64、Intel Core i9-14900K、Rust 1.101.0 Release 构建和本地 ext4。两台客户端和服务端位于同一进程，共用单线程 Tokio 运行时，经 `127.0.0.1` 进行真实 TCP、TLS 1.3、WSS 和 HTTPS 回环通信。测试关闭同机 CAS 共享。每组独立启动 10 次，每次预热 1 次后计时 10 次，共 100 个样本。

| 场景 | P50 | P95 | P99 |
| --- | ---: | ---: | ---: |
| 明文短文本 | 0.982 ms | 1.524 ms | 2.721 ms |
| 加密短文本 | 0.928 ms | 1.283 ms | 1.566 ms |
| 明文 3840 × 2160 PNG（1,768,279 字节） | 44.701 ms | 72.954 ms | 123.766 ms |
| 加密 8 MiB 文件 | 181.859 ms | 287.697 ms | 310.526 ms |

短文本和 PNG 计时截止于接收端发出写入事件，不含系统剪贴板写入。文件计时包含加密、传输、解密和导出。结果不含跨主机网络延迟和界面渲染。两组短文本中位数的微小差异不足以推断加密开销。可查阅[排序后的样本](docs/milestone-5-samples.csv)。

### Linux 已连接空载 RSS

同一提交下运行 `scd daemon --mock` 或 `scd vault unlock --mock`，历史为空，独立服务端只有一个在线客户端。空闲 3 秒后，[测量脚本](tests/idle.py)每 250 毫秒采集一次 `VmRSS`，取 20 次中位数。未计入桌面集成、历史面板、worker 和解锁瞬时峰值。

| 进程 | 明文 | 加密 |
| --- | ---: | ---: |
| `scd` | **9.60 MiB** | **9.56 MiB** |
| `sc-server` | 8.21 MiB | 8.20 MiB |

### 历史构建体积

下表是里程碑 5 复审修复后记录的本地文件体积。桌面文件不含系统动态库。Windows 样本由 Linux 使用 MinGW GNU 交叉构建，正式 Windows Release 使用 MSVC。Android 样本未签名。签名 APK 和归档的实际体积随构建而变化。

| 平台 | 文件 | 体积 |
| --- | --- | ---: |
| Linux x86_64 | `scd` / `sc-server` / `sc-worker` | 9.01 / 6.35 / 2.46 MiB |
| Linux x86_64 | `sc-ui-linux` | 786 KiB |
| Windows x86_64 | `scd.exe` / `sc-server.exe` / `sc-worker.exe` | 6.47 / 5.65 / 2.11 MiB |
| Windows x86_64 | `sc-ui-win.exe` | 635.5 KiB |
| Android arm64 | `app-release-unsigned.apk` | 8.47 MiB |

## 从源码构建

使用稳定版 Rust 和仓库中的 `Cargo.lock`，在仓库根目录执行命令。

| 平台 | 构建依赖 | 构建命令 |
| --- | --- | --- |
| Linux x86_64 | C 编译器、`pkg-config`、GTK 4.8+ 开发文件（Ubuntu 的 `libgtk-4-dev`） | `cargo build --release --locked -p scd -p sc-worker -p sc-server -p sc-ui-linux` |
| Windows x86_64 | Rust MSVC、Visual Studio C++ Build Tools、PowerShell | `./packaging/windows/build.ps1` |
| macOS 13+ | Xcode、Swift 5.9+、所选架构的 Rust 目标 | `bash packaging/macos/build.sh` |

macOS 脚本默认使用 `uname -m`。要在 `target/` 下生成两份归档，可运行 CI 和正式发布共用的打包入口。

```sh
rustup target add x86_64-apple-darwin aarch64-apple-darwin
bash packaging/macos/build.sh x86_64
bash packaging/macos/build.sh arm64
```

**Android arm64** 在 Linux x86_64 上构建，需要 JDK 21、Gradle 9.5.0，且 `ANDROID_HOME` 指向安装了平台 36、Build Tools 36.0.0 和 NDK 28.2.13676358 的 SDK。构建未签名包时无需设置签名变量。

```sh
rustup target add aarch64-linux-android
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
bash .github/scripts/android-native.sh
bash .github/scripts/build-android.sh
bash .github/scripts/check-android.sh platform/android/app/build/outputs/apk/release/app-release-unsigned.apk
```

本地签名构建通过环境变量提供 `ANDROID_KEYSTORE_PATH`、`ANDROID_KEYSTORE_PASSWORD`、`ANDROID_KEY_ALIAS` 和 `ANDROID_KEY_PASSWORD`。执行相同的构建命令。校验同目录中的 `app-release.apk` 时，请设置 `REQUIRE_SIGNED=1`。签名材料请保存在仓库之外。

## 相关文档

- [架构设计](docs/architecture.md) · [贡献指南](CONTRIBUTING.md) · [更新日志](CHANGELOG.md) · [安全问题报告](SECURITY.md)
- [核心同步](docs/milestone-1.md) · [媒体与传输](docs/milestone-2.md) · [历史与面板](docs/milestone-3.md) · [目录与 Android](docs/milestone-4.md) · [加密与实测](docs/milestone-5.md)

## 致谢与许可

本项目受 [Jeric-X/SyncClipboard](https://github.com/Jeric-X/SyncClipboard) 和 [Jeric-X/syncclipboard-mobile](https://github.com/Jeric-X/syncclipboard-mobile) 启发，采用 [MIT 许可证](LICENSE)。
