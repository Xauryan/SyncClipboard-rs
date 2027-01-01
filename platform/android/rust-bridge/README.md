# Android 跨模块契约 · v1.2 Wave 1

本模块提供单进程 Rust 引擎的租约、JNI、媒体读写和轻量 Android 工具。调用引擎、读写档案、解码和等待事件都应在后台线程执行。公开的 Kotlin 入口位于 `dev.syncclip`。

## 引擎与档案

- `Engine.acquire(context, invitation)`、`Engine.unlock(context) { … }` 和 `Engine.acquireQuickSheet(context)` 共享同一活跃档案的引擎。各自持有并关闭 `EngineLifecycle.Lease`，可用 `lease.isActive()` 判断是否已被切换或锁库淘汰。最后一个租约关闭后停止引擎。
- `ProfileStore(context)` 的 `list()`、`active()`、`create(name)`、`rename(id, name)` 和 `delete(id)` 管理 `profiles.json` 以及 `profiles/<id>/`。仅能删除非活跃档案。旧 `engine/` 首次原子更名到 `profiles/default/`，默认档案继续使用 v1.1 的 Keystore 别名。
- 切换前由宿主停止前台服务，按 Firebase 项目变化解除旧绑定。调用 `Engine.switchProfile(context, id)` 会作废旧租约、取消传输、撤销导出授权并打开目标档案。返回空值时，目标仍被选中，宿主应展示解锁或配对入口。成功后宿主按需重新绑定推送和恢复服务。直接操作 `ProfileStore.switchTo` 只会更新目录指针。
- 用户锁库时调用 `Engine.lock()` 并执行 `ExportProvider.purgeAll(context)`。旧的等待、导出和传输任务不能沿用到另一档案。
- 仅主界面使用 `uiSendAction` 和 `uiPollPatch`。Quick Sheet 独立持有租约，读快照、等版本、按 ID 取数据，关闭时只释放自己的租约。宿主用 `QuickSheetEntry.bind(QuickSheetActivity::class.java)` 注册入口，磁贴用 `QuickSheetEntry.intent(context)` 创建启动 Intent。

## 剪贴板、截屏与验证码

每次本机剪贴板变更都调用 `Native.notifyClipboardChanged()`，包括被过滤的变更。调用方先排除敏感标志、其他用户的 URI 和自己的导出 URI，对可用 URI 仅打开一次。所有 FD 接口在进入 JNI 时接管 `ParcelFileDescriptor.detachFd()` 交出的文件描述符，失败也会关闭。传入已验证的单段文件名和明确 MIME。

| 接口 | 契约 |
| --- | --- |
| `submitClipboardFd(fd, mime, filename)` | 剪贴板图片可离线排队。只接受 PNG、JPEG、GIF、WebP，空流、无效图片头或尺寸返回失败。 |
| `submitFd(fd, mime, filename)` | 前台分享。将 `image/jpg` 归一化成 JPEG，支持的图片按原格式流式校验和加密。HEIC、AVIF、BMP、SVG、TIFF 等其他格式按普通文件原样传输。 |
| `submitScreenshotFd(fd, mime, filename)` | 在线图片，最多 20 MiB。 |
| `submitOtp(code)` | 在线文本，由来源模块负责提取和 OTP 跨来源去重。 |
| `lease.listenRemote { write -> … }` | 前台服务唯一写回消费者，旧的 `lease.listen { text -> … }` 只传递文本。 |

截屏和验证码共用每条连接独立的内存队列，按顺序等待服务器确认。在途和排队合计最多 8 条，满时拒绝新提交，断连时丢弃未完成项，不写本地待发队列，不写回本机剪贴板。30 秒内的重复图片按成功忽略处理。锁库和档案切换清空去重状态。原始图片、明文摘要、验证码和凭据均不可写诊断日志。

`waitRemoteWrite()` 阻塞到写回事件或引擎停止。返回值含 `kind`（`text`、`image`、`file`）、`item_id`、`mime`、`size`、`text`、`name`、`encrypted`、`generation`。媒体仅携带元数据。它和兼容的 `waitText()` 消费同一通道，使用租约监听时无需另开读线程。异步写回前复核 `generation` 与 `status().local_clipboard_generation`。

## 快照与运维

`Native.control` 接受单个 JSON 命令。建议直接使用表中 Kotlin 包装。ID 为 64 位十六进制字符串。既有 IPC 的数组式 ID 仍适用于原有接口。无效请求返回空值。

| Kotlin 包装 | 请求 JSON | 返回内容 |
| --- | --- | --- |
| `quickSnapshot(limit)` | `{"RecentItems":12}` | `RecentItems` 数组按最近时间降序，忽略置顶优先级，含 `item_id`、`cached`、`kind`、`mime`、`size_bytes`、`preview` 等字段。外层含 `revision`、`head_rev`、`head`、`encrypted`。 |
| `readItemText(id)` | `{"ReadItemText":"<id>"}` | 返回 `Text` 对应的完整字符串。 |
| `setEndpoint(ep)` | `{"SetEndpoint":"host:port"}` | 保存地址并重连，保留设备身份和证书固定值。 |
| `cacheStats()`、`trimCache(bytes)` | `"CacheStats"`、`{"TrimCache":0}` | `CacheStats` 对象含 `bytes`、`blobs`、`cas_max_bytes`。受保护数据可能高于目标值。 |
| `updateMobilePolicy(policy)` | `{"UpdateMobilePolicy":{…}}` | 更新 Rust 侧策略。设置页用 `Engine.updateMobilePolicy(context, policy)` 同时保存冷启动偏好。 |
| `ignoreSavedImage(hex)` | `{"IgnoreSavedImage":"<digest>"}` | 登记本机保存的图片，返回 `Ok`。 |

`waitRevision(after, timeoutMs)` 返回严格更大的历史版本，超时或停止返回 -1。等待最长 30 秒。使用上次快照的 `revision` 进入下一轮等待，避免固定间隔刷新。

## 传输、预览和保存

- `startMediaFetch(itemId)` 返回正数任务 ID，失败返回 0。使用 `waitMediaFetch(jobId, timeoutMs)` 等待或采样。返回 JSON 含 `job_id`、`state`、`received_bytes` 和 `total_bytes`。字节数按传输对象计算，密文含认证帧。状态为 `running`、`complete`、`failed` 或等待中被取消的 `cancelled`。读取终态即释放任务。主动调用 `cancelMediaFetch(jobId)` 后不再复用该 ID。仅最后一个消费者取消才中止共享 HTTP 请求并删除临时文件。可以立即重试，同一路径的新下载会等待前一次清理完成。网络中断可保留可续传前缀。
- `imageShare(itemId)` 兼容旧名，可获取可导出条目的固定 `item`、`mime`、`size` 和 `encrypted`。仅明文图片提供 `blake3_hex`。使用 `exportBlobToFd(itemId, fd)` 流式导出。导出失败时调用方负责丢弃部分结果。
- `ExportProvider.export(context, itemId)` 返回短期只读 URI。通过 `ExportProvider.clipboardData` 构造剪贴板数据，或对敏感文本使用 `markSensitive`。E2EE 图片后台写回默认关闭，开启后仍带敏感标志。
- `MediaStoreSaver.save(context, itemId, displayName, automatic)` 仅适用于 API 29 及以上。自动保存必须显式传入 `automatic = true`，加密档案一律拒绝自动保存。监听器检查 `MediaStoreSaver.ignoreMediaIds` 并排除本应用的图片目录。
- `ImageDecode.decode(itemId, bound)` 只用于显式或已缓存预览，长边为 1024 或 1536 像素。编码数据和解码结果分别限 12 MiB，`decodeBytes` 返回前清空传入数组。

## 电源、流量和诊断

`MobilePolicy.canSyncOnce(context)` 在加载 JNI 前检查档案配对、锁库标记、持久化手动暂停和实时系统条件。锁库或尚未配对时返回 `false`。冷启动只使用有截止时间的短连接，结束后释放引擎，不启动常驻连接或熄屏计时器。前台服务通过 `Native.environment(EnvState.current(context))` 或 `onEnvironmentChanged(netAvailable, metered, screenOn, batterySaver)` 上报环境。手动暂停优先，其次是省电、计量网络和熄屏。对应 `pause_reason` 为 `manual`、`battery_saver`、`metered`、`screen_off`，未暂停时为空。仅熄屏断连时仍允许 `Engine.syncOnce` 短暂追平。默认熄屏宽限 30 秒，自动下载上限为非计量 5 MiB、计量 0，客户端缓存默认 256 MiB。

| 暂停原因 | 后台自动同步和 FCM | 用户主动操作 |
| --- | --- | --- |
| `manual` | 停止，取消已有下载任务 | 拒绝新提交、拉取、下载、正文读取、预览和导出，包括缓存命中。历史列表、状态和缓存运维仍可用。 |
| `battery_saver`、`metered` | 停止，拒绝 FCM 唤醒 | 允许 `submitFd`、`startMediaFetch`、`readItemText`、`imageBytes` 和 FD 或路径导出。主动分享可借用短连接发送待发内容，不恢复常驻连接。 |
| `screen_off` | 关闭常驻连接，允许限时 FCM 追平 | 允许主动访问。 |

客户端在下载入根或收到提交确认后释放临时上传租期。导出期间用内存租约保护数据，最后一个读者关闭后，非 Head、无待发引用且可从服务端恢复的媒体可以立即回收。`trimCache(0)` 不删除历史记录。

`DiagLog.record(module, level, event)` 仅接受枚举。最多保留 500 条，`snapshot` 和 `export` 可按模块与级别过滤。不向外部日志转发原始 JSON、异常对象或剪贴板内容。
