package dev.syncclip

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.distinctUntilChanged
import org.json.JSONArray
import org.json.JSONObject

// All activity instances share the engine. Queue even the final hide across
// recreation. Blocking patch reception must stay off this serial dispatcher.
internal class UiActions(private val dispatch: (String) -> Unit) {
    @OptIn(ExperimentalCoroutinesApi::class)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO.limitedParallelism(1))
    fun enqueue(operation: () -> Unit) = scope.launch { operation() }
    fun post(json: String) = enqueue { dispatch(json) }
}
private val actions = UiActions { Native.uiSendAction(it) }

class MainActivity : ComponentActivity() {
    private var panelVisible by mutableStateOf(false)
    override fun onStart() { super.onStart(); panelVisible = true }
    override fun onStop() {
        panelVisible = false
        if (paired) actions.post("\"WindowHidden\"")
        super.onStop()
    }

    // Only the UI action queue touches this lease, including late completions
    // during a configuration change. Hide is dispatched before final release.
    private var lease: EngineLifecycle.Lease? = null
    private var paired by mutableStateOf(false)

    private fun connect(invitation: String = "", complete: (Boolean) -> Unit) {
        actions.enqueue {
            if (lease == null) lease = Engine.acquire(applicationContext, invitation)
            val connected = lease != null
            runOnUiThread {
                if (!isDestroyed) {
                    paired = connected
                    complete(connected)
                }
            }
        }
    }

    override fun onDestroy() {
        actions.enqueue {
            lease?.close()
            lease = null
        }
        super.onDestroy()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()) {
                Surface(Modifier.fillMaxSize()) {
                    var ready by remember { mutableStateOf(false) }
                    var settings by remember { mutableStateOf(false) }
                    val mirror = remember { Mirror() }
                    var capability by remember { mutableStateOf("后台监听未启动") }
                    DisposableEffect(Unit) {
                        val unsubscribe = SyncForegroundService.observe { capability = it }
                        onDispose { unsubscribe() }
                    }
                    LaunchedEffect(Unit) { connect { ready = true } }
                    LaunchedEffect(panelVisible, paired) {
                        if (!panelVisible || !paired) return@LaunchedEffect
                        actions.post("\"WindowShown\"").join()
                        mirror.search()
                        while (isActive) {
                            val json = withContext(Dispatchers.IO) { Native.uiPollPatch(30_000) }
                            if (json == null) { delay(150); continue }
                            if (json == "\"ShouldExit\"") break
                            mirror.apply(JSONObject(json))
                        }
                    }
                    Column(Modifier.safeDrawingPadding().imePadding().padding(horizontal = 18.dp)) {
                        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.fillMaxWidth()) {
                            Text(if (settings || !paired) "同步设置" else "剪贴板", style = MaterialTheme.typography.headlineMedium,
                                modifier = Modifier.weight(1f).padding(vertical = 18.dp))
                            if (paired) TextButton(onClick = { settings = !settings }) {
                                Text(if (settings) "历史" else "设置")
                            }
                        }
                        if (paired) Text("${mirror.status} · $capability", color = MaterialTheme.colorScheme.primary)
                        when {
                            !ready -> LinearProgressIndicator(Modifier.fillMaxWidth())
                            !paired -> Pairing { uri ->
                                ready = false
                                connect(uri) { success ->
                                    ready = true
                                    if (!success) mirror.message = "配对失败，请检查邀请链接和网络"
                                }
                            }
                            settings -> {
                                BackHandler { settings = false }
                                Settings()
                            }
                            else -> History(mirror)
                        }
                        mirror.message?.let { message ->
                            AlertDialog(onDismissRequest = { mirror.message = null }, text = { Text(message) },
                                confirmButton = { TextButton(onClick = { mirror.message = null }) { Text("知道了") } })
                        }
                    }
                }
            }
        }
    }

    @Composable private fun Pairing(pair: (String) -> Unit) {
        var uri by remember { mutableStateOf("") }
        Text("将另一台设备生成的一次性邀请链接粘贴到下方。")
        OutlinedTextField(uri, { uri = it }, Modifier.fillMaxWidth().padding(vertical = 16.dp),
            label = { Text("配对邀请") }, singleLine = true, visualTransformation = PasswordVisualTransformation())
        Button(onClick = { pair(uri.trim()); uri = "" }, enabled = uri.isNotBlank()) { Text("配对此设备") }
    }

    @Composable private fun Settings() {
        var root by remember { mutableStateOf(false) }
        var message by remember { mutableStateOf("") }
        fun startSync(notifications: Boolean) {
            startForegroundService(Intent(this@MainActivity, SyncForegroundService::class.java).putExtra("root", root))
            message = if (notifications) "" else "通知权限未开启，可在此查看同步状态"
        }
        val notificationPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
            granted -> startSync(granted)
        }
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Text("后台同步", style = MaterialTheme.typography.titleLarge)
            Text("启用后会向已配对设备同步本用户的剪贴板。锁定的敏感内容会跳过。仅在你信任的设备上授权。")
            Row(verticalAlignment = Alignment.CenterVertically) {
                Switch(root, { root = it })
                Text("允许本次启动申请 Root", Modifier.padding(start = 12.dp))
            }
            OutlinedButton(onClick = {
                message = if (ShizukuBackend.requestPermission()) "授权完成后请启动同步" else "请先启动 Shizuku"
            }) { Text("申请 Shizuku 权限") }
            Text("优先使用已允许的 Root，其次使用已授权的 Shizuku。没有特权时，可使用磁贴、桌面小组件、系统分享或选中文本。")
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Button(onClick = {
                    if (Build.VERSION.SDK_INT >= 33 &&
                        checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                        notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
                    } else startSync(true)
                }) { Text("启动同步") }
                OutlinedButton(onClick = {
                    stopService(Intent(this@MainActivity, SyncForegroundService::class.java))
                    message = ""
                }) { Text("停止同步") }
            }
            if (message.isNotBlank()) Text(message)
        }
    }

    @Composable private fun ColumnScope.History(mirror: Mirror) {
        val list = rememberLazyListState()
        val scope = rememberCoroutineScope()
        LaunchedEffect(list) {
            snapshotFlow { list.firstVisibleItemIndex to list.layoutInfo.visibleItemsInfo.size }
                .distinctUntilChanged().collect { (first, count) ->
                    mirror.send("ViewportChanged", JSONObject().put("first_index", first).put("visible_count", count))
                }
        }
        OutlinedTextField(mirror.query, { mirror.query = it; mirror.search() },
            Modifier.fillMaxWidth().padding(vertical = 12.dp), singleLine = true, label = { Text("搜索历史") })
        LazyColumn(state = list, modifier = Modifier.weight(1f)) {
            items(mirror.rows, key = { it.id.toString() }) { row ->
                ListItem(modifier = Modifier.clickable {
                    mirror.selected = row.id.toString()
                    mirror.send("Select", row.id)
                }, headlineContent = { Text(row.title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                    supportingContent = { Text(row.preview, maxLines = 3, overflow = TextOverflow.Ellipsis) },
                    trailingContent = { Text(row.badges) })
                HorizontalDivider()
            }
            if (mirror.rows.isEmpty()) item { Text("暂无匹配的记录", Modifier.padding(vertical = 24.dp)) }
        }
        mirror.rows.firstOrNull { it.id.toString() == mirror.selected }?.let { row ->
            BackHandler { mirror.selected = null }
            Card(Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
                Column(Modifier.padding(14.dp)) {
                    SelectionContainer {
                        Text(row.preview, Modifier.heightIn(max = 128.dp).verticalScroll(rememberScrollState()))
                    }
                    Row {
                        TextButton(onClick = { mirror.send("ToggleStar", row.id) }) { Text("星标") }
                        TextButton(onClick = { mirror.send("TogglePin", row.id) }) { Text("置顶") }
                        TextButton(onClick = {
                            mirror.send("Activate", JSONObject().put("item_id", row.id).put("plain_text_only", false))
                        }) { Text("激活") }
                        TextButton(onClick = {
                            scope.launch {
                                val uri = withContext(Dispatchers.IO) { ExportProvider.export(applicationContext, row.hex) }
                                if (uri == null) { mirror.message = "暂时无法导出此条目"; return@launch }
                                startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).apply {
                                    type = "application/octet-stream"
                                    putExtra(Intent.EXTRA_STREAM, uri)
                                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                                }, "分享副本"))
                            }
                        }) { Text("分享") }
                    }
                }
            }
        }
    }
}

// Only the native row mirror and transient interaction state live here.
// The Rust session owns query generation, cursors, ordering and mutations.
private class RowView(json: JSONObject) {
    val id: JSONArray = json.getJSONArray("item_id")
    val hex get() = (0 until id.length()).joinToString("") { "%02x".format(id.getInt(it)) }
    val preview: String = json.getString("preview")
    val title: String = if (!json.isNull("title")) json.getString("title") else when (json.getString("kind")) {
        "Image" -> "图片"
        "File" -> "文件"
        else -> "文本"
    }
    val badges = (if (json.getBoolean("pinned")) "↑ " else "") + (if (json.getBoolean("starred")) "★" else "")
}

private class Mirror {
    val rows = mutableStateListOf<RowView>()
    var selected by mutableStateOf<String?>(null)
    var query by mutableStateOf("")
    var status by mutableStateOf("正在连接…")
    var message by mutableStateOf<String?>(null)
    private var revision = 0L
    private var sequence = 0L
    fun send(name: String, payload: Any) {
        actions.post(JSONObject().put(name, payload).toString())
    }
    fun search() = send("SetQuery", JSONObject().put("query_id", ++sequence).put("text", query))
    private fun append(data: JSONArray) {
        for (i in 0 until data.length()) rows.add(RowView(data.getJSONObject(i)))
    }

    fun apply(patch: JSONObject) {
        patch.optJSONObject("StatusUpdated")?.let {
            status = (if (it.getBoolean("online")) "已连接" else "离线") + " · 待同步 " + it.getLong("pending")
        }
        patch.optJSONObject("CommandResult")?.let { if (!it.isNull("error")) message = it.getString("error") }
        patch.optJSONObject("ResetSnapshot")?.let {
            revision = it.getLong("revision")
            rows.clear()
            append(it.getJSONArray("rows"))
        }
        patch.optJSONObject("ApplyPatch")?.let {
            if (revision != it.getLong("base_revision")) {
                actions.post("\"RevisionMismatch\"")
                return
            }
            val ops = it.getJSONArray("ops")
            for (i in 0 until ops.length()) append(ops.getJSONObject(i).getJSONObject("Append").getJSONArray("rows"))
            revision = it.getLong("new_revision")
        }
    }
}
