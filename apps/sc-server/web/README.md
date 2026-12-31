# Web 控制台接线

独立 Web 监听器只需嵌入同目录的 `index.html`、`app.css`、`app.js`，分别使用 HTML、CSS 和 JavaScript 的正确 MIME 类型。页面只访问同源 `/api/web` 路由，不访问同步端口。运行 `node --test apps/sc-server/web/app.test.mjs` 可验证二维码、视图和请求契约，无需安装包。

## 约定的 JSON 接口

以下是前端使用的契约，服务端接线时需要实现并验证权限。所有路径以 `/api/web` 为前缀。会话 Cookie 应为 HttpOnly、SameSite=Strict，HTTPS 上设 Secure。会话、签发响应和页面禁用缓存。服务端限制允许的 Origin，禁止被嵌入其他站点，独立校验站长角色、空间归属及设备归属。不要向页面返回同步内容、设备密钥或历史条目。

`GET /session` 总是返回 200，匿名时返回 `{"csrf":"...","user":null}`。所有写入都带 `X-SC-Web: 1` 和当前 `X-CSRF-Token`，含登录。登录时轮换会话和令牌。成功后前端重新读取会话，写请求可返回 204 或 JSON。发生冲突时返回 409。

已登录会话的字段如下。容量单位为字节，`null` 配额表示不限。ID 是非空字符串。`mode` 为 `plain` 或 `encrypted`。仅站长收到 `admin`，其 `policy` 使用与空间相同的结构，`accounts` 为带 `disabled` 的用户对象数组。

标准和加密空间均按服务端返回的 `policy` 决定是否展示和提交保留策略。字段缺省或为 `null` 时隐藏编辑表单。iOS 桥接仍仅限标准空间。

```json
{
  "csrf": "session-nonce",
  "user": {"id":"a","username":"Lin","role":"admin","used_bytes":128,"quota_bytes":null},
  "spaces": [{
    "id":"s","name":"Home","mode":"plain","endpoint":"sync.example.org:8765",
    "devices":[{"id":"d","name":"Phone","revoked":false}],
    "policy":{"enabled":false,"max_items":5000,"retention_days":90,"trash_days":7,
              "protect_starred":true,"protect_pinned":true,"policy_rev":1}
  }],
  "admin": {
    "disk_used_bytes":1024,"disk_total_bytes":2048,"used_bytes":128,"quota_bytes":512,
    "accounts":[{"id":"a","username":"Lin","role":"admin","disabled":false,"used_bytes":128,"quota_bytes":null}],
    "policy":{"enabled":false,"max_items":5000,"retention_days":90,"trash_days":7,
              "protect_starred":true,"protect_pinned":true,"policy_rev":1}
  }
}
```

| 方法与路径 | 请求字段及签发结果 |
| --- | --- |
| `POST /login`、`POST /logout` | 登录传 `username, password`，注销无请求体 |
| `PUT /password` | `current_password, new_password` |
| `PUT /spaces/{space}/policy`、`PUT /admin/policy` | 完整策略及当前 `policy_rev` |
| `POST /spaces/{space}/devices/{device}/revoke` | 无请求体 |
| `POST /spaces/{space}/invitations` | 传 `endpoint`，返回 `uri, expires_at_ms`，建议同时返回剩余有效期 `ttl_ms` |
| `POST /spaces/{space}/bridge-token` | 仅标准空间，无请求体，返回 `token, device_id` |
| `POST /admin/accounts` | `username, password, quota_bytes` |
| `PATCH /admin/accounts/{id}` | `disabled` 或 `quota_bytes` |
| `DELETE /admin/accounts/{id}` | 无请求体 |
| `PUT /admin/accounts/{id}/password` | `new_password` |
| `POST /admin/gc`、`POST /admin/rebuild-usage` | 无请求体 |

一次性邀请弹窗优先按正数 `ttl_ms` 定时关闭。未提供时，仅当 `expires_at_ms` 晚于客户端当前时间才设置定时器，避免客户端时钟偏快导致弹窗立即消失。实际到期由服务端校验。
