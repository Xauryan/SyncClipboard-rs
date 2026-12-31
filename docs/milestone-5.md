# Milestone 5 · 加密空间、GNOME Wayland 桥接和发布验收

2026-12-31 在 Ubuntu 26.04.1 LTS x86_64 上验证，内核 7.0.0-56-generic，Intel Core i9-14900K，Rust 1.101.0。基线为 `9663f61`。延迟和 RSS 记录的是 `32f6cef` 的实测结果。下方 Release 体积和测试计数已按复审修复后的构建更新。构建、配对和恢复命令见 [README](../README.md)。

## 回环同步延迟

使用 [Python 夹具生成器](../tests/loopback.py)和 [Rust 回环程序](../crates/sc-client/examples/loopback.rs)。每组 10 次独立启动，每次使用新目录、新服务和两台客户端。连接建立后先传 1 次预热，再串行记录 10 次，合计每组 100 次。所有传输通过真实的 127.0.0.1 TCP、TLS 1.3、WSS 和 HTTPS。客户端和服务端在同一进程的单线程 Tokio 运行时内运行，文件与 CAS 使用本机 ext4，未开启内置服务的同机文件共享优化。

| 场景 | 样本数 | P50 / ms | P95 / ms | P99 / ms |
| --- | ---: | ---: | ---: | ---: |
| 普通空间 UTF-8 短文本 | 100 | 0.982 | 1.524 | 2.721 |
| 普通空间 3840 × 2160 PNG，1,768,279 字节 | 100 | 44.701 | 72.954 | 123.766 |
| 加密空间 UTF-8 短文本 | 100 | 0.928 | 1.283 | 1.566 |
| 加密空间 8 MiB 随机单文件 | 100 | 181.859 | 287.697 | 310.526 |

- 短文本和图片从发送方调用 Client 请求开始，至接收方发出剪贴板写入事件。每次校验文本或图片原始字节。PNG 是生成的 RGB 测试图，每张包含不同帧号，避免重复命中同一个对象。
- 文件从发送方提交本地文件路径开始，含读取、加密、分块上传、Head 推送、接收端请求导出、密文下载、解密和目标文件同步发布。生成源文件和发布后的逐字节比对在计时区间外。
- 分位数取有序样本的第 50、95、99 项。表中按原始时长四舍五入到 0.001 ms。[各组独立排序的样本](milestone-5-samples.csv)使用整微秒截尾，复算误差小于 1 微秒。
- 这组数据没有计入跨主机网络、系统剪贴板 API、桌面渲染或用户操作。两组短文本的微小差距可能来自运行波动，无法据此推断加密开销。

## 空载常驻内存

[测量脚本](../tests/idle.py)分别启动独立的 Release 版 sc-server 和使用模拟剪贴板的 scd（普通模式 `scd daemon --mock`，加密模式 `scd vault unlock --mock`）。配对后等待在线且空闲 3 秒，再每隔 250 ms 读取一次 Linux 的 `/proc/<pid>/status`，取 20 个 VmRSS 样本的中位数。历史为空，只有一条在线客户端会话。未启动 GTK、桌面集成或 worker，也没有计入 Argon2id 解锁瞬时峰值。

| 模式 | scd / KiB | sc-server / KiB |
| --- | ---: | ---: |
| 普通 | 9,832 | 8,404 |
| 加密 | 9,788 | 8,396 |

```sh
cargo build --release --locked -p scd -p sc-server -p sc-worker -p sc-ui-linux
python3 tests/idle.py
mkdir -p target/bench-tmp
TMPDIR="$PWD/target/bench-tmp" python3 tests/loopback.py
```

## Release 体积

按本机文件长度计，桌面二进制不含系统动态库。Windows 使用 GNU 工具链交叉构建，标签工作流中的 Windows 原生构建默认使用 MSVC。Android SO 为打包前的 Rust 产物。

| 目标 | 文件 | 字节 |
| --- | --- | ---: |
| Linux x86_64 | scd | 9,445,568 |
| Linux x86_64 | sc-server | 6,662,592 |
| Linux x86_64 | sc-worker | 2,578,336 |
| Linux x86_64 | sc-ui-linux | 804,728 |
| Linux x86_64 | libsc_ffi_android.so | 7,665,288 |
| Linux x86_64 | libsc_ffi_ui.so | 898,896 |
| Linux x86_64 | libsc_ffi_ui.a | 37,643,626 |
| Windows GNU x86_64 | scd.exe | 6,786,048 |
| Windows GNU x86_64 | sc-server.exe | 5,929,472 |
| Windows GNU x86_64 | sc-worker.exe | 2,215,936 |
| Windows GNU x86_64 | sc-ui-win.exe | 650,752 |
| Windows GNU x86_64 | sc_ffi_ui.dll | 1,677,824 |
| Android arm64-v8a | libsc_ffi_android.so | 6,745,048 |
| Android arm64-v8a | app-release-unsigned.apk | 8,884,345 |

APK 约 8.47 MiB，比 [Milestone 4](milestone-4.md) 增加 187,424 字节。Linux scd 增加 649,856 字节。macOS 没有本机产物，不报告估算值。

## 加密空间的约束

- **空间和身份**。每个加密服务目录只承载一个 `space_mode=1` 空间。禁止从已有普通空间切换。首台设备在客户端生成管理签名密钥和独立恢复种子。新设备通过可信渠道取得管理员 Ed25519 公钥，设备指纹绑定 Ed25519 和 X25519 公钥。管理员核对并批准后才允许同步。配对 Token、设备私钥和恢复种子均由本机 LocalVaultKey 密封。CLI 通过标准输入和随机盐使用 Argon2id 派生本机密钥，[VaultKeyStore](../crates/sc-core/src/vault.rs) 是系统密钥库适配边界。
- **成员变更**。管理端通过 HTTPS 提交签名的 EpochTransition，包含空间 ID、预期的 u32 Epoch、成员修订、前一记录摘要、吊销目标和有序收件人列表。签名前拒绝重复设备、缺少管理员或管理员未启用的成员表。每个新 Epoch 随机生成 32 字节 SRK，使用 [RFC 9180 HPKE](https://www.rfc-editor.org/rfc/rfc9180.html) 的 X25519、HKDF-SHA256、ChaCha20-Poly1305 套件为剩余设备和恢复公钥分别封装。[服务端事务](../apps/sc-server/src/epochs.rs)核对管理员身份、签名、链头、成员修订及完整收件人集合，提交后断开被吊销设备的 WSS。新成员的历史授权单独签名，绑定已提交的各代记录。客户端保留本机密封的历史 SRK。
- **恢复与吊销**。Bech32m 恢复码可解开各代的恢复密钥盒。恢复密钥与取得服务访问权限是两个步骤，仍需有效邀请和设备授权。当前只有创建者可管理成员，恢复码无法重建管理员身份。吊销不能清除设备已有的明文、旧密钥或用户另行保存的恢复码。
- **剪贴板与附件**。每条记录和每个附件各有独立的随机 32 字节 DEK，包装密钥取自 HKDF-SHA256 的 `dek-wrap` 域。内联数据在加密前不经 zstd 压缩，仍可读取旧版压缩记录。记录使用 XChaCha20-Poly1305，关联数据绑定空间、操作 ID、Epoch、信封版本和可选的密文引用。附件在进入 CAS 前使用[流式加密](../crates/sc-core/src/vault/stream.rs)，每个 64 KiB 分块认证空间、随机对象 ID、创建时的 Epoch、块序号和结束标记。整块对齐时追加带标签的空尾块。每个流使用一个 64 KiB 原地密码缓冲区和 16 字节标签，CAS 与网络各自保留传输缓冲区。密文 BLAKE3 用于存储寻址及续传完整性检查。服务端看不到明文摘要。
- **本地存储**。每个客户端使用独立的 `e2ee_<space_id>.db` 和 `client/cas/<space_id>/`。历史与待发队列只保存本机密封的加密信封。标题、标签、文件名和预览来源都在信封内。未创建持久 FTS 表。解锁后按查询需要缓存小写搜索文本，最多 512 条且不超过 2 MiB，超限淘汰并通过游标继续扫描。Linux scd 进入 main 即设置 `PR_SET_DUMPABLE=0`。禁止进入会写明文临时文件的转换与缩略图流程。
- **可见边界**。服务端仍可看到设备公钥、操作与对象标识、时间、密文长度和同步修订。数据库原始字节检查只覆盖应用管理的存储。用户显式导出、终端输出、系统剪贴板及其他程序保存的副本不受此检查保护。当前没有交付各操作系统的原生密钥库适配或独立密码学审计。

## 本机验收

| 项目 | 结果 |
| --- | --- |
| 工作区 | `cargo fmt --all --check` 和 `cargo test --workspace --all-features --locked` 通过，96 项通过、0 失败。另 2 项默认忽略的测试已在隔离桌面中通过 |
| [加密空间全链路](../crates/sc-client/src/transport/tests/encrypted.rs) | A、B、C 真实 TLS/WSS 同步中文、超过内联限额的文本和超过 4 MiB 的文件。C 离线时两次并发轮换只有一次提交，另一次返回 409。缺少 C 的收件人列表被拒且吊销回滚。B 在两秒时限内断线，旧 Token 无法重新连接，取得新信封也无法解密。C 重连后读到两个 Epoch 的内容 |
| 原始存储检查 | 服务运行时递归扫描服务端和 4 个客户端目录，包含 DB、WAL、SHM、CAS 和密封配置。指定的正文、标题及标签均为 0 次命中。客户端没有普通 client.db 或持久 FTS 表 |
| 恢复与负例 | 错误本机密钥、错误恢复码、签名篡改、操作 ID 替换、密文改写、分块重排、截断、旧 Epoch 的 WSS 追加和 HTTPS 上传均拒绝。普通 AppendClip、明文对象和目录、桥接 Token 签发与快捷指令接口均返回 403。第四台设备先通过恢复码解密，再独立获批并恢复压缩日志后的快照 |
| 检索 | 513 条中文记录关闭再解锁，目标位于下一页，搜索命中且内存索引符合上限 |
| Linux 桌面 | Xvfb 和无头 Sway 的原生剪贴板、Wayland HTML 与 worker 回收通过。[GNOME 扩展](../platform/gnome-extension/extension.js) 73 行，Node 语法检查通过。独立 dbus-daemon 上的模拟服务验证服务缺失、双向读写、回声识别及临时方法错误。模拟扩展卸载、暂停期间丢弃写入和重新注册后恢复收发，连续 30 次通过。另在 GJS 1.88.0 中替换 Shell 基类、选择区和 St 剪贴板，实测扩展的 Gio 接口、信号和调用方过滤 |
| 构建隔离 | Linux 工作区、GTK4、Windows GNU 默认成员 Clippy 使用 `-D warnings` 全通过。Windows Debug 和 Release 链接通过。依赖检查、Linux 内置服务重启、C ABI、JVM `-Xcheck:jni` 通过。ldd 检查 scd 和 sc-server 仅有系统运行库。Cargo.lock 中无 OpenSSL、OpenMLS 或 SQLCipher |
| Android | JDK 21、SDK 36、NDK 28.2.13676358、Gradle 9.5.0。两项 Kotlin 单测和 quick-entry 零 Compose 检查强制重跑通过。arm64 Release APK 重编、JNI 导出符号和 ELF/APK 16 KiB 对齐检查通过 |
| 打包 | actionlint、desktop-file-validate、临时安装路径下的用户单元校验及 macOS 脚本语法检查通过。Docker 多阶段静态构建成功，运行用户 65532，使用同一临时数据卷连续两次启动加密服务并正常退出。本机生成 Linux 归档、Windows GNU ZIP、未签名 APK 和 SHA256SUMS，复核相符 |

未在 GNOME Shell 45–49 的真实桌面、Windows、macOS、Android 真机或 iOS 快捷指令上运行本次版本。未触发远端 CI、推送标签或发布 Release。Windows GNU 归档由 Linux 本机打包，Windows PowerShell 和 macOS AppKit 打包留给对应的原生运行环境。Android 的密钥解锁界面尚未接入，普通空间仍沿用原生 Android 流程。

## 复验命令

以下命令假定 GTK4 开发文件、MinGW GNU 交叉工具链、Node 和 dbus-daemon 已就绪。Android 命令见 [README](../README.md)。

```sh
cargo fmt --all --check
bash .github/scripts/check-dependencies.sh
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy -p sc-ui-linux --all-targets --locked -- -D warnings
cargo clippy --target x86_64-pc-windows-gnu --all-targets --all-features --locked -- -D warnings
cargo build --release --target x86_64-pc-windows-gnu --all-features --locked
cargo test --workspace --all-features --locked
cargo build --release --locked -p scd -p sc-server -p sc-ui-linux -p sc-worker -p sc-ffi-ui -p sc-ffi-android
bash tests/builtin.sh target/release
bash tests/ffi-ui.sh target/release
bash tests/ffi-android.sh target/release
ldd target/release/scd target/release/sc-server
node --input-type=module --check < platform/gnome-extension/extension.js
test "$(wc -l < platform/gnome-extension/extension.js)" -lt 120
```
