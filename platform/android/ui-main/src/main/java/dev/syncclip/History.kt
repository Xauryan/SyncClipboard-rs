package dev.syncclip

import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.*
import org.json.JSONArray
import org.json.JSONObject

internal fun JSONArray.hexId(): String = buildString {
    val alphabet = "0123456789abcdef"
    for (i in 0 until length()) {
        val number = getInt(i)
        append(alphabet[number ushr 4])
        append(alphabet[number and 15])
    }
}

internal enum class Filter(val title: String) {
    All("全部"), Text("文本"), Image("图片"), File("文件"), Link("链接"), Starred("星标"), Trash("回收站");

    fun payload(): JSONObject = when (this) {
        Text, Image, File -> JSONObject().put("kind", name)
        Link -> JSONObject().put("link_only", true)
        Starred -> JSONObject().put("starred", true)
        Trash -> JSONObject().put("deleted", true)
        All -> JSONObject()
    }
}

internal class RowView(json: JSONObject) {
    val id: JSONArray = json.getJSONArray("item_id")
    val hex = id.hexId()
    val revision = json.getLong("record_rev")
    val preview = json.getString("preview")
    val image = json.getString("kind") == "Image"
    val tree = json.optBoolean("is_tree")
    val title = if (!json.isNull("title")) json.getString("title") else when (json.getString("kind")) {
        "Image" -> "图片"
        "File" -> if (tree) "文件夹" else "文件"
        else -> if (json.optBoolean("is_link")) "链接" else "文本"
    }
    val starred = json.getBoolean("starred")
    val pinned = json.getBoolean("pinned")
    val deleted = json.getBoolean("deleted")
    val badges = (if (pinned) "↑ " else "") + (if (starred) "★" else "")
}

// Rust owns the cursor. Selection retains the revision as seen, even if
// a later page or a background refresh changes the currently visible rows.
internal class Mirror {
    val rows = mutableStateListOf<RowView>()
    val checked = mutableStateMapOf<String, RowView>()
    var selected by mutableStateOf<String?>(null)
    var query by mutableStateOf("")
    var category by mutableStateOf(Filter.All)
    var grid by mutableStateOf(false)
    var online by mutableStateOf(false)
    var status by mutableStateOf("正在连接…")
    var message by mutableStateOf<String?>(null)
    var zoom by mutableIntStateOf(100)
    private var revision = 0L
    private var sequence = 0L
    fun send(name: String, payload: Any) {
        val json = JSONObject().put(name, payload).toString()
        actions.enqueue {
            if (!Native.uiSendAction(json)) withContext(Dispatchers.Main.immediate) {
                message = "历史会话已关闭或繁忙，请重新打开。"
            }
        }
    }
    fun search() = send("SetQuery", JSONObject().put("query_id", ++sequence).put("text", query))
    fun filter() = send("SetFilter", category.payload())
    fun choose(value: Filter) {
        if (category == value) return
        checked.clear()
        selected = null
        category = value
        filter()
    }
    fun toggle(row: RowView) {
        selected = null
        if (checked.remove(row.hex) == null) checked[row.hex] = row
    }

    private fun append(data: JSONArray) {
        for (i in 0 until data.length()) rows.add(RowView(data.getJSONObject(i)))
    }

    fun apply(patch: JSONObject) {
        patch.optJSONObject("StatusUpdated")?.let {
            online = it.getBoolean("online")
            status = (if (online) "已连接" else "离线") + " · 待同步 " + it.getLong("pending")
        }
        patch.optJSONObject("CommandResult")?.let { if (!it.isNull("error")) message = it.getString("error") }
        patch.optJSONObject("ResetSnapshot")?.let {
            revision = it.getLong("revision")
            rows.clear()
            append(it.getJSONArray("rows"))
        }
        patch.optJSONObject("ApplyPatch")?.let {
            if (revision != it.getLong("base_revision")) { actions.post("\"RevisionMismatch\""); return }
            val ops = it.getJSONArray("ops")
            for (i in 0 until ops.length()) append(ops.getJSONObject(i).getJSONObject("Append").getJSONArray("rows"))
            revision = it.getLong("new_revision")
        }
    }
}

@Composable internal fun ColumnScope.History(panel: Panel) {
    val mirror = panel.mirror
    val zoom = mirror.zoom / 100f
    val grid = mirror.grid && mirror.category == Filter.Image
    val list = rememberLazyListState()
    val tiles = rememberLazyGridState()
    LaunchedEffect(grid, mirror.category, mirror.query) {
        if (grid) tiles.scrollToItem(0) else list.scrollToItem(0)
        snapshotFlow {
            if (grid) tiles.firstVisibleItemIndex to tiles.layoutInfo.visibleItemsInfo.size
            else list.firstVisibleItemIndex to list.layoutInfo.visibleItemsInfo.size
        }.collect { (first, count) ->
            mirror.send("ViewportChanged", JSONObject().put("first_index", first).put("visible_count", count))
        }
    }

    OutlinedTextField(mirror.query, {
        mirror.query = it
        mirror.selected = null
        mirror.checked.clear()
        mirror.search()
    }, Modifier.fillMaxWidth().padding(top = 8.dp), singleLine = true, label = { Text("搜索历史") })
    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Filter.entries.filterNot { panel.encrypted && it in listOf(Filter.Starred, Filter.Trash) }.forEach { filter ->
            FilterChip(selected = mirror.category == filter, onClick = { mirror.choose(filter) },
                label = { Text(filter.title) })
        }
    }
    if (mirror.category == Filter.Image) {
        TextButton(onClick = { mirror.grid = !mirror.grid }) { Text(if (grid) "切换列表" else "切换图片网格") }
    }
    if (mirror.checked.isNotEmpty()) BatchBar(panel)
    fun select(row: RowView) {
        if (mirror.checked.isNotEmpty()) mirror.toggle(row)
        else {
            mirror.selected = row.hex
            mirror.send("Select", row.id)
        }
    }
    @Composable fun tile(row: RowView) = Modifier.fillMaxWidth()
        .background(if (row.hex in mirror.checked || row.hex == mirror.selected)
            MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surface)
        .combinedClickable(onClick = { select(row) }, onLongClick = if (panel.encrypted) null else { { mirror.toggle(row) } })

    if (mirror.rows.isEmpty()) {
        Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) { Text("暂无匹配的记录") }
    } else if (grid) {
        LazyVerticalGrid(columns = GridCells.Adaptive((116 * zoom).dp), state = tiles,
            horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(6.dp),
            modifier = Modifier.weight(1f)) {
            items(mirror.rows, key = { it.hex }) { row ->
                Box(tile(row).aspectRatio(1f).padding(5.dp)) {
                    Preview(row, Modifier.fillMaxSize(), 512)
                    val mark = if (row.hex in mirror.checked) "✓" else row.badges
                    if (mark.isNotBlank()) Surface(shape = MaterialTheme.shapes.small) {
                        Text(mark, Modifier.padding(4.dp))
                    }
                }
            }
        }
    } else {
        LazyColumn(state = list, modifier = Modifier.weight(1f)) {
            items(mirror.rows, key = { it.hex }) { row ->
                Row(tile(row).padding(vertical = 12.dp, horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    if (row.image) Preview(row, Modifier.size((60 * zoom).dp), 256)
                    Column(Modifier.weight(1f)) {
                        Text(row.title, fontSize = (15 * zoom).sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Text(row.preview, fontSize = (14 * zoom).sp, lineHeight = (20 * zoom).sp,
                            maxLines = 3, overflow = TextOverflow.Ellipsis, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                    if (mirror.checked.isNotEmpty()) Checkbox(row.hex in mirror.checked, { mirror.toggle(row) })
                    else Text(row.badges, color = MaterialTheme.colorScheme.primary)
                }
                HorizontalDivider()
            }
        }
    }
    mirror.rows.firstOrNull { it.hex == mirror.selected }?.let { Details(panel, it) }
}

@Composable private fun Details(panel: Panel, row: RowView) {
    val context = LocalContext.current
    val mirror = panel.mirror
    BackHandler { mirror.selected = null }
    Card(Modifier.fillMaxWidth().padding(vertical = 6.dp)) {
        Column(Modifier.padding(12.dp)) {
            if (row.image) Preview(row, Modifier.heightIn(max = 200.dp).fillMaxWidth(), 1024)
            else SelectionContainer {
                Text(row.preview, Modifier.heightIn(max = 112.dp).verticalScroll(rememberScrollState()))
            }
            Row(Modifier.horizontalScroll(rememberScrollState())) {
                if (!panel.encrypted) {
                    TextButton(onClick = { mirror.toggle(row) }) { Text("多选") }
                    if (!row.deleted) {
                        TextButton(onClick = { mirror.send("ToggleStar", row.id) }) { Text(if (row.starred) "取消星标" else "星标") }
                        TextButton(onClick = { mirror.send("TogglePin", row.id) }) { Text(if (row.pinned) "取消置顶" else "置顶") }
                        TextButton(onClick = {
                            mirror.send("Activate", JSONObject().put("item_id", row.id).put("plain_text_only", false))
                        }) { Text("激活") }
                    }
                    TextButton(onClick = { mirror.send(if (row.deleted) "Restore" else "Delete", row.id) }) {
                        Text(if (row.deleted) "恢复" else "删除")
                    }
                }
                if (!row.tree) TextButton(enabled = !panel.busy, onClick = {
                    panel.run("暂时无法导出此条目", { ExportProvider.export(context, row.hex) }) { uri ->
                        context.startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).apply {
                            type = if (row.image) "image/*" else "application/octet-stream"
                            putExtra(Intent.EXTRA_STREAM, uri)
                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                        }, "分享副本"))
                    }
                }) { Text("分享副本") }
                TextButton(onClick = { mirror.selected = null }) { Text("收起") }
            }
        }
    }
}

@Composable private fun BatchBar(panel: Panel) {
    val mirror = panel.mirror
    val selected = mirror.checked.values.toList()
    var purge by remember { mutableStateOf(false) }
    BackHandler { mirror.checked.clear() }
    fun submit(field: String, value: Boolean = true) {
        val permanent = field == "purge"
        panel.run("批量操作失败。请检查网络，或刷新后重新选择有变化的记录。", {
            val ids = JSONArray(selected.map { it.id })
            if (permanent) control("PurgeItems", ids)?.let { selected.size }
            else control("BatchPatch", JSONObject().put("item_ids", ids)
                .put("record_revs", JSONArray(selected.map { it.revision }))
                .put("patch", JSONObject().put(field, value)))?.getInt("BatchUpdated")
        }) { count ->
            selected.take(count).forEach { mirror.checked.remove(it.hex) }
            if (count < selected.size) panel.error = "已完成 $count 条。其余条目发生冲突或连接中断，请刷新后重试。"
        }
    }
    Row(Modifier.horizontalScroll(rememberScrollState()), verticalAlignment = Alignment.CenterVertically) {
        TextButton(onClick = { mirror.checked.clear() }) { Text("取消 (${selected.size})") }
        if (mirror.category == Filter.Trash) {
            TextButton(onClick = { submit("deleted", false) }) { Text("恢复") }
            if (panel.caps?.optBoolean("can_purge") == true) TextButton(onClick = {
                if (selected.size > 100) panel.error = "每次最多永久删除 100 条，请减少选择。" else purge = true
            }) { Text("永久删除", color = MaterialTheme.colorScheme.error) }
        } else {
            val star = !selected.all { it.starred }
            val pin = !selected.all { it.pinned }
            TextButton(onClick = { submit("starred", star) }) { Text(if (star) "星标" else "取消星标") }
            TextButton(onClick = { submit("pinned", pin) }) { Text(if (pin) "置顶" else "取消置顶") }
            TextButton(onClick = { submit("deleted") }) { Text("删除") }
        }
    }
    if (purge) Confirm("永久删除 ${selected.size} 条记录？", "此操作将同步到其他设备，且无法撤销。",
        { purge = false }) { purge = false; submit("purge") }
}

// One decode at a time bounds peak allocations for large shared photos.
// There is no image loader or plaintext disk cache.
@OptIn(ExperimentalCoroutinesApi::class)
private val decoder = Dispatchers.IO.limitedParallelism(1)

internal fun sampleSize(width: Int, height: Int, bound: Int): Int {
    var sample = 1
    while (maxOf(width, height) / sample > bound) sample *= 2
    return sample
}

@Composable private fun Preview(row: RowView, modifier: Modifier, bound: Int) {
    var loading by remember(row.hex, bound) { mutableStateOf(true) }
    val bitmap by produceState<Bitmap?>(null, row.hex, bound) {
        value = withContext(decoder) {
            val bytes = Native.imageBytes(row.hex) ?: return@withContext null
            try {
                val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
                options.inJustDecodeBounds = false
                options.inSampleSize = sampleSize(options.outWidth, options.outHeight, bound)
                BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
            } finally { bytes.fill(0) }
        }
        loading = false
    }
    bitmap?.let { Image(it.asImageBitmap(), "图片预览", modifier, contentScale = ContentScale.Fit) }
        ?: Box(modifier, contentAlignment = Alignment.Center) {
            if (loading) CircularProgressIndicator(Modifier.size(24.dp))
            else Text("预览不可用", style = MaterialTheme.typography.labelSmall)
        }
}
