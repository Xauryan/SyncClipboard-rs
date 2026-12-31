# SyncClipboard-rs 工程架构规范 v1.2

> **项目定位**：零历史包袱、极致性能、极低资源消耗的下一代跨平台剪贴板同步引擎（Windows / macOS / Linux X11+Wayland / Android，客户端与服务端同步研发）。
> **指导原则**：**极简务实、拒绝过度设计、以真实可运行闭环与实测数据说话**。先跑通端到端真实同步与硬门禁，绝不为假想边缘场景堆砌重型抽象。

---

## 1. 已锁定的核心产品与架构决策

1. **四平台纯原生薄壳 + `sc-ui-core` 业务状态机下沉**
   - **Windows**：混合原生架构——搜索框/标题/文本选区/设置页用 Win32 原生 `EDIT`/`RICHEDIT50W`/原生控件（零成本保住中文 IME/TSF），仅只读变高虚拟历史卡片列表用 Direct2D + DirectWrite + UIA Provider。
   - **macOS**：薄 Swift + AppKit（单 `LSUIElement` 菜单栏壳，关窗毁 `NSPanel` 视图并释放内存；自动粘贴由主进程统一执行）。
   - **Linux**：独立 `sc-ui-linux`（`gtk4-rs`，默认 `GSK_RENDERER=cairo` 压低冷启与 RSS，GPU 渲染可选）。
   - **Android（单一 GitHub 全功能开源版）**：主界面 Kotlin + Jetpack Compose（Material 3）；透明快捷入口（磁贴/分享/划词/短信验证码）零 Compose 纯原生 Activity/Receiver；后台特权优先级 **Root 优先直连（单次 `su` + `0700` UDS + 常驻 `app_process` 监听 `IClipboard`）→ Shizuku 兼容 → 标准/主动入口兜底**（禁 1s 后台轮询，Work Profile 硬隔离，`EXTRA_IS_SENSITIVE` 过滤）。
   - **职责切线**：Rust `sc-ui-core` 拥有业务事实（查询、游标、分页、权限、批量操作），原生 UI 拥有瞬时交互（IME 组合、行高排版、惯性滚动、GPU 纹理、系统拖拽）；禁止逐帧跨 FFI。

2. **桌面四进程运行时隔离 + 按平台最优打包**
   - `scd`：常驻无 UI/零 GPU 核心守护进程（OS 剪贴板监听与写回、托盘、热键、自动粘贴、客户端同步内核、内置服监督）。
   - `sc-ui`：按需原生 UI 进程（退出原生消息循环正常 `main` 返回并交还待粘贴动作；自适应 TTL：空闲/压力态 `0s`，高频连开 `10–15s`，可配）。
   - `sc-worker`：独立短命重活进程（图像编解码/缩略图/重型 HTML 清洗/导入导出，批处理完 3–5s 或 15s 退，高峰值图立即退，解码前预检 + OS 内存硬顶）。
   - `sc-server`：独立部署与桌面内置共用同一二进制，内置由 `scd` 按开关监督启动；与 `scd` 数据库独立（`client.db` / `server.db`），各自拥有独立物理 CAS 目录，同机同卷用 **CoW `reflink` / 同 UID 只读不可变硬链接** 零拷贝去重（零跨库 GC 耦合）。
   - **按平台打包**：Linux 强制拆分独立 ELF（CI 禁止 `scd` 链接 `libgtk-4`/`libvulkan`/图像编解码库）；macOS 单一 `.app` Bundle + 内嵌 Helper；Windows 安装包内分离签名 EXE（或延迟加载 GPU DLL）。

3. **全新自研协议 `SyncClip vNext`（彻底废除上游 .NET v3 / SignalR / `SyncClipboard.json` / WebDAV&S3 实时同步）**
   - **双物理连接**：
     - 控制面：`WSS /v1/connect`（标准 HTTP/1.1 Upgrade，1 消息 = 1 逻辑帧，25s Ping/Pong，唤醒 2s 秒判，`TCP_USER_TIMEOUT = 8000ms`）；
     - 数据面：独立连接池 `HTTPS /v1/blobs/...`（支持 HTTP/2）与 `POST /v1/trees/{root}/plan`；
     - 管理面：`HTTPS /v1/devices/...`；
     - iOS 快捷指令极轻桥接：`HTTPS /bridge/v1/{current,clipboard,attachments/{id}}`（独立可撤销 Scoped Token，仅限非加密空间）。
   - **线编码与硬限额**：
     - 网络协议采用 **`minicbor`（整型键 CBOR Map）**，禁不定长编码、禁重复键、禁按未校验长度 `with_capacity`；本地同版本 IPC 用 **`postcard`**。
     - 控制帧硬上限 **128 KiB**（批量事件 **512 KiB**）；单项内联 ≤16 KiB，单消息总内联 ≤64 KiB（压缩后线长）；非密文/非已压缩媒体且 `≥8 KiB` 启用 `zstd` level 1（收益 <64B 回退，解压强制 `Read::take(cap + 1)` 且膨胀比 `<= 32x`）。
   - **三层身份 + BLAKE3 + 分层 `TreeManifest`**：
     - `op_id`（随机 128-bit 复制幂等，允许 `A→B→A`）、`item_id`（逻辑内容 32B BLAKE3）、`blob_id`（原始字节完整 32B BLAKE3，SQLite 加 `CHECK(typeof(blob_id)='blob' AND length(blob_id)=32)`；E2EE 空间用随机/密文对象 ID）。
     - 小文件（≤4 MiB）单 Blob；大文件定长 **2 MiB 分块**（内部 64 KiB 流式缓冲，HTTP Range 断点续传）；目录采用支持 `SubtreeRef` 的 **`TreeManifest`**（废除 ZIP，1–2 RTT 差量探测，防 DAG Aliasing 炸弹，跨 OS 确定性清洗/重命名 + 禁跟随外部符号链接 + 双 `fstat` 防撕裂读）。
   - **多格式 `representations` 强白名单**：`text/plain;charset=utf-8`、`text/html`（可选，写入本地前白名单清洗并剔除外链防追踪/SMB NTLM 窃取）、`image/{png,jpeg,gif,webp}`、`application/vnd.syncclip.{file,tree}`。
   - **状态五元组 & 并发裁决**（Phase 0 提前写入模型与线协议）：
     - `space_mode`、`space_epoch`、`event_seq`、`head_rev`、`key_epoch`/`membership_rev`。
     - `AppendClip(op_id, item, client_ts_ms, is_live)`：永不 409，无条件幂等入历史；离线 >15s（`is_live=false`）仅补历史不抢 Head；在线按校准时间戳（clamp `[server_now-5s, server_now+1s]`）+ `event_seq` 裁决 Head；客户端以 `Pending Local Barrier`（`local_fence`）保护刚复制的本地剪贴板不被在途旧推送覆盖。
     - `SetHead(expected_head_rev)` / `PatchRecord(expected_record_rev)` / `RotateSpaceEpoch(expected_key_epoch)`：严格乐观锁 409。
   - **无长事务一致性大快照 & 两阶段 GC**：
     - 模糊快照（按不可变 `item_id` 游标每页 500 行 `<2ms` 短读入 `items_staging`）+ `SnapshotLease` 保护 Blob/日志不被回收 + 重放 `(cut_seq, snapshot_end_seq]` 跳过 `event_seq <= staging.record_rev` + 原子切表。
     - Blob GC 废除增量 Refcount，采用**30 分钟上传租约 + 归纳封口（`state=0/1/2`）+ 单事务递归 CTE Mark-and-Sweep + 事务外 `unlink`**。
   - **认证、局域网 TLS 与 E2EE**：
     - 高熵不透明 Token + 服务端设备撤销表；内置服默认只听 `127.0.0.1`，开启局域网强制 TLS 1.3 + 配对二维码内嵌 `server_id` 与 **SPKI SHA-256 指纹 Pinning**（禁静默 TOFU）+ `/v1/pair` 限流 + 拒收浏览器 `Origin`。
     - 物理隔离 E2EE 空间：线性 **`SRK Epoch` + RFC 9180 HPKE 按设备封装轮换 + 每项随机 `DEK` + 64 KiB `XChaCha20-Poly1305 STREAM`** + 独立本地加密载荷库（LocalVaultKey 封装，按需构建有界内存索引）+ 密文 CAS（禁用磁盘缩略图）。

---

## 2. Workspace 精确结构（严格边界隔离）

```text
SyncClipboard-rs/
├── Cargo.toml
├── docs/
│   └── architecture.md
├── crates/
│   ├── sc-model/          # [L0] 零 I/O：ClipItem, TreeManifest, 三层身份, 五元组状态, E2EE 元字段
│   ├── sc-protocol/       # [L1] minicbor 编解码、限额与安全校验、控制/同步/轮换消息、条件 zstd
│   ├── sc-storage/        # [L1] 纯基础设施：BLAKE3 不可变 CAS、reflink/硬链接、WAL 基座、两阶段 Mark-and-Sweep GC
│   ├── sc-ipc/            # [L1] 本地 0700 UDS / Owner-DACL Named Pipe + postcard 控制协议
│   ├── sc-core/           # [L2] 客户端业务核心：Single-Actor、Pending Barrier 防回环、客户端 SQLite（明文空间 FTS5，加密空间独立密封载荷）、过滤策略
│   ├── sc-client/         # [L3] 客户端异步运行时：WSS+HTTPS 双连接、SPKI Pinning TLS、分块与 Tree 同步编排
│   └── sc-ui-core/        # [L2] 四端共享无头业务 ViewModel (UiAction -> UiPatch)
├── apps/
│   ├── scd/               # [L4] 桌面常驻守护进程（Win/macOS/Linux 原生剪贴板、托盘、热键、自动粘贴、内置服监督）
│   ├── sc-server/         # [L4] 独立 & 内置共用服务端（独占服务端表 + Axum WSS/HTTPS + iOS 桥接）
│   ├── sc-worker/         # [L4] 独立短命重活进程（独占图像编解码、缩略图、HTML 清洗、导入导出）
│   ├── sc-ui-win/         # [L4] Windows 混合原生 UI
│   ├── sc-ui-linux/       # [L4] Linux 独立 GTK4 UI
│   ├── sc-ffi-ui/         # [L4] macOS 薄桥接（仅 sc-ui-core + sc-ipc + sc-model）
│   └── sc-ffi-android/    # [L4] Android cdylib（UniFFI + Raw FD）
├── platform/
│   ├── macos/             # Swift + AppKit Bundle
│   └── android/           # Kotlin Compose M3 + 零 Compose 快捷入口 + Root/Shizuku/Standard 后端
└── tests/ & benches/
```

---

## 3. 同步推进路线图（Milestone 划分）

- **Milestone 0（Phase 0）：Workspace 骨架 + 协议/存储契约 + 5 万行快照与两阶段 GC 压测**
  - 建立 Cargo Workspace、CI 依赖隔离检查、冻结 `sc-model`/`sc-protocol`/`sc-storage`/`sc-ipc` 核心类型与安全解码器、通过 5 万行模糊快照 + 两阶段 GC + `reflink`/硬链接测试。
- **Milestone 1（Phase 1）：`sc-server` + `sc-core`/`sc-client` + `scd`（Linux/Win/macOS 文本与单 Blob 实时闭环）**
  - 设备配对/Token/SPKI Pinning TLS + WSS 控制面 + 最小单 Blob GET/PUT + `AppendClip` + Pending Barrier 防回环 + 断线追平 + Linux 原生直连剪贴板（X11 `x11rb`/Wayland `ext/wlr-data-control`，零外部子进程）+ CLI 与端到端双进程实测。
- **Milestone 2（Phase 2）：图片零转码直通、2 MiB 分块续传、`sc-worker`、单文件与 iOS 桥接**
- **Milestone 3（Phase 3）：完整历史同步（`PatchRecord`/`SetHead`/模糊快照租约）+ `sc-ui-core` + 四端原生 UI 面板**
- **Milestone 4（Phase 4）：分层 `TreeManifest` 目录秒传 + 跨 OS 安全物化 + Android 原生 App（Compose M3 + 零 Compose 快捷入口 + Root 优先/Shizuku）+ 桌面内置服/自动粘贴**
- **Milestone 5（Phase 5）：物理隔离 E2EE（`SRK Epoch` + HPKE + LocalVaultKey）+ GNOME 扩展 + 全平台打包与实测调优**
