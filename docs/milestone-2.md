# Milestone 2 验收记录

2026-12-31 在 Ubuntu x86_64、Rust 1.101.0 上验收。沿用[第一阶段的配对与目录配置](milestone-1.md)，三个可执行文件放在同一目录。文件收发分别在已配对的发送端、接收端执行，接收前等文件成为当前 Head。

```sh
cargo build --release --locked -p scd -p sc-server -p sc-worker
target/release/scd push-file ./example.bin
target/release/scd pull-file ./received
```

目标目录须已存在。接收端只在明确执行 `pull-file` 时下载和物化单文件，使用单段 UTF-8 文件名，拒绝路径分隔符、设备保留名和覆盖。传输开始后选定的文件保持不变。已完整缓存的当前文件也能离线保存。发送端先从同一打开句柄取得快照，读前与 EOF 比对文件元数据。复制目录不在本阶段范围内。

## 传输与回收

- ≤4 MiB 直接 PUT 单 Blob。更大对象按 2 MiB 分块，并发 2，流缓冲 64 KiB。上传清单限 1 MiB，最多 30,000 片。新短文本可先于在途文件提交，后完成的旧复制只补历史。
- 桌面 HTTPS 沿用设备 Bearer 和整数键定长 CBOR。`POST /v1/uploads` 的键 0–3 依次为总字节数、整件 BLAKE3、分块字节数、按序分片摘要数组。返回键 0 为 16 字节会话 ID，键 1 为缺失的零基索引数组。URL 中的 ID 用十六进制。
- `PUT /v1/uploads/{id}/chunks/{index}` 原子续租并验证长度与摘要。重连后读取本地 `.upload`，用 `GET /v1/uploads/{id}` 续租并查询缺片。过期重建会话。`POST /v1/uploads/{id}/complete` 顺序哈希原始字节，再原子提交清单、封口、引用边及完成回执。租约内重试完成请求返回 204，复用已封口的整件。
- `GET /v1/blobs/{hex}` 对单 Blob 和分块对象统一支持 `bytes=start-end`、`bytes=start-`。客户端用 `.part`、强 ETag 和 `If-Range` 续下，超时、截断和 5xx 保留已收前缀。403、404、410、416、错误的续传响应或超长数据会清除临时文件。整件 BLAKE3 匹配后才原子发布到只读 CAS。
- 上传租约 30 分钟。每 5 分钟单路执行一次 GC。清理过期会话、按活跃会话保护早期分片和标记回收对象共用一个写事务，事务外每轮最多删除 500 个对象。完成回执不再延长分片租约。`Server::collect_garbage()` 供进程内测试触发。

## 图片和 HTML

- PNG、GIF、WebP 只检查前 32 字节。JPEG 在前 512 KiB 内按长度跳过 EXIF 和 ICC 等元数据，最多扫描 128 个段。编码体上限 64 MiB。直通路径不启动 worker。X11 使用 INCR，Wayland 使用非阻塞管道，Windows 注册 PNG 格式。
- `sc-worker` 通过匿名管道只接收路径和任务参数。RGBA、未压缩 24/32 位 BMP/DIB、PNG、JPEG 可编码为 8 位 PNG，缩略图等比缩放至最长边 320 像素并写入指定缓存文件。缩略图和转码预算分别为 48、128 MiB，Linux 和 Windows 进程硬上限 256 MiB，Linux 保留更低的继承限制。空闲 4 秒由 `scd` 关闭管道并等待进程退出，worker 自身保留 15 秒兜底。RGBA 工作区超过 64 MiB 时完成即退出。复用时断管或提前 EOF，父进程回收旧进程后重试一次。
- Wayland 支持附带小型内联 HTML。发送和写回剪贴板前用 worker 白名单清洗，失败保留纯文本。X11 可发布已清洗的副表示。仅保留 HTTP、HTTPS 和 mailto 超链接，移除外部资源、事件属性和脚本。

## 快捷指令桥接

使用桌面设备 Bearer 请求 `POST /v1/devices/bridge-token`，保存返回的 `token` 与 `device_id`。快捷指令使用独立的 `Authorization: Bearer <token>`，撤销时用桌面凭据请求 `POST /v1/devices/{device_id}/revoke`。加密空间拒绝签发与访问。客户端须信任部署的 HTTPS 证书。

- `POST /bridge/v1/clipboard` 接收不超过 4 MiB 的 UTF-8 纯文本或 PNG、JPEG、GIF、WebP 原始请求体，按对应 MIME 设置 Content-Type。成功返回 204，沿用 AppendClip 和 WSS 推送。
- `GET /bridge/v1/current` 返回 `item_id`、`mime`、`text`、`attachment_url`。内联文本直接给出，Blob 提供相对附件 URL。加 `?format=raw` 可取原始字节。`GET /bridge/v1/attachments/{id}` 只返回本空间记录引用的已封口附件。

## 本机复验

```sh
cargo fmt --all --check
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy --workspace --target x86_64-pc-windows-gnu --all-targets --all-features -- -D warnings
cargo build --workspace --target x86_64-pc-windows-gnu --all-features
```

- 默认和全特性测试均通过。全特性通过 60 项，另有 2 项隔离桌面测试单独运行。CI 依赖检查在本机通过，`scd` 和 `sc-server` 均未引入图像编解码、HTML 清洗或 GUI 库。
- 真实 TLS/WSS 验证 3840×2160 PNG 和带 9 KiB EXIF、Display P3 ICC 的 JPEG 三处 CAS 与接收内容逐字节一致，worker 启动计数为 0。5.5 MiB 文件首片封口后重启服务端，仅补第 1、2 片。验证慢速上传跨租约 GC、重复完成、跨片 Range、416 清理重试、错误前缀拒收、分片摘要拼接伪造拒收、短文本先到、双守护进程文件收发、扫描中途修改拒收及 GC 对根和孤儿的处理。
- 真实 worker 子进程通过编码、缩略图、100,000×100,000 伪造头拒收、脚本和 SMB 清洗及两种退出条件。快捷指令 HTTP 测试验证文本、PNG 与 JPEG 在 2 秒内送达在线桌面端、原样读取、授权隔离、撤销和加密空间拒绝。
- 在独立 Xvfb、无头 Sway 的 ext-data-control 会话中分别运行 `cargo test -p scd --test native -- --ignored`。另在 Sway 中先执行 `cargo build -p sc-worker`，再运行 `cargo test -p scd --test cli -- --ignored` 验证真实守护进程双向 HTML 清洗、worker PID 复用和空闲回收。Windows GNU 通过交叉 Clippy 和三个 EXE 链接。未做 Windows 或 iOS 真机、仅 wlr-data-control 合成器验收。

从 release 二进制启动两台独立客户端，配对并在线空闲 12 秒后读取各自的 `/proc/<pid>/smaps_rollup`。下表为单次实测，未计显示服务器和短命 CLI。

| 进程 | release 字节数 | 已连接空载 RSS |
| --- | ---: | ---: |
| scd，X11 | 6,819,136 | 8,324 KiB |
| scd，Wayland | 6,819,136 | 8,320 KiB |
| sc-server，两台客户端在线 | 6,192,832 | 8,264 KiB |
| sc-worker | 2,556,144 | 按需启动 |
