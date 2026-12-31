# Milestone 4 · 目录同步、桌面集成与 Android

## 目录收发

在已配对的两台设备上，发送端运行 `scd push-dir ./project`，接收端在同步到对应 Head 后运行 `scd pull-dir ./received`。后者将根目录的内容写入目标目录。命令成功入队后可用 `scd status` 检查 `pending` 和 `event_seq`。同名文件或目录已存在时会报错。中途遇到权限问题或磁盘写满时，已经写出的条目会留在目标目录。

- [扫描器](../crates/sc-core/src/tree.rs)按 UTF-8 字节序排列同级名字，每层独立生成清单，空目录也有内容 ID。普通文件在同一个打开的句柄上检查读取前后的元数据。扫描跳过全部符号链接和特殊文件，CLI 报告跳过的路径。文件大小不超过 4 MiB 时直接保存，超过时按 2 MiB 分块。目录内的分块清单 ID 是清单原始字节的 BLAKE3，单文件续传继续使用完整文件字节的 ID。
- [上传](../crates/sc-client/src/transport/tree.rs)从叶到根收集唯一对象。HTTPS 数据面用 `POST /v1/blobs/have` 携带按角色分组的 HaveBlobs，普通文件、分块清单和目录清单分别探测。4096 个完整 ID 加 CBOR 封装超过 128 KiB，数据面每页限 144 KiB，原 WSS 控制帧上限保持不变。超过 4096 个对象时，先探测目录，跳过已封口子树，再并发探测其余对象。这一到两轮只计算存在性探测，上传内容和封口另计。
- [服务端](../apps/sc-server/src/trees.rs)分别通过 `PUT /v1/blobs/{id}`、`PUT /v1/trees/{id}/chunks` 和 `PUT /v1/trees/{id}` 接收叶块、分块清单和目录清单。封口在数据库锁外核对摘要和叶块长度，短事务取得上传租约后在锁外写入并同步 CAS。最后一个事务重新核对权限、子节点状态和角色，记录展开大小与去重后的边。普通文件恰好包含清单字节时，只有验证完整的清单才可以补边。已封口清单的边保持不变。
- 服务端按空间记录已封口对象和清单的归属。只有明文空间可使用目录 API。相同内容可以共享物理存储，每个空间须独立完成上传和封口。升级旧库时，单个明文空间保留已有的封口对象。若旧库有多个空间，仅按各自历史记录和引用边恢复可达对象的归属。
- `POST /v1/trees/{root}/plan` 接收已知完整子树和已知对象，单次返回其余目录清单、分块清单和去重的叶块 ID。请求和响应都是整型键的定长 CBOR，分别上限 8 MiB 和 48 MiB。文件内容另走可续传的 Blob GET。服务端锁外展开的时限为 30 秒，超时返回 HTTP 408。服务端把命中的根续租 30 分钟，沿用原有递归标记和事务外删除。
- 服务端和客户端独立计算展开大小。同一子树被引用两次就计两次，限制为 10 GiB、100,000 个条目、64 层。客户端在创建目标目录前重新核验。Unix 支持祖先路径经过符号链接，例如 macOS 的 `/var` 和 `/tmp`。选定的根目录本身和树内子项均禁止跟随链接，使用目录描述符、`openat`、`O_NOFOLLOW` 和独占创建逐段处理。Windows 使用规范化的长路径并拒绝重解析点。
- [物化器](../crates/sc-core/src/tree/materialize.rs)在 Windows 和 Android 上将非法字符替换成下划线，去除末尾空格和点，给设备保留名加前缀。Windows、Android 和 macOS 使用 NFC 和大小写折叠检查同目录碰撞，按原名排序保留首项。后续项使用 `<stem>__sc_<4hex>.<ext>`，避开目录内已有名字。Linux 保留原始大小写和规范等价的不同文件名。

## 内置服务与桌面

`scd daemon --builtin-server` 启动同目录的 `sc-server`。默认只监听 `127.0.0.1:8765`。在本地终端用输出的一次性邀请运行 `scd pair '<邀请链接>'`。沿用 `SC_LISTEN`、`SC_ENDPOINT` 和 TLS 配对机制。独立部署直接启动 `sc-server`。守护进程只在开启开关时创建监督任务，首次异常退出两秒后重启，持续失败时退避至 4、8、16、30 秒，稳定运行超过 10 秒后重置。正常停止先关闭子进程的标准输入，再等待退出并回收。

新安装的客户端和内置服务分别使用 `$SC_HOME/client/cas` 和 `$SC_HOME/server/cas`。旧安装继续识别已有的 `client-cas` 或 `server-cas`。两份数据库独立标记和清扫。内置服务通过启动参数 `--peer-cas-readonly-dir` 得到固定的只读来源。Unix 回环连接上传单 Blob 或目录叶块时，可发送空请求体和 `X-Local-Peer-Hint: 1`。服务端只使用哈希分片，检查文件类型、只读权限、UID、长度和 BLAKE3，再尝试 reflink、同 UID 硬链接或流复制。不可用时客户端回退到常规上传。独立服务默认关闭该入口。Windows 继续使用常规上传，单文件大对象继续使用原有分块续传。

- Linux X11 和 Windows 默认用 Ctrl+Alt+V，macOS 用 Command+Shift+V。打开面板时并发查询前 20 条，面板首屏只消费与历史修订和 Head 一致的缓存，普通查询沿用原分页。Wayland 可从 StatusNotifierItem 打开历史。
- Windows 记录唤起面板前的前台窗口。仅在本地显式激活对应的 Head、剪贴板写入成功且目标仍可确认时模拟 Ctrl+V。焦点丢失或 UIPI 阻止输入时提示手动粘贴。远端 Head 更新不会模拟按键。
- Linux 使用 zbus 发送连接状态通知并提供托盘服务，依赖桌面提供相应的 D-Bus 宿主。macOS 在主事件循环按 120 毫秒至 2 秒的间隔观察 changeCount，睡眠、锁屏及用户会话失活时暂停，切换应用时立即检查。优先读取 PNG，只有 TIFF 时交给独立 worker 解码。每次采样在独立的自动释放池中完成。

## Android

[原生应用](../platform/android)提供一套 GitHub release 构建，最低 API 28，目标 API 36，当前打包 arm64-v8a。首次打开粘贴一次性邀请。历史、搜索、分页、星标、置顶及激活沿用 sc-ui-core，通过进程内请求和修订事件连接 sc-client。配对网络请求在引擎锁外执行，UI 动作在后台串行派发，补丁接收单独等待。Compose 只在 ui-main 使用。磁贴、分享、划词及桌面小组件使用原生入口。

用户在设置页主动启动前台服务。选择允许 Root 时才发起 su 请求，常驻 helper 通过应用私有 0700 目录中的文件系统 UDS 通信，双方校验 SO_PEERCRED。无法使用时尝试已授权的 Shizuku 用户服务，再退到前台手动入口。监听固定到发起应用 UID 对应的 Android 用户，过滤 Android 13 起的敏感标记和自身写回。网络与屏幕变化来自系统回调，灭屏暂停主动心跳和断线重试，不设精确闹钟。恢复时对存活连接执行两秒探活及 SyncSince，已断线则重新握手并追平。

[Rust 桥接](../apps/sc-ffi-android/src/lib.rs)和 [C 头文件](../apps/sc-ffi-android/include/sc_ffi_android.h)使用进程内单例。调用 submit_fd 后，包括参数错误在内的所有路径都由 Rust 关闭已移交的有效 FD。分享入口按列名读取文件名，清洗非法字符，对空名、保留名和超长名称使用 `shared.bin`。文件和管道按 64 KiB 流式入库。export_blob_to_path 接受本地 Blob ID、历史条目 ID 或表示当前 Head 的空串，目标文件必须尚不存在。未缓存的远端文件直接流入目标目录内的临时文件，长度和 BLAKE3 核验通过后独占发布，不在客户端 CAS 生成副本。FileProvider 只授予只读 URI，五分钟后拒绝新打开请求。已经打开的描述符由接收方关闭。

## 本机复验

Ubuntu x86_64、Rust 1.101.0。Linux 的 GTK4 和 Windows GNU 的 MinGW 使用本机已有的开发文件。以下命令在仓库根目录执行。

```sh
cargo fmt --all --check
bash .github/scripts/check-dependencies.sh
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy --locked -p sc-ui-linux --all-targets -- -D warnings
cargo clippy --locked --target x86_64-pc-windows-gnu --all-targets --all-features -- -D warnings
cargo build --locked --target x86_64-pc-windows-gnu --all-features
cargo build --locked --target x86_64-pc-windows-gnu --all-features --release
cargo build --locked -p scd -p sc-server -p sc-ffi-ui -p sc-ffi-android -p sc-ui-linux -p sc-worker
cargo test --workspace --all-features --locked
cargo build --locked --release -p scd -p sc-server -p sc-ffi-ui -p sc-ffi-android -p sc-ui-linux -p sc-worker
bash tests/builtin.sh target/release
bash tests/ffi-ui.sh target/release
bash tests/ffi-android.sh target/release
```

Android 使用 JDK 21、Gradle 9.5.0、SDK 36、Build Tools 36.0.0 和 NDK 28.2.13676358。先生成 JNI 库，再构建 APK。CI 使用相同顺序。

```sh
rustup target add aarch64-linux-android
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
bash .github/scripts/android-native.sh
gradle -p platform/android :quick-entry:verifyNoCompose :quick-entry:testDebugUnitTest :ui-main:testDebugUnitTest :app:assembleRelease
bash .github/scripts/check-android.sh platform/android/app/build/outputs/apk/release/app-release-unsigned.apk
```

| 检查 | 本机结果 |
| --- | --- |
| 全特性工作区测试 | 90 项通过，0 失败。默认忽略的 2 项在隔离桌面另行通过 |
| 100 文件嵌套目录 | 首次单次 plan 返回 12 份目录清单、1 份分块清单、100 个唯一叶块。改 1 个文件后只上传 7 字节叶块和 3 份目录清单，其余 99 个文件上传 0 字节。逐个比较文件并重扫根哈希一致 |
| 4097 文件目录 | 首次两轮探测，改动独立文件后跳过 4096 文件子树，仅上传 6 字节叶块及根清单。原样重复推送一轮探测、零上传 |
| 空间隔离与迁移 | 真实 TLS 验证跨空间探测、读取、封口和计划隔离，加密空间返回 403。旧库迁移后连续两次启动均可下载原树，GC 期间失效的叶块无法重新封口 |
| DAG 与物化 | 单个零块复用展开到 12 GiB、空文件复用展开到 100,100 个条目，两侧均拒绝。非法名、保留名、大小写和 NFC 碰撞、符号链接、已有文件保护、读取期间改写均通过 |
| 子进程及 CAS | 实际杀掉测试子进程后拉起新进程，完成 CLI 目录往返，停机回收成功。本机文件系统使用硬链接，禁止硬链接时流复制。服务端清扫后客户端仍可读。未在支持 reflink 的文件系统实测 |
| Linux 桌面 | 隔离 Xvfb 与无头 Sway 下的剪贴板往返通过，Wayland HTML 清洗与 worker 回收通过。X11 合成按键唤起独立 GTK 窗口，D-Bus 读取托盘标题、调用 Activate 并观测到 Notify。ldd 未发现 GTK、Vulkan、libdbus 或图像编解码库 |
| Android | 文件、管道、失败关闭、生命周期、配对阻塞时的引擎锁、远端导出与摘要错误拒收、真实 TLS 同步及 UI 补丁通过。Kotlin 单测验证了分享文件名与 UI 动作顺序。独立 C 和 JVM 程序调用 Linux 动态库通过。实际 NDK 构建、R8、资源压缩、APK 内 JNI 符号对应、ELF 与 APK 的 16 KiB 对齐、快捷入口源码及运行时依赖检查通过 |

本机只交叉编译和链接了 Windows 产物，未验证 Windows 焦点、UIPI 与托盘。macOS 由 CI 配置构建，本机未编译或运行 AppKit 与 Carbon。Android APK 未签名、未安装，Root、Shizuku、工作资料、Doze、磁贴及不同系统版本的权限行为仍需设备验证。未触发远端 CI。

### Release 产物大小

按文件字节数统计，不含动态链接的系统库。Android 行中的 SO 是打包前的 Rust 产物。

| 目标 | 文件 | 字节 |
| --- | --- | ---: |
| Linux x86_64 | `scd` | 8,795,712 |
| Linux x86_64 | `sc-server` | 6,540,864 |
| Linux x86_64 | `sc-worker` | 2,578,336 |
| Linux x86_64 | `sc-ui-linux` | 804,024 |
| Linux x86_64 | `libsc_ffi_ui.so` | 898,896 |
| Linux x86_64 | `libsc_ffi_ui.a` | 37,643,626 |
| Linux x86_64 | `libsc_ffi_android.so` | 7,394,136 |
| Windows GNU x86_64 | `scd.exe` | 6,445,056 |
| Windows GNU x86_64 | `sc-server.exe` | 5,819,904 |
| Windows GNU x86_64 | `sc-worker.exe` | 2,215,936 |
| Windows GNU x86_64 | `sc-ui-win.exe` | 650,752 |
| Windows GNU x86_64 | `sc_ffi_ui.dll` | 1,677,824 |
| Android arm64-v8a | `libsc_ffi_android.so` | 6,557,624 |
| Android arm64-v8a | `app-release-unsigned.apk` | 8,696,921 |
