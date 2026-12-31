# 自托管 FCM 唤醒中继

可选的 Cloudflare Worker，由部署者使用自己的 Firebase 项目运行。项目方不提供公共中继。Wave 2A 的 `sc-server` 负责保存和更新每台设备的注册令牌、撤销设备以及跳过来源设备和在线设备。中继只持有服务端共享密钥与 Firebase 服务账号，设备注册令牌轮换无需重新部署。

## Wave 2A 请求契约

`sc-server` 通过 HTTPS 请求固定路径。`Authorization` 使用服务端共享密钥，JSON 中的 `token` 是目标设备当前的 FCM 注册令牌。两者都不得放入 URL 或日志。

```http
POST /v1/wake HTTP/1.1
Host: your-relay.example.org
Authorization: Bearer <RELAY_AUTH_TOKEN 中的一个有效值>
Content-Type: application/json

{"token":"abc123:APA91b-Example_token"}
```

正文最多 4096 字节，只接受单个 `token` 字符串字段，长度 1 到 2048，允许 ASCII 字母、数字和 `:._-`。禁止查询参数、重复键和其他字段。中继按注册令牌的 SHA-256 摘要限流。默认每个 Cloudflare 站点每设备每分钟约 6 次，详见[限流绑定](https://developers.cloudflare.com/workers/runtime-apis/bindings/rate-limit/)。

响应均为空正文。

| HTTP 状态 | 含义 |
| --- | --- |
| `204` | FCM 已接受请求 |
| `400` | 查询参数、正文格式或大小无效 |
| `401` | 中继共享密钥无效 |
| `410` | FCM 发送接口返回 404，停用本次发送所用的旧注册令牌，避免覆盖设备刚刷新的令牌 |
| `429` | 超出设备限流阈值 |
| `502` | 配置、OAuth 或其他 FCM 上游错误 |

中继只向服务账号所属项目的 [FCM HTTP v1 API](https://firebase.google.com/docs/cloud-messaging/send/v1-api) 发送以下结构。任何剪贴板正文、序号、通知文本及调用方自定义参数都不会进入消息。Worker 和 Google 仍会处理设备注册令牌和请求时间等元数据。

```json
{"message":{"token":"abc123:APA91b-Example_token","data":{"v":"1","type":"sync"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"sc_sync"}}}
```

Android 收到唤醒后通过同步连接拉取更新。实际送达受系统调度和 [FCM 高优先级消息策略](https://firebase.google.com/docs/cloud-messaging/android-message-priority) 影响，`204` 不代表设备已完成同步。

## 部署

1. 启用 Firebase 项目的 FCM HTTP v1 API，为专用服务账号授予发送权限。将 JSON 密钥放在仓库外的私有目录。私钥只交给 Worker，`sc-server` 仅需中继 HTTPS 地址和共享密钥。
2. 检查 `wrangler.toml` 的服务名与 `namespace_id`，避免和其他 Worker 共用计数。使用已登录的 Wrangler 4、`jq` 和 OpenSSL。在本目录执行以下首次部署命令。

```sh
umask 077
dir="$HOME/.config/sc-push-relay"
# 输入文件为 $dir/service-account.json
openssl rand -hex 32 | tr -d '\n' > "$dir/relay.token"
jq -n --rawfile account "$dir/service-account.json" --rawfile token "$dir/relay.token" \
  '{FCM_SERVICE_ACCOUNT: $account, RELAY_AUTH_TOKEN: $token}' > "$dir/secrets.json"
wrangler deploy --secrets-file "$dir/secrets.json"
```

3. 将 `relay.token` 的内容配置到可信的 `sc-server`。不要分发到客户端。持有共享密钥的服务可向该 Firebase 项目中的注册令牌发送固定唤醒。

## 共享密钥轮换

`RELAY_AUTH_TOKEN` 接受单个值、逗号分隔的多个值或 JSON 字符串数组。轮换时先通过 `wrangler secret put RELAY_AUTH_TOKEN` 写入新旧两个值，例如 `["old-value","new-value"]`。将各 `sc-server` 切到新值后，再将 Worker Secret 更新为单个新值。同步更新本地部署文件，避免后续部署恢复旧密钥。

本地可运行 `node --test worker.test.mjs` 和 `wrangler deploy --dry-run`。测试使用临时 RSA 密钥与模拟的 OAuth、FCM 响应，不发送实际推送。
