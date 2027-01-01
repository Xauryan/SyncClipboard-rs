package dev.syncclip

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.net.Uri
import android.os.Build
import android.webkit.MimeTypeMap
import androidx.core.graphics.scale
import androidx.core.net.toUri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.SecureFlagPolicy
import dev.syncclip.uimain.R.string as S
import kotlinx.coroutines.*
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.theme.MiuixTheme

internal data class Item(
    val id: String, val kind: String, val size: Long, val preview: String, val name: String,
    val mime: String, val cached: Boolean, val tree: Boolean, val link: Boolean
) {
    override fun toString() = "Item(redacted)"
    val image get() = kind == "image"
    val text get() = kind == "text"
    val title get() = when {
        tree -> S.folder
        image -> S.image
        link -> S.link
        text -> S.text
        else -> S.file
    }
    val icon get() = when {
        tree -> MiuixIcons.Folder
        image -> MiuixIcons.Image
        link -> MiuixIcons.Link
        text -> MiuixIcons.Notes
        else -> MiuixIcons.File
    }

    companion object {
        fun parse(row: JSONObject): Item {
            val preview = row.optString("preview")
            val id = row.optJSONArray("item_id")?.hexId() ?: row.getString("item_id")
            return Item(id, row.getString("kind").lowercase(), row.optLong("size_bytes"), preview,
                listOf("name", "title").firstNotNullOfOrNull { if (row.isNull(it)) null else row.getString(it) }.orEmpty(),
                row.optString("mime"), row.optBoolean("cached"), row.optBoolean("is_tree"),
                row.optBoolean("is_link") || preview.startsWith("https://") || preview.startsWith("http://"))
        }
    }
}

internal fun JSONObject.recent(): List<Item> {
    val items = getJSONArray("RecentItems")
    return List(items.length()) { Item.parse(items.getJSONObject(it)) }.distinctBy { it.id }
}

internal data class Progress(val received: Long = 0, val total: Long = 0, val failed: Boolean = false, val cancelled: Boolean = false) {
    val fraction get() = if (total > 0) (received.toDouble() / total).toFloat().coerceIn(0f, 1f) else null
}

// The job belongs to the surface, never to a recycled LazyColumn cell. A native
// handle is released exactly once, by consuming its terminal state or cancelling.
internal class Transfers(
    private val scope: CoroutineScope,
    private val active: () -> Boolean,
    private val startFetch: (String) -> Long = { Native.startMediaFetch(it) },
    private val waitFetch: (Long) -> String? = { Native.waitMediaFetch(it, 200) },
    private val cancelFetch: (Long) -> Unit = { Native.cancelMediaFetch(it) }
) {
    private val jobs = mutableMapOf<String, Job>()
    val progress = mutableStateMapOf<String, Progress>()
    val downloaded = mutableStateMapOf<String, Boolean>()
    fun ready(item: Item) = item.text || item.cached || downloaded[item.id] == true
    fun cancel(id: String) { jobs[id]?.cancel() }
    fun cancelAll() { jobs.values.toList().forEach(Job::cancel) }

    fun download(id: String) {
        if (id in jobs || !active()) return
        progress[id] = Progress()
        val job = scope.launch(start = CoroutineStart.LAZY) {
            var handle = 0L
            var cancelled = false
            try {
                withContext(Dispatchers.IO) { if (active()) handle = startFetch(id) }
                while (handle > 0 && isActive && active()) {
                    val result = withContext(Dispatchers.IO) {
                        waitFetch(handle)?.let(::JSONObject)?.also {
                            // The JNI wait already consumed a terminal handle, even if
                            // dispatch back to the UI is cancelled before it resumes.
                            if (it.getString("state") != "running") handle = 0
                        }
                    } ?: break
                    when (result.getString("state")) {
                        "running" -> progress[id] = Progress(result.optLong("received_bytes"), result.optLong("total_bytes"))
                        "complete" -> if (active()) downloaded[id] = true
                        "cancelled" -> cancelled = true
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                DiagLog.record(DiagLog.Module.MEDIA, DiagLog.Level.WARN, DiagLog.Event.FAILED)
            } finally {
                try {
                    if (handle > 0) withContext(NonCancellable + Dispatchers.IO) { cancelFetch(handle) }
                } finally {
                    // Dispatch back from IO can itself throw cancellation. Always
                    // retire the UI job as well, so the same item can be retried.
                    jobs.remove(id)
                    if (id in downloaded) progress.remove(id)
                    else if (cancelled || !isActive) progress[id] = Progress(cancelled = true)
                    else progress[id] = Progress(failed = true)
                }
            }
        }
        jobs[id] = job
        job.start()
    }
}

@Composable internal fun Download(item: Item, transfers: Transfers, compact: Boolean = false) {
    val progress = transfers.progress[item.id]
    if (progress == null || progress.failed || progress.cancelled) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (!compact) {
                Icon(MiuixIcons.CloudFill, null, tint = MiuixTheme.colorScheme.primary)
                Hint(s(when {
                    progress == null -> S.download_hint
                    progress.cancelled -> S.cancelled
                    else -> S.download_error
                }),
                    Modifier.weight(1f).padding(horizontal = 6.dp), error = progress?.failed == true)
            }
            Action(if (progress == null) S.download else S.retry, primary = true) { transfers.download(item.id) }
        }
    } else {
        val fraction = progress.fraction
        LinearProgressIndicator(Modifier.fillMaxWidth(), progress = fraction)
        Row(verticalAlignment = Alignment.CenterVertically) {
            val pct = fraction?.let { "${(it * 100).toInt()}%" }
            Hint(when {
                pct == null -> sizeLabel(progress.received)
                compact -> pct
                else -> "$pct · ${sizeLabel(progress.received)} / ${sizeLabel(progress.total)}"
            },
                Modifier.weight(1f))
            Tool(MiuixIcons.Close, S.cancel) { transfers.cancel(item.id) }
        }
    }
}

internal fun Context.writeClip(value: Any, encrypted: Boolean) {
    val clip = when (value) {
        is Uri -> ExportProvider.clipboardData(this, value, encrypted)
        is String -> ClipData.newPlainText("dev.syncclip.remote", value).let {
            if (encrypted) ExportProvider.markSensitive(it) else it
        }
        else -> error("Invalid clipboard type")
    }
    getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
}

internal class ItemActions(
    val activity: Activity, private val scope: CoroutineScope, val encrypted: Boolean,
    val active: () -> Boolean, val notify: (Int) -> Unit,
    private val onExternalLaunch: () -> Unit = {}, private val copied: () -> Unit
) {
    val transfers = Transfers(scope, active)
    var preview by mutableStateOf<Item?>(null)
    var saveRequest by mutableStateOf<Item?>(null)
    var busy by mutableStateOf(false)

    private fun launchExternal(intent: Intent) {
        activity.startActivity(intent)
        onExternalLaunch()
    }

    fun perform(item: Item, action: Int, destination: Uri? = null) {
        if (!active() || busy) return
        busy = true
        scope.launch {
            try {
                val value = withContext(Dispatchers.IO) {
                    check(active())
                    when {
                        action == S.save && destination != null -> {
                            val resolver = activity.contentResolver
                            val ok = runCatching { resolver.openFileDescriptor(destination, "w")?.use {
                                Native.exportBlobToFd(item.id, it.detachFd())
                            } }.getOrNull()
                            if (ok != true) { resolver.delete(destination, null, null); error("export") }
                            destination
                        }
                        action == S.save -> MediaStoreSaver.save(activity, item.id, item.exportName())
                        item.text -> Native.readItemText(item.id)
                        else -> ExportProvider.export(activity, item.id)
                    } ?: error("unavailable")
                }
                check(active() && !activity.isDestroyed)
                val type = if (item.text) "text/plain" else if (item.image) item.mime.ifBlank { "image/*" }
                    else MimeTypeMap.getSingleton().getMimeTypeFromExtension(item.name.substringAfterLast('.').lowercase())
                        ?: "application/octet-stream"
                when (action) {
                    S.save -> notify(S.saved)
                    S.copy -> {
                        activity.writeClip(value, encrypted)
                        copied()
                    }
                    S.share -> launchExternal(Intent.createChooser(Intent(Intent.ACTION_SEND).apply {
                        this.type = type
                        if (value is String) putExtra(Intent.EXTRA_TEXT, value)
                        else {
                            putExtra(Intent.EXTRA_STREAM, value as Uri)
                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                        }
                    }, null))
                    S.open -> launchExternal(Intent(Intent.ACTION_VIEW).apply {
                        if (value is String) {
                            data = value.trim().toUri().also { require(it.scheme in listOf("http", "https")) }
                        } else {
                            setDataAndType(value as Uri, type)
                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                        }
                    })
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                notify(S.media_error)
            } finally { busy = false }
        }
    }
}

internal fun Item.exportName(): String = safeFilename(
    name.takeIf { !image && it.isNotBlank() }
        ?: "SyncClipboard-${System.currentTimeMillis()}.${if (image) mime.substringAfter('/', "png") else "bin"}"
)

@Composable internal fun ItemBar(item: Item, actions: ItemActions, enabled: Boolean = true) {
    if (item.tree) return
    val choices = buildList {
        add(S.copy to MiuixIcons.Copy)
        add(S.share to MiuixIcons.Share)
        if (!item.text) add(S.save to MiuixIcons.Download)
        if (!item.text || item.link) add(S.open to MiuixIcons.Forward)
    }
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        choices.forEach { (label, icon) ->
            val primary = label == S.copy
            Button({
                if (label == S.save) actions.saveRequest = item else actions.perform(item, label)
            }, modifier = Modifier.weight(1f), enabled = enabled && !actions.busy,
                minWidth = 0.dp, insideMargin = PaddingValues(4.dp, 8.dp),
                colors = if (primary) ButtonDefaults.buttonColorsPrimary() else ButtonDefaults.buttonColors()) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Icon(icon, null, Modifier.size(21.dp))
                    Text(s(label), style = MiuixTheme.textStyles.footnote1, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

@Composable internal fun ItemOverlays(actions: ItemActions, onChoosingDocument: (Boolean) -> Unit = {}) {
    var pending by remember { mutableStateOf<Item?>(null) }
    val create = rememberLauncherForActivityResult(CreateDocument("*/*")) { uri ->
        onChoosingDocument(false)
        pending?.let { if (uri != null) actions.perform(it, S.save, uri) }
        pending = null
    }
    val request = actions.saveRequest
    fun save(item: Item) {
        actions.saveRequest = null
        if (Build.VERSION.SDK_INT >= 29) actions.perform(item, S.save)
        else {
            pending = item
            onChoosingDocument(true)
            runCatching { create.launch(item.exportName()) }.onFailure {
                pending = null
                onChoosingDocument(false)
                actions.notify(S.media_error)
            }
        }
    }
    if (request != null && !actions.encrypted) LaunchedEffect(request) { save(request) }
    @Composable fun warning() {
        if (request != null && actions.encrypted)
            Confirm(s(S.export_title), s(S.export_info), { actions.saveRequest = null }) { save(request) }
    }
    val item = actions.preview
    if (item == null) warning()
    else Dialog({ actions.preview = null }, properties = DialogProperties(
        usePlatformDefaultWidth = false, decorFitsSystemWindows = false, securePolicy = SecureFlagPolicy.SecureOn
    )) {
        Scaffold(containerColor = Color.Black, topBar = {
            Row(Modifier.statusBarsPadding().fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                IconButton({ actions.preview = null }) { Icon(MiuixIcons.Close, s(S.close), tint = Color.White) }
            }
        }, bottomBar = {
            Box(Modifier.navigationBarsPadding().padding(12.dp)) { ItemBar(item, actions) }
        }) { padding ->
            Preview(item, Modifier.padding(padding).fillMaxSize(), full = true)
            warning()
        }
    }
}

internal fun sampleSize(width: Int, height: Int, bound: Int): Int {
    require(bound > 0)
    var sample = 1
    while (maxOf(width, height) / sample > bound) sample *= 2
    return sample
}

// Retain only a small thumbnail per visible list cell. Full-size decoding is
// serialized and the source bitmap has never been handed to the renderer.
private fun Bitmap.thumbnail(): Bitmap {
    val sample = sampleSize(width, height, 384)
    if (sample == 1) return this
    return scale(maxOf(1, width / sample), maxOf(1, height / sample))
        .also { if (it !== this) recycle() }
}

private val decoder = Dispatchers.IO.limitedParallelism(1)

@Composable internal fun Preview(item: Item, modifier: Modifier, full: Boolean = false, zoomable: Boolean = full,
                                 onTap: (() -> Unit)? = null) {
    var bitmap by remember(item.id, full) { mutableStateOf<Bitmap?>(null) }
    var loading by remember(item.id, full) { mutableStateOf(true) }
    LaunchedEffect(item.id, full) {
        bitmap = withContext(decoder) {
            runCatching {
                val decoded = ImageDecode.decode(item.id, if (full) ImageDecode.PREVIEW else ImageDecode.THUMBNAIL)
                if (zoomable) decoded else decoded?.thumbnail()
            }.getOrNull()
        }
        loading = false
    }
    Box(modifier.clip(RoundedCornerShape(12.dp)), contentAlignment = Alignment.Center) {
        val image = bitmap
        if (image == null) {
            if (loading) CircularProgressIndicator(Modifier.size(20.dp))
            else Hint(s(S.preview_error))
        } else {
            var scale by remember(item.id) { mutableFloatStateOf(1f) }
            var pan by remember(item.id) { mutableStateOf(Offset.Zero) }
            val gestures = if (zoomable) Modifier.pointerInput(item.id) {
                detectTransformGestures { _, delta, factor, _ ->
                    scale = (scale * factor).coerceIn(1f, 4f)
                    val fit = minOf(size.width.toFloat() / image.width, size.height.toFloat() / image.height)
                    val dx = ((image.width * fit * scale - size.width) / 2).coerceAtLeast(0f)
                    val dy = ((image.height * fit * scale - size.height) / 2).coerceAtLeast(0f)
                    pan = Offset((pan.x + delta.x).coerceIn(-dx, dx), (pan.y + delta.y).coerceIn(-dy, dy))
                }
            }.pointerInput(item.id) {
                detectTapGestures(onTap = { onTap?.invoke() }, onDoubleTap = {
                    scale = if (scale > 1f) 1f else 2.5f
                    pan = Offset.Zero
                })
            } else if (onTap != null) Modifier.clickable(onClick = onTap) else Modifier
            Image(image.asImageBitmap(), s(S.image), Modifier.fillMaxSize().then(gestures).graphicsLayer {
                scaleX = scale; scaleY = scale; translationX = pan.x; translationY = pan.y
            }, contentScale = if (zoomable) ContentScale.Fit else ContentScale.Crop)
        }
    }
}
