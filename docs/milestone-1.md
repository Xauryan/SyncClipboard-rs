# 文本同步与单 Blob 验收

## 启动两台设备

从仓库根目录构建。服务端默认只监听回环地址，始终使用 TLS 1.3。下面的命令为两台客户端分别签发一条单次邀请，有效期五分钟。配对接口每分钟最多接受 5 次尝试，IPv4 按地址计数，IPv6 按 /64 前缀计数。

```sh
cargo build --release --locked -p sc-server -p scd
SC_PAIR_CODES=2 target/release/sc-server
```

在客户端分别运行 `target/release/scd daemon`。无桌面的自动化测试使用 `target/release/scd daemon --mock`。同机启动两台客户端时，分别设置不同的 `SC_HOME`，每次执行 CLI 都沿用对应的目录。同一桌面会话只运行一个原生剪贴板监听器。

在另一个终端执行以下命令。用服务端输出的完整邀请替换引号里的内容，每台设备使用不同的邀请。妥善保管邀请和设备数据目录。

```sh
target/release/scd pair 'syncclip://pair?v=1&sid=…&pin=…&tok=…&ep=…'
target/release/scd status
target/release/scd push '你好，SyncClip 🌍'
target/release/scd pull
target/release/scd history
target/release/scd wake
target/release/scd stop
```

- `push` 成功时已写入本地待发队列。`status` 中的 `pending` 表示尚未收到回执的条数。`pull` 将已知的服务端 Head 原样输出到标准输出，不附加换行。长文本按需下载。`history` 展示最近 50 条去重记录，长文本只显示字节数。
- 本地复制在途时，远端变更仍写入历史。`LostHead` 表示本地复制未赢得在线裁决，`HistoryOnly` 表示离线补发。两者均保留刚复制的剪贴板内容。设备唤醒或切网后可用 `wake` 请求两秒探活。
- 默认服务端目录为当前工作目录下的 `syncclip-server`，可用 `SC_SERVER_DIR` 覆盖。客户端目录默认是用户主目录下的 `.syncclip`，Windows 使用 `%LOCALAPPDATA%\.syncclip`。Unix 上已有目录须归当前用户所有且权限为 `0700`。
- 监听通配地址（如 `SC_LISTEN=0.0.0.0:8765` 或 `SC_LISTEN=[::]:8765`）时，必须通过 `SC_ENDPOINT` 指定客户端可访问的地址，例如 `SC_ENDPOINT=host.local:8765`。已配对客户端也可在启动守护进程时用 `SC_ENDPOINT` 调整地址，原 SPKI 指纹仍生效。
- 每个实例使用一个明文空间，`sid` 是持久化的空间标识。文本超过 16 KiB 时走独立 HTTPS 单 Blob 通道，最大 4 MiB。命令行传参另受操作系统参数长度和 IPC 帧大小限制。过期游标返回 `SnapshotRequired`，完整快照恢复属于后续里程碑。
- Wayland 优先使用 `ext-data-control`，其次使用 `wlr-data-control`。若合成器均不支持，`status` 显示 `limited`，仍可使用 CLI。macOS 暂留原生适配入口。

## 本地复验

```sh
cargo fmt --all --check
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo build --workspace --all-features --target x86_64-pc-windows-gnu
cargo clippy --workspace --all-targets --all-features --target x86_64-pc-windows-gnu -- -D warnings
cargo tree -p scd
cargo tree -p sc-server
```

工作区测试包含真实 TLS/WSS 双客户端、HTTP/2 Blob、15 秒以上断网和双守护进程 IPC。原生测试会改写所连接的剪贴板，默认跳过。在独立 Xvfb 中可这样复验。

```sh
env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET xvfb-run -a cargo test -p scd --test native -- --ignored --nocapture
```

Wayland 复验在独立的无头 Sway 会话中执行 `cargo test -p scd --test native -- --ignored --nocapture`，将 `XDG_RUNTIME_DIR` 和 `WAYLAND_DISPLAY` 指向该会话。

## 2026-12-31 本机实测

Ubuntu x86_64，Rust 1.101.0，使用上面的 release 命令构建。两个独立的 `scd` 分别连接 Xvfb 和无头 Sway，均完成 TLS 配对与 WSS 追平。无复制操作时等待 12 秒，从各进程的 `/proc/<pid>/smaps_rollup` 读取 `Rss`。数据为单次测量，不含显示服务器和临时 CLI 进程。

| 进程 | release 文件字节数 | 已连接空载 RSS |
| --- | ---: | ---: |
| `sc-server`，两台客户端在线 | 5,947,584 | 8,036 KiB |
| `scd`，X11 | 6,534,208 | 8,084 KiB |
| `scd`，Wayland ext-data-control | 6,534,208 | 8,136 KiB |

两端交替发送 A、B、A 后再发送 70,400 字节 UTF-8 文本。两端均到达 `event_seq=4 head_rev=4 pending=0`，服务端共四条事件。另在两个独立显示会话分别通过原生双向测试，包含 252,000 字节大文本。Windows GNU 完成交叉编译、链接和 Clippy，未在 Windows 桌面运行。Sway 提供了优先协议，本次未单独验收仅支持 wlr-data-control 的合成器。
