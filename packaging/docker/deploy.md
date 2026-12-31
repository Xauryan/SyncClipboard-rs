# 自托管 sc-server

在仓库根目录构建。构建阶段使用 Alpine 和 musl，检查静态链接与 12 MiB 的可执行文件上限。运行镜像以 `65532:65532` 身份启动，只含服务程序和数据目录。

```sh
docker build -f packaging/docker/Dockerfile -t syncclipboard-server .
docker volume create syncclip-data
docker run -d --name syncclip --restart unless-stopped \
  -v syncclip-data:/data -p 8765:8765 \
  -e SC_ENDPOINT=sync.example.org:8765 -e SC_PAIR_CODES=0 \
  syncclipboard-server
docker exec syncclip /sc-server invite
```

把示例中的同步地址换成设备可达的主机和端口。最后一条命令在当前终端输出默认空间的一次性邀请，按敏感凭据保管。镜像没有 shell。

- `SC_SERVER_DIR` 默认为 `/data`。沿用旧卷时保留原目录和启动模式，包括已使用的 `--encrypted`。首次升级将旧空间归到站长名下，保留设备令牌、历史、CAS 和长期 TLS 身份。升级前停服备份整个卷。宿主机绑定目录需由容器内 UID 65532 持有，权限为 0700。每个数据目录同时运行一个服务实例。
- `SC_LISTEN` 在容器中默认为 `0.0.0.0:8765`。同步始终使用独立的 TLS 1.3 自签身份，客户端固定其 SPKI。保留 `key.der` 和 `cert.der`，不要在同步端口终止 TLS 或替换成轮换的网页证书。
- `SC_PAIR_CODES` 控制独立启动时打印的邀请数。容器示例设为 0，避免邀请出现在容器日志里。CLI 默认值仍为 1。
- `SC_INSTANCE_QUOTA_BYTES` 是可选的实例 CAS 字节上限，缺省时仍检查文件系统可用空间。账号配额通过控制台设置，空值表示不限，0 表示没有新增容量。按空间统计已授权的文件、分片及目录清单字节，独立大文件的虚拟父节点不重复计费。相同数据跨账号分别计入逻辑用量。实例按实际 CAS 文件各计一次。内联记录、数据库和文件系统开销不计入 CAS 用量。

## 开启独立控制台

控制台默认关闭。以下示例用本机 HTTPS 反向代理对外提供 `https://admin.example.org`。容器内的 8787 只映射到宿主回环地址。让代理保留外部 `Host` 和浏览器原始 `Origin`，转发到 `http://127.0.0.1:8787`。拒绝其他站点名称，并限制容器网络中的非代理访问。代理模式始终签发 Secure Cookie。

首次启动前，在仓库外用权限 0600 的环境文件配置站长。文件中写入 `SC_ADMIN_USER` 和 `SC_ADMIN_PASSWORD`，不要把密码放进命令行或镜像。以下命令用于创建启用控制台的容器，替换上面的启动示例。已有同名容器时按原部署方式重建并复用原卷。

```sh
docker run -d --name syncclip --restart unless-stopped \
  -v syncclip-data:/data -p 8765:8765 -p 127.0.0.1:8787:8787 \
  --env-file "$HOME/.config/syncclip/admin.env" \
  -e SC_ENDPOINT=sync.example.org:8765 -e SC_PAIR_CODES=0 \
  -e SC_WEBUI_LISTEN=0.0.0.0:8787 -e SC_WEBUI_BEHIND_PROXY=1 \
  syncclipboard-server
```

- 站长名默认是 `admin`。初始化后只保存带独立盐的 Argon2id 哈希。重建时可移除环境文件参数，避免 Docker 环境中长期保留密码。已初始化的账号忽略重复提供的密码。需重置时同时设置 `SC_ADMIN_RESET=1` 和新密码，成功后移除重置配置。仅设置用户名不会开放登录。
- 直接提供 HTTPS 时，挂载容器用户可读的 PEM 证书链和私钥，分别设置 `SC_WEBUI_TLS_CERT` 和 `SC_WEBUI_TLS_KEY`，去掉代理开关。也可显式设置 `SC_WEBUI_REUSE_TLS=1` 复用自签证书，需自行处理浏览器信任及主机名匹配。非回环监听缺少 TLS 或显式代理声明时启动失败。
- 原生服务可在 `SC_WEBUI_LISTEN=127.0.0.1:8787` 上使用本地 HTTP。桌面内置服务可传 `--webui-once`，或由调用方执行 `Server::open_local_webui()`。临时端口随机绑定到 127.0.0.1，链接 60 秒内限用一次。命令行模式只在私有数据目录写入短期 `webui-*.url` 文件，并在标准错误说明路径。页面清除 URL 片段后换取普通会话，临时监听最长 30 分钟。
- 新建账号会分配一个标准空间。在同一账号下增设空间可运行 `docker exec syncclip /sc-server create-space --account alice`，追加 `--encrypted` 可新建加密空间。登录所属账号并在空间选择器中签发邀请。站长的默认保留策略只用于新空间。标准设备和未获批的加密设备可在网页吊销。已授权的加密设备需由管理员设备签名轮换密钥，网页会提示在该设备上操作。
- 上传创建时只读取有界的分片清单。已知长度的 PUT 在读取数据前预占，未声明长度的流按剩余额度限制读取，超出返回 507。重启时释放中断的请求，按未过期清单恢复剩余分片预占。永久删除会释放空间逻辑用量。物理回收仍需等待其他根和上传、快照租约结束。站长可在网页触发对账或垃圾回收。

## 可选 Android 唤醒

四项公开配置 `SC_FCM_PROJECT_ID`、`SC_FCM_APP_ID`、`SC_FCM_API_KEY`、`SC_FCM_GCM_SENDER_ID` 需一并设置，来自部署者自己的 Firebase Android 应用。设备从能力接口读取这四项。服务端发送凭据只留在受信任的部署环境。按需选择一种发送方式。

| 发送方式 | 配置 |
| --- | --- |
| Direct | 只读挂载部署者的服务账号 JSON，设置 `SC_FCM_SERVICE_ACCOUNT_FILE` 为容器内路径。项目 ID 应与公开配置一致。容器需要访问 Google OAuth 与 FCM HTTPS 接口。 |
| Relay | 自行部署仓库中 `tools/sc-push-relay` 的 Worker。设置 `SC_PUSH_RELAY_URL` 为其 HTTPS 源或精确的 `/v1/wake` 地址，`SC_PUSH_RELAY_TOKEN` 为对应共享密钥。服务账号只放在中继端。 |

两种发送方式都不配置时，服务端不发起外部推送。推送只携带固定唤醒数据，服务商仍会处理目标注册令牌和请求时间。设备离线时按设备限频，实际送达取决于网络、FCM 和系统调度。项目没有公共中继。
