package dev.syncclip

import android.content.Context
import android.graphics.Bitmap
import android.net.Uri
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.*
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date
import kotlin.math.roundToInt

@Composable internal fun Confirm(title: String, detail: String, dismiss: () -> Unit, proceed: () -> Unit) {
    AlertDialog(onDismissRequest = dismiss, title = { Text(title) }, text = { Text(detail) },
        dismissButton = { TextButton(onClick = dismiss) { Text("取消") } },
        confirmButton = { Button(onClick = proceed) { Text("确认") } })
}

@Composable internal fun MainActivity.Settings(panel: Panel) {
    val preferences = remember { getSharedPreferences("history", Context.MODE_PRIVATE) }
    var capability by remember { mutableStateOf("") }
    DisposableEffect(Unit) {
        val unsubscribe = SyncForegroundService.observe { capability = it }
        onDispose { unsubscribe() }
    }
    val canManage = panel.caps?.optBoolean("can_manage") == true || panel.admin
    Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(panel.state.optString("endpoint"), style = MaterialTheme.typography.titleMedium)
        Text("$capability · ${panel.push}")
        if (canManage) OutlinedButton(onClick = { panel.page = Page.Devices }, Modifier.fillMaxWidth()) {
            Text("设备管理与扫码邀请")
        }
        if (panel.encrypted) OutlinedButton(onClick = { panel.page = Page.Vault }, Modifier.fillMaxWidth()) {
            Text("加密空间与密钥")
        }
        if (panel.paused) {
            val until = panel.state.getLong("pause_until_ms")
            Text(if (until == Long.MAX_VALUE) "已暂停，等待手动恢复" else "暂停至 " + DateFormat.getTimeInstance().format(Date(until)))
            Button(onClick = { panel.run("恢复同步失败", { control("Resume") }) }) { Text("恢复同步") }
        } else {
            Text("暂停同步", style = MaterialTheme.typography.titleMedium)
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for ((label, minutes) in listOf("15 分钟" to 15, "1 小时" to 60, "手动恢复" to 0)) {
                    OutlinedButton(onClick = {
                        val until = if (minutes == 0) Long.MAX_VALUE else System.currentTimeMillis() + minutes * 60_000L
                        panel.run("暂停同步失败", { control("Pause", until) })
                    }) { Text(label) }
                }
            }
            Button(onClick = {
                panel.run("无法拉取，请检查连接、待同步队列和内容类型。", {
                    val reply = control("PullAndApply") ?: return@run null
                    if (reply.has("Text")) reply.getString("Text")
                    else ExportProvider.export(applicationContext, reply.getJSONArray("Head").hexId())
                }) { content ->
                    if (hasWindowFocus() && !isFinishing) {
                        val backend = StandardBackend(this@Settings)
                        when (content) {
                            is String -> backend.write(content)
                            is Uri -> backend.writeUri(this@Settings, content)
                        }
                    } else panel.error = "窗口已失去焦点，未写入剪贴板。"
                }
            }, enabled = !panel.busy) { Text("拉取最新内容并写入剪贴板") }
        }
        HorizontalDivider()
        Text("历史缩放 · ${panel.mirror.zoom}%", style = MaterialTheme.typography.titleMedium)
        Slider(value = panel.mirror.zoom.toFloat(), onValueChange = { panel.mirror.zoom = it.roundToInt() },
            valueRange = 50f..200f, steps = 14, onValueChangeFinished = {
                preferences.edit().putInt("zoom", panel.mirror.zoom).apply()
            })
        if (panel.caps?.optBoolean("policy") == true) Policy(panel)
        HorizontalDivider()
        BackgroundSync()
        Spacer(Modifier.height(16.dp))
    }
}

@Composable private fun Policy(panel: Panel) {
    var policy by remember { mutableStateOf<JSONObject?>(null) }
    var editing by remember { mutableStateOf(false) }
    if (!editing) {
        OutlinedButton(onClick = {
            panel.run("当前无法获取保留策略", { control("GetPolicy")?.getJSONObject("Policy") }) {
                policy = it
                editing = true
            }
        }) { Text("空间保留策略") }
        return
    }
    val source = policy ?: return
    var enabled by remember { mutableStateOf(source.getBoolean("enabled")) }
    var star by remember { mutableStateOf(source.getBoolean("protect_starred")) }
    var pin by remember { mutableStateOf(source.getBoolean("protect_pinned")) }
    val keys = listOf("max_items", "retention_days", "trash_days")
    val values = remember { keys.map { source.getLong(it).toString() }.toMutableStateList() }
    HorizontalDivider()
    Toggle("启用空间自动清理", enabled) { enabled = it }
    Text("作用于所有设备，清理后的记录无法恢复。")
    listOf("最多条数", "历史保留天数", "回收站保留天数（0 表示下次清理时移除）").forEachIndexed { index, label ->
        OutlinedTextField(values[index], { if (it.all(Char::isDigit)) values[index] = it }, Modifier.fillMaxWidth(),
            singleLine = true, label = { Text(label) })
    }
    Toggle("保护星标记录", star) { star = it }
    Toggle("保护置顶记录", pin) { pin = it }
    Row {
        Button(onClick = {
            val body = JSONObject(source.toString()).put("enabled", enabled)
                .put("protect_pinned", pin).put("protect_starred", star)
            keys.forEachIndexed { i, key -> body.put(key, values[i].toLong()) }
            panel.run("保存失败，策略可能已被其他设备修改。请关闭并重新读取。", { control("SetPolicy", body) }) {
                editing = false
            }
        }, enabled = !panel.busy && values.withIndex().all { (i, value) ->
            value.toUIntOrNull()?.let { i == 2 || it > 0u } == true
        }) { Text("保存策略") }
        TextButton(onClick = { editing = false }) { Text("关闭") }
    }
}

@Composable internal fun Devices(panel: Panel) {
    var devices by remember { mutableStateOf<List<JSONObject>?>(null) }
    var confirm by remember { mutableStateOf<String?>(null) }
    var endpoint by remember { mutableStateOf(panel.state.getString("endpoint")) }
    var invitation by remember { mutableStateOf<JSONObject?>(null) }
    var failed by remember { mutableStateOf(false) }
    LaunchedEffect(panel.refresh, panel.pending) {
        val list = withContext(Dispatchers.IO) { control("Devices")?.getJSONArray("Devices") }
        failed = list == null
        if (list != null) devices = List(list.length()) { list.getJSONObject(it) }
    }
    Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("添加设备", style = MaterialTheme.typography.titleLarge)
        OutlinedTextField(endpoint, { endpoint = it }, Modifier.fillMaxWidth(), singleLine = true,
            label = { Text("新设备可访问的地址（主机:端口）") })
        Button(enabled = !panel.busy && endpoint.isNotBlank(), onClick = {
            val args = JSONObject().put("endpoint", endpoint.trim()).put("ttl_secs", 300)
            panel.run("邀请签发失败，请检查地址或管理员权限。", {
                control("IssueInvitation", args)?.getJSONObject("Invitation")
            }) { invitation = it }
        }) { Text("生成 5 分钟一次性邀请") }
        invitation?.let { Invitation(panel, it) { invitation = null } }
        HorizontalDivider()
        Row {
            Text("空间设备", style = MaterialTheme.typography.titleLarge, modifier = Modifier.weight(1f))
            TextButton(onClick = { panel.refresh++ }) { Text("刷新") }
        }
        if (failed) Text("刷新失败，请检查连接和权限。")
        else if (devices == null) LinearProgressIndicator(Modifier.fillMaxWidth())
        devices?.forEach { device ->
            val id = device.getString("device_id")
            val current = device.getBoolean("current")
            val approved = device.getBoolean("approved")
            val revoked = !device.isNull("revoked_at_ms")
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp)) {
                    val status = when {
                        revoked -> "已吊销"
                        !approved -> "待审批"
                        device.getBoolean("admin") -> "管理员"
                        device.getBoolean("bridge") -> "桥接设备"
                        else -> "已加入"
                    }
                    Text(device.getString("name") + " · " + status + if (current) " · 本机" else "")
                    Text(id, style = MaterialTheme.typography.bodySmall)
                    if (!current && !revoked) Row {
                        if (!approved && panel.admin) TextButton(onClick = {
                            panel.run("审批失败，请刷新后重试。", { control("VaultApprove", id) })
                        }) { Text("已核对指纹，批准") }
                        TextButton(onClick = { confirm = id }) { Text("吊销", color = MaterialTheme.colorScheme.error) }
                    }
                }
            }
        }
        confirm?.let { id ->
            Confirm("吊销设备？", "$id 将失去同步权限。" + if (panel.encrypted) "同时轮换内容密钥，已下载的内容无法收回。" else "",
                { confirm = null }) {
                confirm = null
                panel.run("吊销失败，请检查连接及待同步队列。", { control("RevokeDevice", id) })
            }
        }
        Spacer(Modifier.height(16.dp))
    }
}

@Composable private fun Invitation(panel: Panel, invite: JSONObject, close: () -> Unit) {
    val id = invite.getString("invitation_id")
    val bitmap by produceState<Bitmap?>(null, id) {
        value = withContext(Dispatchers.Default) { runCatching { qrBitmap(invite.getString("uri")) }.getOrNull() }
        if (value == null) { panel.error = "二维码生成失败"; close() }
    }
    LaunchedEffect(id) {
        while (isActive) {
            if (System.currentTimeMillis() >= invite.getLong("expires_at_ms")) { close(); break }
            delay(3000)
            val status = withContext(Dispatchers.IO) { control("InvitationStatus", id) }?.optJSONObject("InvitationStatus")
            if (status != null && (!status.isNull("consumed_at_ms") || !status.isNull("revoked_at_ms"))) {
                panel.refresh++
                close()
                break
            }
        }
    }
    bitmap?.let { Image(it.asImageBitmap(), "一次性配对邀请", Modifier.fillMaxWidth().aspectRatio(1f)) }
    Text("请让新设备扫码，勿向他人展示。${DateFormat.getTimeInstance().format(Date(invite.getLong("expires_at_ms")))} 失效。")
    TextButton(onClick = { panel.run("无法撤销邀请", { control("RevokeInvitation", id) }) { close() } }) {
        Text("立即撤销邀请")
    }
}
