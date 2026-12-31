# Milestone 3 历史同步、检索与桌面面板

2026-12-31 在 Ubuntu x86_64、Rust 1.101.0 上验收。沿用[配对与客户端目录](milestone-1.md)和[单文件、图片及 worker 配置](milestone-2.md)。先启动服务端，运行 `scd daemon` 并完成配对。CLI 与 UI 进程使用相同的 `SC_HOME`。将 `sc-worker` 放在 `scd` 同一目录。

## 查询与修改

`scd history` 保留最近 50 条的文本输出。使用 `history --json` 或 `search` 返回结构化列表。每页默认 50 行，允许 1–200 行。排序键依次为置顶、访问时间和不可变的内容 ID，全部降序。下一页沿用原筛选条件，原样传回 JSON 中的 `next` 对象，直到它为 `null`。

```sh
scd history --json --limit 20
scd search '剪贴板' --type text --starred --tag 工作
scd history --type image --pinned
scd history --deleted
scd history --json --limit 20 --after "$next"
```

以下命令各自使用刚查询到的十六进制 `item_id` 和当前版本。修改记录使用行内的 `record_rev`，激活使用页面的 `head_rev`。同一条记录连续修改时，先重新获取版本。旧版本会收到 409，服务端在记录冲突的 WSS 错误中附上完整最新记录，客户端不会覆盖它。

```sh
scd star "$id" "$record_rev" on
scd pin "$id" "$record_rev" off
scd title "$id" "$record_rev" '会议纪要'
scd tags "$id" "$record_rev" 工作 待办
scd delete "$id" "$record_rev"
scd restore "$id" "$record_rev"
scd activate "$id" "$head_rev" --plain
scd thumbnail "$id"
```

- 标题传空字符串可清空，标签不传值可清空。标签去除首尾空白、空值和重复项。显示标题与单文件保存名分离。
- 元数据补丁保留访问时间。复制和激活更新访问时间。软删除保留可恢复的内容与 Blob 引用，删除当前 Head 会清空指针并推进版本。恢复不会自动抢占 Head。
- 激活通过 `SetHead` 广播。发起端的 `--plain` 只写入纯文本，其他端仍可使用已清洗的 HTML。文件依旧通过 `pull-file` 显式物化。交接确认表示守护进程已接受激活并取得服务端回执，不代表向前台应用模拟了粘贴按键。
- FTS5 trigram 索引覆盖标题、标签和本地可用的纯文本。长文本 Blob 到达后补正文索引。三字符及以上用带引号的 MATCH 召回，再用 `instr` 复核子串。单字和双字每次最多检查 512 个候选，可能返回空行集和非空下一页游标。类型筛选支持 `text`、`image`、`file`。
- PNG、JPEG 缩略图由 `sc-worker` 按需生成。守护进程按内容 ID 存入 `SC_HOME/thumbnails`，命中时无需等待 worker，更新时间失败仍返回缓存。文件检查、发布及淘汰在阻塞线程执行。磁盘 LRU 上限为 256 个文件和 64 MiB。GIF、WebP 沿用原样同步路径。

## 快照与增量重放

升级旧数据库时，服务端补齐记录列并推进空间版本，客户端重建检索表，把待发操作的内容独立保存，首次连接重新同步。网络消息沿用整数键、定长 CBOR。快照路由使用与 Blob 相同的 HTTPS 设备认证和指纹校验。

1. `Server::compact_events(through)` 删除指定水位及以前的事件。写事务按最早有效租约的 `cut_seq` 限制删除范围，保留操作回执。服务端在 Hello 或 SyncSince 发现版本不符或游标之后有缺口时返回 `SnapshotRequired`。
2. `POST /v1/snapshots` 在短写事务中签发 30 分钟租约。返回键 0、1、2 对应 16 字节的 `snapshot_id`、`space_epoch`、`cut_seq`。租约绑定设备、空间和版本，GC 与事件裁剪共用租约水位。创建时清理过期租约，并替换本设备的旧租约。每个空间同时最多 8 份有效租约，超出时返回 HTTP 429。
3. `GET /v1/snapshots/{id}/page?limit=500` 从最小 ID 开始，后续请求追加 `&after_item=<上一页末行十六进制 ID>`。路径中的快照 ID 同样使用十六进制。每页最多 500 行，也受内联字节预算限制。短读事务按 ID 升序复制记录，允许包含截点后的修订，事务外编解码并传输。末页在同一事务读取 `snapshot_end_seq` 和 Head。
4. 客户端分批写入 `items_staging` 和配套标签、FTS 表，期间原表和待发队列仍可用。通过 WSS 从截点重放到末页水位，已被同版或新版快照行覆盖的事件不再修改行。单事务切换三张表、Head 和游标。分页或重放失败时保留原表并清理暂存表和暂存索引。
5. `DELETE /v1/snapshots/{id}` 释放租约。不论恢复结果如何，释放最多等待 5 秒，期间继续处理本地请求。释放失败不改变已提交的恢复结果，残留租约由重试替换或到期清理。后续新事件由正常连接从末页水位继续追平。

## 桌面进程与 C 接口

`sc-ui-core` 管理 120 毫秒搜索防抖、查询版本、分页和编辑动作。距已加载末尾 12 行时预取，列表补丁基线不一致时重新请求快照。关闭时，待激活动作先交给 `scd`，收到确认后才进入隐藏和退出流程。单次使用或内存压力下立即退出，6 秒内重复打开默认保留 12 秒，`SC_UI_TTL` 可设为 0–30 秒。

- Linux 使用 `sc-ui-linux`。GTK4 是独立成员，默认构建不需要 GTK 开发包。未指定 `GSK_RENDERER` 时进程入口选择 Cairo。原生搜索框、列表和纹理由 GTK 管理。
- Windows 使用 `sc-ui-win.exe`。原生 EDIT 处理文本和输入法，上下键选择，回车激活，Shift+回车仅纯文本，Esc 关闭。Ctrl+S 切换星标，Ctrl+P 切换置顶，F2 编辑标题，Ctrl+T 编辑逗号分隔的标签，Ctrl+R 切换回收站，Ctrl+Delete 删除或恢复。DirectWrite 测量行高，Fenwick 树定位可见范围，Direct2D 绘制可见行，WIC 读取缩略图。隐藏或设备丢失时丢弃设备资源。
- macOS 运行 `bash platform/macos/build.sh` 构建 Swift Package 和带 Helpers 的菜单栏应用。左键打开非激活面板，右键可退出。隐藏时销毁内容视图并释放图像缓存，收到 `ShouldExit` 后回收 UI 会话，保留菜单栏入口。守护进程提供系统剪贴板写回，尚未实现 macOS 本地复制监听。
- [C 头文件](../apps/sc-ffi-ui/include/sc_ffi_ui.h)提供会话创建、JSON 动作发送、按 ID 激活、阻塞或非阻塞获取 JSON 补丁、字符串释放和销毁。等待超时返回空指针。退出或通道断开只交付一次 `ShouldExit`，接收循环收到后结束。每个返回字符串由 `sc_ui_free` 释放一次。销毁前结束接收和发送。Swift 在后台等待补丁，主线程只处理已送达的更新。

## 本机复验

全工作区构建需要 GTK4 开发库。Ubuntu CI 安装 `libgtk-4-dev`。本机使用已安装的运行库，将 GTK4、Graphene、Vulkan 开发包临时解到 `target`，通过 `PKG_CONFIG_PATH` 和 `LIBRARY_PATH` 指向该目录。Windows 使用仓库本机 `target/mingw/usr/bin` 下的交叉工具链。

```sh
cargo fmt --all --check
bash .github/scripts/check-dependencies.sh
cargo test --workspace --all-features --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo build --locked -p sc-ui-linux
cargo clippy --locked -p sc-ui-linux --all-targets -- -D warnings
cargo clippy --locked --target x86_64-pc-windows-gnu --all-targets --all-features -- -D warnings
cargo build --locked --target x86_64-pc-windows-gnu --all-features
cargo build --locked --release --target x86_64-pc-windows-gnu -p sc-ui-win
cargo build --locked --release -p sc-ui-linux -p sc-ffi-ui -p scd -p sc-server -p sc-worker
cargo test --locked -p sc-server --release --lib leased_page_scan_50k -- --nocapture
bash tests/ffi-ui.sh target/release
```

- 全特性测试 74 项通过，0 失败。默认跳过的 2 项在隔离桌面另行通过。Xvfb 和无头 Sway 的 ext-data-control 会话均完成原生剪贴板往返，Sway 另通过守护进程 HTML 双向清洗及 worker 复用、回收测试。
- 两端真实 TLS/WSS 覆盖元数据、软删恢复、版本冲突和实时 Head 广播。裁剪 1,500 条事件后，落后客户端自动申请租约并分页恢复。另一端在分页期间修改、删除游标两侧的记录并新增一条。切表后 1,501 行逐项一致，验证租约已释放，两库执行 `wal_checkpoint(TRUNCATE)` 后 WAL 文件均为 0 字节。
- 另用两个临时守护进程模拟释放租约时服务端写锁被占用。切表后阻塞 DELETE 期间，单次本地历史查询耗时 3.17 ms，客户端等待约 5 秒便继续重连，保留全部 120 条记录。
- 单次 release 测量覆盖服务端真实 SQLite 分页函数的 50,000 条短文本、100 页。每页 500 行，含租约检查、记录复制和 Head 查询。中位数 0.150 ms，p95 为 0.165 ms，最长 0.282 ms。计时不含 CBOR 处理、TLS 和传输。
- 检索测试覆盖中文短词和长词、英文大小写、日文、韩文、引号、标签与组合筛选、同时间戳跨页。另通过 10 万行变高定位与更新、真实 IPC 防抖和过期查询、补丁失配重拉、缩略图生成与缓存命中、激活确认及退出时机测试。
- [独立 C 调用程序](../tests/ffi_ui.c)使用发布头文件编译并动态链接 Linux 共享库。它连接临时 `scd daemon --mock`，搜索历史中非当前的条目并激活，验证关闭时只收到一次退出信号。脚本通过 `scd pull` 核对内容。GTK release 壳也在 Xvfb 下通过实际按键输入、零秒 TTL 隐藏后立即重开、保留搜索条件、回车激活和正常退出验证，使用独立模拟剪贴板。
- Linux 全工作区、独立 GTK 和 Windows GNU 默认成员的 Clippy 均无警告。依赖门禁及 Linux 动态链接检查通过。Windows GUI 和焦点、编辑复位测试均已链接为 x86-64 EXE。未在 Windows 桌面运行测试或验证输入法、辅助功能、高对比度和设备丢失。当前主机无 Swift/Xcode，已用 Clang 检查 C 模块导入，AppKit 构建和运行尚未在本机验证。已配置 macOS CI，未执行远端工作流。

### Release 文件大小

使用上述构建命令和工作区 release 配置，按文件字节数统计。动态链接的系统库未计入。

| 目标 | 产物 | 字节数 |
| --- | --- | ---: |
| Windows GNU x86_64 | `sc-ui-win.exe` | 638,464 |
| Linux x86_64 | `sc-ui-linux` | 703,976 |
| Linux x86_64 | `libsc_ffi_ui.so` | 793,176 |
| Linux x86_64 | `libsc_ffi_ui.a` | 36,389,226 |
| Linux x86_64 | `scd` | 7,115,072 |
| Linux x86_64 | `sc-server` | 6,310,720 |
| Linux x86_64 | `sc-worker` | 2,576,880 |
