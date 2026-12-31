package dev.syncclip

import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.*
import org.json.JSONObject

// Keep show/hide, lease changes and ordered history actions off the main thread.
internal class UiActions(private val dispatch: (String) -> Unit) {
    @OptIn(ExperimentalCoroutinesApi::class)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO.limitedParallelism(1))
    fun enqueue(operation: suspend () -> Unit) = scope.launch { operation() }
    fun post(json: String) = enqueue { dispatch(json) }
}
internal val actions = UiActions { Native.uiSendAction(it) }

internal fun control(name: String, payload: Any? = null): JSONObject? {
    val request = if (payload == null) JSONObject.quote(name) else JSONObject().put(name, payload).toString()
    return Native.control(request)?.let(::JSONObject)
}

internal enum class Page(val title: String) {
    History("剪贴板"), Settings("同步设置"), Devices("设备管理"), Vault("加密空间")
}

internal class Panel(private val scope: CoroutineScope) {
    var page by mutableStateOf(Page.History)
    var state by mutableStateOf(JSONObject())
    var caps by mutableStateOf<JSONObject?>(null)
    var pending by mutableStateOf(emptyList<String>())
    var push by mutableStateOf("仅前台或常规连接同步")
    var error by mutableStateOf<String?>(null)
    var busy by mutableStateOf(false)
    var refresh by mutableIntStateOf(0)
    var mirror by mutableStateOf(Mirror())
    val vault get() = state.optJSONObject("vault") ?: JSONObject()
    val encrypted get() = vault.optBoolean("exists")
    val admin get() = vault.optBoolean("admin")
    val paused get() = state.optLong("pause_until_ms") > System.currentTimeMillis()

    fun <T : Any> run(failure: String, work: () -> T?, done: (T) -> Unit = {}): Job? {
        if (busy) return null
        busy = true
        return scope.launch {
            try {
                val result = withContext(Dispatchers.IO) { work() }
                if (result == null || result == false) error = failure else done(result)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                error = failure
            } finally {
                busy = false
                refresh++
            }
        }
    }
}

class MainActivity : ComponentActivity() {
    private var panelVisible by mutableStateOf(false)
    private var paired by mutableStateOf(false)
    private var ready by mutableStateOf(false)
    private var lease: EngineLifecycle.Lease? = null
    override fun onStart() { super.onStart(); panelVisible = true }
    override fun onStop() {
        panelVisible = false
        if (paired) actions.post("\"WindowHidden\"")
        super.onStop()
    }
    override fun onDestroy() {
        actions.enqueue { lease?.close(); lease = null }
        super.onDestroy()
    }

    private fun connect(panel: Panel, open: OpenProfile? = null) {
        ready = false
        actions.enqueue {
            ExportProvider.cleanup(applicationContext)
            if (lease == null) lease = if (open == null) Engine.acquire(applicationContext) else open(applicationContext)
            val state = Native.status()?.let(::JSONObject)
            val connected = lease != null
            runOnUiThread {
                if (!isDestroyed) {
                    paired = connected
                    ready = true
                    panel.state = state ?: JSONObject()
                    if (state == null) panel.error = "无法读取本机配置，请检查设备存储。"
                    else if (!connected && open != null) panel.error = if (panel.encrypted)
                        "无法解锁，请检查口令或本机密钥。" else "配对失败，请检查服务地址、指纹、邀请有效期和空间类型。"
                }
            }
        }
    }

    private fun lock(panel: Panel) {
        ready = false
        stopService(Intent(this, SyncForegroundService::class.java))
        actions.enqueue {
            val locked = Engine.lock()
            val purged = ExportProvider.purgeAll(applicationContext)
            if (locked) lease = null
            val state = Native.status()?.let(::JSONObject)
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                ready = true
                if (!locked) panel.error = "无法锁定空间，请重试。"
                else {
                    if (!purged) panel.error = "已锁定空间，但部分临时分享文件或授权未能清理。"
                    paired = false
                    panel.mirror = Mirror()
                    panel.caps = null
                    panel.pending = emptyList()
                    panel.page = Page.History
                    panel.state = state ?: JSONObject()
                }
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        setContent {
            val scope = rememberCoroutineScope()
            val panel = remember { Panel(scope) }
            LaunchedEffect(panel.mirror) {
                panel.mirror.zoom = getSharedPreferences("history", MODE_PRIVATE).getInt("zoom", 100).coerceIn(50, 200)
            }
            val sensitive = !paired || panel.encrypted || panel.page == Page.Devices
            SideEffect {
                if (sensitive) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
            val colors = if (isSystemInDarkTheme()) darkColorScheme(primary = Color(0xff81ddc9))
                else lightColorScheme(primary = Color(0xff006b5b), primaryContainer = Color(0xffb6f1e3))
            MaterialTheme(colorScheme = colors) {
                Surface(Modifier.fillMaxSize()) {
                    LaunchedEffect(Unit) { connect(panel) }
                    if (panelVisible && ready && paired) Observe(panel)
                    Column(Modifier.safeDrawingPadding().imePadding().padding(horizontal = 16.dp)) {
                        Row(Modifier.fillMaxWidth().padding(vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                            Text(if (!paired) "SyncClipboard" else panel.page.title,
                                style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
                            if (paired && ready) TextButton(onClick = {
                                panel.page = if (panel.page == Page.History) Page.Settings else Page.History
                            }) { Text(if (panel.page == Page.History) "设置" else "历史") }
                        }
                        if (!ready || panel.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
                        if (panelVisible && ready) {
                            if (!paired) Pairing(panel) { connect(panel, it) }
                            else {
                                if (panel.page != Page.History) BackHandler {
                                    panel.page = if (panel.page == Page.Settings) Page.History else Page.Settings
                                }
                                StatusLine(panel)
                                when (panel.page) {
                                    Page.History -> History(panel)
                                    Page.Settings -> Settings(panel)
                                    Page.Devices -> Devices(panel)
                                    Page.Vault -> VaultSettings(panel) { lock(panel) }
                                }
                            }
                        }
                        (panel.error ?: panel.mirror.message)?.let { message ->
                            fun clear() { panel.error = null; panel.mirror.message = null }
                            AlertDialog(onDismissRequest = ::clear, text = { Text(message) },
                                confirmButton = { TextButton(onClick = ::clear) { Text("知道了") } })
                        }
                    }
                }
            }
        }
    }

    @Composable private fun Observe(panel: Panel) {
        val mirror = panel.mirror
        LaunchedEffect(mirror) {
            actions.post("\"WindowShown\"").join()
            mirror.search()
            mirror.filter()
            while (isActive) {
                val json = withContext(Dispatchers.IO) { Native.uiPollPatch(30_000) }
                if (json == null) { delay(150); continue }
                if (json == "\"ShouldExit\"") break
                mirror.apply(JSONObject(json))
            }
        }
        LaunchedEffect(panel.refresh) {
            while (isActive) {
                withContext(Dispatchers.IO) { Native.status()?.let(::JSONObject) }?.let { panel.state = it }
                if (panel.admin && !panel.paused) {
                    val list = withContext(Dispatchers.IO) { control("VaultInfo") }
                        ?.optJSONObject("Vault")?.optJSONArray("pending_devices")
                    panel.pending = if (list == null) emptyList()
                        else List(list.length()) { list.getJSONObject(it).getString("device_id") }
                }
                delay(5000)
            }
        }
        LaunchedEffect(panel.mirror.online, panel.paused) {
            if (panel.paused) return@LaunchedEffect
            val caps = withContext(Dispatchers.IO) { control("Capabilities") }?.optJSONObject("Capabilities")
                ?: return@LaunchedEffect
            panel.caps = caps
            val options = caps.optJSONObject("fcm")?.let {
                PushOptions(it.optString("project_id"), it.optString("application_id"),
                    it.optString("api_key"), it.optString("gcm_sender_id"))
            }
            val server = withContext(Dispatchers.IO) { Engine.serverId() } ?: return@LaunchedEffect
            (application as? PushProvider)?.configurePush(server, options) { mode ->
                runOnUiThread { if (!isDestroyed) panel.push = mode }
            }
        }
    }
}

@Composable private fun StatusLine(panel: Panel) {
    val prefix = if (panel.encrypted) "加密空间" else "标准空间"
    val status = if (panel.paused) "已暂停" else panel.mirror.status
    Text("$prefix · $status", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.primary)
    if (panel.encrypted && panel.vault.optInt("key_epoch") == 0) {
        TextButton(onClick = { panel.page = Page.Vault }) {
            Text(if (panel.admin) "尚未生成内容密钥，前往初始化" else "等待管理员批准 · 查看本机指纹")
        }
    }
    val device = panel.pending.firstOrNull()
    if (device != null && !panel.paused) Card(Modifier.fillMaxWidth().padding(vertical = 6.dp)) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 6.dp)) {
            Text("有 ${panel.pending.size} 台设备申请加入，请与对方核对指纹")
            Text(device, style = MaterialTheme.typography.bodySmall)
            Row {
                TextButton(enabled = !panel.busy, onClick = {
                    panel.run("审批失败，请刷新后重试。", { control("VaultApprove", device) }) {
                        panel.pending = panel.pending - device
                    }
                }) { Text("指纹一致，批准") }
                TextButton(onClick = { panel.page = Page.Devices }) { Text("查看全部") }
            }
        }
    }
}

@Composable internal fun Toggle(title: String, value: Boolean, change: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(title, modifier = Modifier.weight(1f))
        Switch(value, change)
    }
}
