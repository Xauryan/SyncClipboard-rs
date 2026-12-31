package dev.syncclip

import android.Manifest
import android.content.Context
import android.net.nsd.NsdManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.*
import org.json.JSONObject

internal typealias OpenProfile = (Context) -> EngineLifecycle.Lease?

@Composable internal fun Pairing(panel: Panel, connect: (OpenProfile) -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var input by remember { mutableStateOf("") }
    var endpoint by remember { mutableStateOf("") }
    var scanning by remember { mutableStateOf(false) }
    var discovering by remember { mutableStateOf(false) }
    var invitation by remember { mutableStateOf<JSONObject?>(null) }

    fun review(uri: String) {
        scope.launch {
            val parsed = withContext(Dispatchers.IO) { Native.parseInvitation(uri.trim(), endpoint) }
            if (parsed == null) panel.error = "邀请无效。请使用包含空间、一次性凭据和服务器指纹的完整邀请链接。"
            else {
                invitation = JSONObject(parsed)
                discovering = false
                input = ""
            }
        }
    }
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        scanning = granted
        if (!granted) panel.error = "未授权相机。仍可粘贴邀请链接。"
    }
    Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        val invite = invitation
        when {
            panel.vault.optBoolean("exists") -> {
                val pass = remember { SecretInput() }
                Text("加密空间已锁定", style = MaterialTheme.typography.headlineSmall)
                if (panel.vault.optBoolean("has_os_slot")) {
                    Button(onClick = { connect { Engine.unlock(it) { Native.unlockVault(byteArrayOf()) } } }) {
                        Text("使用本机硬件密钥解锁")
                    }
                }
                if (panel.vault.optBoolean("has_passphrase_slot")) {
                    SecretField(pass, "本机解锁口令")
                    Button(onClick = {
                        val bytes = pass.take()
                        if (bytes.isEmpty()) panel.error = "请输入解锁口令"
                        else connect { app ->
                            try { Engine.unlock(app) { Native.unlockVault(bytes) } }
                            finally { bytes.fill(0) }
                        }
                    }) { Text("用口令解锁") }
                } else {
                    Text("此设备只启用了硬件解锁。若密钥已失效，请联系管理员重新邀请。")
                }
            }
            invite != null -> {
                BackHandler { invitation = null }
                ConfirmInvitation(invite, panel, connect)
                TextButton(onClick = { invitation = null }) { Text("返回并重新选择") }
            }
            scanning -> {
                BackHandler { scanning = false }
                Text("将另一台设备的邀请二维码放到画面中央。扫码在本机完成。")
                AndroidView(factory = { ctx -> Scanner(ctx) {
                    scanning = false
                    if (it == null) panel.error = "相机不可用，请重试或粘贴邀请。" else review(it)
                } }, modifier = Modifier.fillMaxWidth().aspectRatio(1f), onRelease = Scanner::close)
                TextButton(onClick = { scanning = false }) { Text("取消扫码") }
            }
            else -> {
                Text("连接你的设备", style = MaterialTheme.typography.headlineMedium)
                Text("在已有设备的「设备」页生成一次性邀请。可以扫码，也可以粘贴邀请链接。")
                Button(onClick = { camera.launch(Manifest.permission.CAMERA) }, modifier = Modifier.fillMaxWidth()) {
                    Text("扫描邀请二维码")
                }
                OutlinedTextField(input, { input = it }, Modifier.fillMaxWidth(), singleLine = true,
                    label = { Text("粘贴 syncclip://pair 邀请") }, visualTransformation = PasswordVisualTransformation())
                OutlinedButton(onClick = { review(input) }, enabled = input.isNotBlank(), modifier = Modifier.fillMaxWidth()) {
                    Text("检查邀请")
                }
                HorizontalDivider()
                Text("局域网发现", style = MaterialTheme.typography.titleMedium)
                Text("仅用于选择服务地址。仍需邀请中的 SPKI 指纹验证服务器身份。")
                if (endpoint.isNotEmpty()) InputChip(selected = true, onClick = { endpoint = "" },
                    label = { Text("$endpoint  ×") })
                TextButton(onClick = { discovering = !discovering }) {
                    Text(if (discovering) "停止发现" else "查找局域网服务")
                }
                if (discovering) {
                    var found by remember { mutableStateOf(emptyList<String>()) }
                    DisposableEffect(context) {
                        val manager: NsdManager? = context.getSystemService(NsdManager::class.java)
                        val nsd = manager?.let {
                            Discovery(it, { hosts -> found = hosts },
                                { discovering = false; panel.error = "当前网络无法发现服务" })
                        }
                        if (nsd == null) {
                            discovering = false
                            panel.error = "系统不支持局域网发现，请扫码或粘贴邀请。"
                        } else nsd.start()
                        onDispose { nsd?.close() }
                    }
                    if (found.isEmpty()) Text("正在查找匿名服务…")
                    found.forEach { host ->
                        OutlinedButton(onClick = { endpoint = host; discovering = false }) { Text(host) }
                    }
                }
            }
        }
        Spacer(Modifier.height(12.dp))
    }
}

@Composable private fun ConfirmInvitation(invite: JSONObject, panel: Panel, connect: (OpenProfile) -> Unit) {
    val mode = invite.optString("mode", "")
    val embedded = invite.optString("admin", "").takeUnless { invite.isNull("admin") }.orEmpty()
    val uri = invite.getString("uri")
    val expires = invite.optLong("expires", 0)
    val expired = expires > 0 && expires <= System.currentTimeMillis() / 1000
    var encrypted by remember { mutableStateOf(mode == "encrypted" || embedded.isNotEmpty()) }
    var create by remember { mutableStateOf(mode == "encrypted" && embedded.isEmpty()) }
    var admin by remember { mutableStateOf(embedded) }
    var rememberKey by remember { mutableStateOf(false) }
    var available by remember { mutableStateOf<Boolean?>(null) }
    val pass = remember { SecretInput() }
    val again = remember { SecretInput() }
    LaunchedEffect(encrypted) {
        if (encrypted) {
            available = withContext(Dispatchers.IO) { DeviceKey.available() }
            rememberKey = available == true
        }
    }
    Text("确认配对", style = MaterialTheme.typography.headlineSmall)
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(invite.getString("endpoint"), style = MaterialTheme.typography.titleLarge)
            Text("空间 " + invite.getString("space"), style = MaterialTheme.typography.bodySmall)
            Text("服务器 SPKI 指纹", style = MaterialTheme.typography.labelLarge)
            Text(invite.getString("pin").chunked(8).joinToString(" "), style = MaterialTheme.typography.bodySmall)
        }
    }
    if (expired) Text("邀请已过期，请签发新邀请。", color = MaterialTheme.colorScheme.error)
    if (invite.isNull("mode") && embedded.isEmpty()) Toggle("旧版邀请用于加密空间", encrypted) { encrypted = it }
    if (encrypted) {
        if (embedded.isEmpty()) Toggle("作为首位管理员初始化加密空间", create) { create = it }
        if (!create) {
            if (embedded.isEmpty()) OutlinedTextField(admin, { admin = it.trim() }, Modifier.fillMaxWidth(),
                label = { Text("管理员签名公钥（64 位十六进制）") })
            else Text("请与管理员核对签名公钥\n" + embedded.chunked(8).joinToString(" "))
        }
        Text(if (create) "请设置并确认备用口令。恢复码只能恢复内容，不能恢复管理员签名身份。"
            else "加入后需管理员核对设备指纹并批准。可以只用本机硬件密钥，也可添加备用口令。")
        Text("加密空间支持文本、图片和单文件。暂不支持目录、iOS 桥接或历史标记。")
        if (available == true) Toggle("允许本机硬件自动解锁", rememberKey) { rememberKey = it }
        if (available == false) Text("此设备没有可用的硬件密钥，请使用口令。")
        SecretField(pass, if (create || !rememberKey) "设置本机解锁口令" else "备用口令（可选）")
        SecretField(again, "再次输入口令")
    } else Text("标准空间 · 请仅连接可信服务器。服务器可读取同步内容。")
    Button(modifier = Modifier.fillMaxWidth(), enabled = !expired && (!encrypted || available != null),
        onClick = {
            if (!encrypted) {
                connect { Engine.acquire(it, uri) }
            } else {
                val a = pass.take()
                val b = again.take()
                val error = when {
                    !create && !admin.matches(Regex("[a-fA-F0-9]{64}")) -> "请填写正确的管理员签名公钥"
                    a.isEmpty() && (create || !rememberKey) -> "请设置解锁口令"
                    !a.contentEquals(b) -> "两次输入的口令不一致"
                    else -> null
                }
                b.fill(0)
                if (error != null) {
                    a.fill(0)
                    panel.error = error
                } else {
                    val owner = create
                    val signing = if (create) "" else admin
                    val hardware = rememberKey
                    connect { app ->
                        try { Engine.unlock(app) { Native.pairVault(uri, owner, signing, a, hardware) } }
                        finally { a.fill(0) }
                    }
                }
            }
        }) { Text(if (!encrypted) "加入标准空间" else if (create) "创建加密空间" else "加入加密空间") }
}
