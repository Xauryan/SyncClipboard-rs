package dev.syncclip

import androidx.activity.compose.BackHandler
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.Animatable
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.grid.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.syncclip.uimain.R.string as S
import java.text.DateFormat
import java.util.Date
import kotlin.math.abs
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.collectLatest
import org.json.JSONArray
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.theme.MiuixTheme

internal fun JSONArray.hexId(): String = buildString {
    val alphabet = "0123456789abcdef"
    for (i in 0 until length()) {
        val number = getInt(i)
        append(alphabet[number ushr 4])
        append(alphabet[number and 15])
    }
}

internal enum class Filter(val title: Int) {
    All(S.all), Text(S.text), Image(S.image), File(S.file), Link(S.link), Starred(S.favorites), Trash(S.trash);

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
    val item = Item.parse(json)
    val hex = item.id
    val revision = json.getLong("record_rev")
    val time = json.optLong("accessed_at_ms")
    val starred = json.getBoolean("starred")
    val pinned = json.getBoolean("pinned")
    val deleted = json.getBoolean("deleted")
}

// The record revision at selection time protects cross-page batch edits.
internal class Mirror {
    val rows = mutableStateListOf<RowView>()
    val checked = mutableStateMapOf<String, RowView>()
    var selected by mutableStateOf<String?>(null)
    var query by mutableStateOf("")
    var category by mutableStateOf(Filter.All)
    var grid by mutableStateOf(false)
    var online by mutableStateOf(false)
    var failed by mutableStateOf(false)
    var revision by mutableLongStateOf(0L)
        private set
    var metadata by mutableStateOf(emptyMap<String, Item>())
        private set
    var cacheEpoch by mutableIntStateOf(0)
        private set

    fun invalidateCache() {
        metadata = emptyMap()
        cacheEpoch++
    }

    // Only the session owns this subscription. Tab recomposition neither drops
    // cached flags nor starts a fresh batch of serialized Describe requests.
    suspend fun observeMetadata(snapshot: (Int) -> JSONObject?) {
        snapshotFlow { revision to cacheEpoch }.collectLatest { (version, epoch) ->
            delay(150)
            if (rows.none { !it.item.text && !it.item.tree }) return@collectLatest
            val limit = rows.size.coerceIn(32, 200)
            val media = withContext(Dispatchers.IO) {
                snapshot(limit)?.recent()?.filterNot { it.text || it.tree }?.associateBy { it.id }
            }
            if (media != null && version == revision && epoch == cacheEpoch) metadata = media
        }
    }

    private var sequence = 0L
    fun send(name: String, payload: Any) {
        val json = JSONObject().put(name, payload).toString()
        actions.enqueue {
            if (!Native.uiSendAction(json)) withContext(Dispatchers.Main.immediate) { failed = true }
        }
    }
    fun search() = send("SetQuery", JSONObject().put("query_id", ++sequence).put("text", query))
    fun filter() = send("SetFilter", category.payload())
    fun choose(value: Filter) {
        if (value != Filter.Image) grid = false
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
        patch.optJSONObject("StatusUpdated")?.let { online = it.getBoolean("online") }
        patch.optJSONObject("CommandResult")?.let { if (!it.isNull("error")) failed = true }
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

@Composable internal fun History(panel: Panel, media: ItemActions) {
    val m = panel.mirror
    val zoom = panel.theme.zoom / 100f
    val grid = m.grid
    val scroll = rememberLazyGridState()
    val search = remember { TextFieldState(m.query) }
    val transfers = media.transfers
    LaunchedEffect(m.failed) {
        if (m.failed) { m.failed = false; panel.notify(S.history_error) }
    }
    LaunchedEffect(panel.paused) {
        if (panel.paused) { m.selected = null; media.preview = null; transfers.cancelAll() }
    }
    LaunchedEffect(search) {
        snapshotFlow { search.text.toString() }.collect { query ->
            if (m.query != query) {
                m.query = query
                m.selected = null
                m.checked.clear()
                m.search()
            }
        }
    }
    LaunchedEffect(grid, m.category, m.query) { scroll.scrollToItem(0) }
    LaunchedEffect(scroll, m) {
        snapshotFlow {
            val visible = scroll.layoutInfo.visibleItemsInfo.filter { it.index > 0 }
            (visible.firstOrNull()?.index?.minus(1) ?: 0) to visible.size
        }.collect { (first, count) ->
            m.send("ViewportChanged", JSONObject().put("first_index", first).put("visible_count", count))
        }
    }
    LazyVerticalGrid(if (grid) GridCells.Adaptive((128 * zoom).coerceAtLeast(104f).dp) else GridCells.Fixed(1),
        state = scroll, modifier = Modifier.fillMaxSize().imePadding(),
        verticalArrangement = Arrangement.spacedBy(8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp),
        contentPadding = PaddingValues(bottom = if (m.checked.isEmpty()) 16.dp else 92.dp)) {
        item(key = "header", span = { GridItemSpan(maxLineSpan) }) {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Hero(panel)
                Approvals(panel)
                Input(search, S.search, leading = { Icon(MiuixIcons.Search, null) }, trailing = {
                    if (search.text.isNotEmpty()) Tool(MiuixIcons.Clear, S.clear) { search.setTextAndPlaceCursorAtEnd("") }
                })
                Row(verticalAlignment = Alignment.CenterVertically) {
                    CompactRow(Modifier.weight(1f)) {
                        Filter.entries.filterNot { panel.encrypted && (it == Filter.Starred || it == Filter.Trash) }
                            .forEach { filter -> Chip(s(filter.title), selected = filter == m.category) { m.choose(filter) } }
                    }
                    Tool(if (grid) MiuixIcons.ListView else MiuixIcons.GridView, if (grid) S.list_view else S.grid) {
                        if (!grid) m.choose(Filter.Image)
                        m.grid = !grid
                    }
                }
            }
        }
        if (m.rows.isEmpty()) item(span = { GridItemSpan(maxLineSpan) }) {
            Column(Modifier.fillMaxWidth().padding(26.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                val filtered = m.category != Filter.All || m.query.isNotBlank()
                Icon(MiuixIcons.Notes, null, Modifier.size(52.dp), tint = MiuixTheme.colorScheme.onSurfaceVariantSummary)
                Hint(s(if (filtered) S.no_results else S.empty), Modifier.padding(10.dp))
                if (filtered) Action(S.clear_filters) {
                    search.setTextAndPlaceCursorAtEnd("")
                    m.choose(Filter.All)
                }
            }
        }
        items(m.rows, key = { it.hex }) { row ->
            HistoryCard(panel, media, row, m.metadata[row.hex] ?: row.item, zoom)
        }
    }
}

@Composable private fun timestamp(ms: Long): String {
    val minutes = (System.currentTimeMillis() - ms) / 60_000
    return when {
        minutes < 1 -> s(S.just_now)
        minutes < 60 -> s(S.minutes, minutes)
        else -> DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(ms))
    }
}

@Composable private fun HistoryCard(p: Panel, media: ItemActions, row: RowView, item: Item, zoom: Float) {
    val m = p.mirror
    val selected = row.hex in m.checked
    val choosing = m.checked.isNotEmpty()
    val grid = m.grid && item.image
    val ready = media.transfers.ready(item)
    val expanded = m.selected == row.hex && !p.paused
    val swipe = !choosing && !p.encrypted && !row.deleted && !p.paused
    val threshold = with(LocalDensity.current) { 76.dp.toPx() }
    var offset by remember(swipe) { mutableFloatStateOf(0f) }
    fun click() {
        when {
            choosing -> m.toggle(row)
            p.paused -> p.notify(S.manual_pause)
            item.image && ready -> media.preview = item
            grid -> media.transfers.download(item.id)
            else -> m.selected = if (expanded) null else row.hex
        }
    }
    val theme = MiuixTheme.colorScheme
    Box(Modifier.fillMaxWidth()) {
        if (abs(offset) >= 1f) Box(
            Modifier.matchParentSize().background(if (offset > 0) theme.primary else theme.error, RoundedCornerShape(16.dp))
                .padding(16.dp), contentAlignment = if (offset > 0) Alignment.CenterStart else Alignment.CenterEnd
        ) { Icon(if (offset > 0) MiuixIcons.Favorites else MiuixIcons.Delete, null, tint = Color.White) }
        Card(Modifier.fillMaxWidth().graphicsLayer { translationX = offset }
            .draggable(rememberDraggableState { offset = (offset + it).coerceIn(-threshold * 1.5f, threshold * 1.5f) },
                Orientation.Horizontal, enabled = swipe, onDragStopped = {
                    if (abs(offset) >= threshold) m.send(if (offset > 0) "ToggleStar" else "Delete", row.id)
                    Animatable(offset).animateTo(0f) { offset = value }
                }).animateContentSize(),
            colors = CardDefaults.defaultColors(if (selected) theme.tertiaryContainer else theme.surfaceContainer),
            insideMargin = PaddingValues(if (grid) 6.dp else 12.dp),
            onClick = ::click, onLongPress = if (p.encrypted) null else { { m.toggle(row) } }) {
            if (grid) {
                Box(Modifier.fillMaxWidth().aspectRatio(1f), contentAlignment = Alignment.Center) {
                    if (ready && !p.paused) Preview(item, Modifier.fillMaxSize())
                    else Icon(if (p.paused) MiuixIcons.Pause else MiuixIcons.CloudFill, null, Modifier.size(36.dp))
                    if (choosing) Checkbox(ToggleableState(selected), { m.toggle(row) }, Modifier.align(Alignment.TopStart))
                    Chip(sizeLabel(item.size), modifier = Modifier.align(Alignment.BottomEnd))
                }
                if (!ready && !p.paused) Download(item, media.transfers, compact = true)
            } else {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    if (choosing) Checkbox(ToggleableState(selected), { m.toggle(row) })
                    Icon(item.icon, s(item.title), Modifier.size(18.dp))
                    Text(item.name.ifBlank { s(item.title) }, Modifier.weight(1f).padding(horizontal = 6.dp),
                        fontSize = (15 * zoom).sp, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                    if (row.pinned) Icon(MiuixIcons.Pin, s(S.pin), Modifier.size(17.dp))
                    if (row.starred) Icon(MiuixIcons.FavoritesFill, s(S.favorites), Modifier.size(17.dp), tint = theme.primary)
                    Hint(timestamp(row.time))
                }
                if (item.text) {
                    val text by produceState<String?>(null, expanded, item.id) {
                        value = if (expanded) withContext(Dispatchers.IO) { Native.readItemText(item.id) } else null
                        if (expanded && value == null) p.notify(S.media_error)
                    }
                    @Composable fun Body() {
                        Text(if (expanded) text ?: item.preview else item.preview, Modifier.padding(vertical = 6.dp),
                            fontSize = (15 * zoom).sp, lineHeight = (21 * zoom).sp,
                            maxLines = if (expanded) Int.MAX_VALUE else 3, overflow = TextOverflow.Ellipsis)
                    }
                    if (expanded) SelectionContainer { Body() } else Body()
                } else if (item.tree) Hint(s(S.tree_hint))
                else if (!p.paused && item.image && ready)
                    Preview(item, Modifier.padding(top = 6.dp).size((64 * zoom).dp))
                if (!ready && !item.tree && !p.paused) Download(item, media.transfers)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Hint(sizeLabel(item.size), Modifier.weight(1f))
                    if (ready && !item.tree && !choosing && !p.paused) {
                        Tool(MiuixIcons.Copy, S.copy, !media.busy) { media.perform(item, S.copy) }
                        Tool(MiuixIcons.Share, S.share, !media.busy) { media.perform(item, S.share) }
                    }
                    if (!p.encrypted && !choosing) {
                        if (!row.deleted) Tool(if (row.pinned) MiuixIcons.Unpin else MiuixIcons.Pin,
                            if (row.pinned) S.unpin else S.pin) { m.send("TogglePin", row.id) }
                        else Action(S.restore) { m.send("Restore", row.id) }
                    }
                }
                if (expanded && !p.encrypted && !row.deleted) Action(S.activate) {
                    m.send("Activate", JSONObject().put("item_id", row.id).put("plain_text_only", false))
                }
                if (expanded && (!item.text || item.link) && !item.tree && ready) ItemBar(item, media)
            }
        }
    }
}

@Composable internal fun BatchBar(panel: Panel) {
    val m = panel.mirror
    val selected = m.checked.values.toList()
    var purge by remember { mutableStateOf(false) }
    BackHandler { m.checked.clear() }
    fun submit(field: String, value: Boolean = true) {
        panel.run(S.history_error, {
            val ids = JSONArray(selected.map { it.id })
            if (field == "purge") control("PurgeItems", ids)?.let { selected.size }
            else control("BatchPatch", JSONObject().put("item_ids", ids)
                .put("record_revs", JSONArray(selected.map { it.revision }))
                .put("patch", JSONObject().put(field, value)))?.getInt("BatchUpdated")
        }) { count ->
            selected.take(count).forEach { m.checked.remove(it.hex) }
            if (count < selected.size) panel.notify(S.partial_batch, count)
        }
    }
    FloatingToolbar {
        CompactRow {
            Hint(s(S.selection_count, selected.size))
            if (m.category == Filter.Trash) {
                Action(S.restore) { submit("deleted", false) }
                if (panel.caps?.optBoolean("can_purge") == true) Action(S.purge) {
                    if (selected.size > 100) panel.notify(S.too_many) else purge = true
                }
            } else {
                val star = !selected.all { it.starred }
                val pin = !selected.all { it.pinned }
                Tool(if (star) MiuixIcons.Favorites else MiuixIcons.FavoritesFill,
                    if (star) S.favorites else S.unstar) { submit("starred", star) }
                Tool(if (pin) MiuixIcons.Pin else MiuixIcons.Unpin, if (pin) S.pin else S.unpin) { submit("pinned", pin) }
                Tool(MiuixIcons.Delete, S.delete) { submit("deleted") }
            }
            Tool(MiuixIcons.Close, S.close) { m.checked.clear() }
        }
    }
    if (purge) Confirm(s(S.purge_title, selected.size), s(S.purge_info), { purge = false }) {
        purge = false
        submit("purge")
    }
}
