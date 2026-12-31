# 自托管 FCM 唤醒中继

可选的 Cloudflare Worker。项目方不提供公共中继。每个设备有独立的随机 capability，只有持有者能请求唤醒该设备。中继只接受空请求，FCM 的 `data` 恒为 `{"v":"1","type":"sync"}`。Worker 和 Google 仍会处理注册令牌、请求时间等元数据。Android 收到通知后应通过自己的同步连接拉取更新。

## 部署

1. 使用自己的 Firebase 项目，启用 [FCM HTTP v1 API](https://firebase.google.com/docs/cloud-messaging/send/v1-api)，为专用服务账号授予发送消息的权限。将其 JSON 密钥和同一项目的测试设备注册令牌分别保存到仓库外的私有目录，令牌文件只含一行。
2. 在本目录检查 `wrangler.toml` 中的服务名和 `namespace_id`，避免与账号内的其他限流规则共用计数。使用已登录的 Wrangler 4、`jq` 和 OpenSSL。以下命令首次创建一个设备的配置，替换目录后运行。

```sh
umask 077
dir="$HOME/.config/sc-push-relay"
# 输入文件为 $dir/service-account.json 和 $dir/device.fcm
openssl rand -hex 32 | tr -d '\n' > "$dir/device.cap"
digest=$(openssl dgst -sha256 -r "$dir/device.cap" | cut -d' ' -f1)
jq -n --arg hash "$digest" --rawfile token "$dir/device.fcm" \
  '{($hash): ($token | gsub("[\\r\\n]"; ""))}' > "$dir/devices.json"
jq -n --rawfile account "$dir/service-account.json" --rawfile devices "$dir/devices.json" \
  '{FCM_SERVICE_ACCOUNT: $account, FCM_DEVICES: $devices}' > "$dir/secrets.json"
wrangler deploy --secrets-file "$dir/secrets.json"
```

3. 只把 Worker 的 HTTPS 地址和该设备的 `device.cap` 交给负责唤醒的同步服务，使用下列请求。禁止在 URL、日志或客户端包中放置凭据。服务账号私钥只放在部署者的密钥存储和 Worker Secrets 里。

```http
POST /v1/wake HTTP/1.1
Host: your-relay.example.org
Authorization: Bearer <device.cap 的 64 位小写十六进制内容>
Content-Length: 0

```

`204` 表示 FCM 已接受，设备端实际唤醒取决于平台调度。携带正文或查询参数返回 `400`，无效或已撤销的 capability 返回 `401`，限流返回 `429`，配置或上游故障返回 `502`。发送端应跳过来源设备和在线设备，合并短时重复事件。

## 轮换和撤销

`devices.json` 是从 capability 文本的 SHA-256 小写十六进制摘要到 FCM 注册令牌的映射。增加设备时生成独立 capability 并追加映射。注册令牌刷新时替换对应值，撤销时删除对应条目。保留其他设备的映射并执行 `wrangler secret put FCM_DEVICES < "$dir/devices.json"`。后续使用 `--secrets-file` 前须从最新映射重新生成 `secrets.json`，避免恢复旧绑定。

模板适合少量设备。留意 [Worker Secrets 的大小限制](https://developers.cloudflare.com/workers/platform/limits/) 和当前免费额度。[限流绑定](https://developers.cloudflare.com/workers/runtime-apis/bindings/rate-limit/) 在每个 Cloudflare 站点独立计数，默认每设备约每分钟 6 次。跨站点请求可能超过该值。

本地可运行 `node --test worker.test.mjs` 和 `wrangler deploy --dry-run`。测试使用临时 RSA 密钥与模拟的 OAuth、FCM 响应，不发送实际推送。
