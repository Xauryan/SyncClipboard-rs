package dev.syncclip

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.OpenDocument
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.*
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import java.text.DateFormat
import java.util.Date
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.overlay.OverlayBottomSheet
import top.yukonga.miuix.kmp.theme.MiuixTheme

internal fun safeFilename(display: String?): String {
    val name = display.orEmpty().trimEnd(' ', '.').map {
        if (it.isISOControl() || it in "/\\:<>\"|?*") '_' else it
    }.joinToString("")
    val reserved = Regex("""CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[0-9¹²³]""")
    return if (name.isBlank() || name.toByteArray().size > 255 ||
        reserved.matches(name.substringBefore('.').trimEnd().uppercase())) "shared.bin" else name
}

private fun Context.upload(uri: Uri): Boolean {
    val authority = uri.authority ?: return false
    if (uri.scheme != "content" || authority.substringAfterLast('@') == "$packageName.exports") return false
    if ('@' in authority && authority.substringBefore('@').toIntOrNull() != android.os.Process.myUid() / 100_000) return false
    val display = contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
        val column = it.getColumnIndex(OpenableColumns.DISPLAY_NAME)
        if (it.moveToFirst() && column >= 0) it.getString(column) else null
    }
    val filename = safeFilename(display)
    val mime = contentResolver.getType(uri) ?: "application/octet-stream"
    return contentResolver.openFileDescriptor(uri, "r")?.use { Native.submitFd(it.detachFd(), mime, filename) } == true
}

private fun MainActivity.uploadClipboard(clip: ClipData?): Boolean {
    if (clip == null || clip.itemCount != 1 || clip.description.label?.toString() == "dev.syncclip.remote" ||
        clip.description.extras?.getBoolean("android.content.extra.IS_SENSITIVE") == true) return false
    val item = clip.getItemAt(0)
    return item.uri?.let { upload(it) } ?: (item.text?.toString()?.takeIf(String::isNotBlank)?.let(Native::submitText) == true)
}

internal fun clipboardUploadAllowed(reason: String): Boolean =
    reason != "manual" && reason != "battery_saver" && reason != "metered"

// PullAndApply can advance the head. Read the resulting snapshot on the
// worker before publishing both the status and the successful copy marker.
internal fun pullLatest(
    export: (String) -> Uri?,
    pull: () -> JSONObject? = { control("PullAndApply") },
    status: () -> String? = Native::status
): Pair<Any, JSONObject?>? {
    val result = pull() ?: return null
    val content = if (result.has("Text")) result.getString("Text")
        else export(result.getJSONArray("Head").hexId()) ?: return null
    return content to status()?.let(::JSONObject)
}

@Composable internal fun connectionLabel(p: Panel): String {
    val until = p.state.optLong("pause_until_ms")
    return when (p.reason) {
        "manual" -> if (until == Long.MAX_VALUE) s(S.paused)
            else s(S.pause_until, DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(until)))
        "battery_saver" -> s(S.battery_pause)
        "metered" -> s(S.metered_pause)
        "screen_off" -> s(S.screen_pause)
        else -> s(if (p.state.optBoolean("online")) S.online else S.offline)
    }
}

@Composable internal fun Hero(p: Panel) {
    val activity = p.activity
    var expanded by remember { mutableStateOf(false) }
    var picker by remember { mutableStateOf(false) }
    var pause by remember { mutableStateOf(false) }
    var syncedHead by remember { mutableStateOf<String?>(null) }
    // Never read the clipboard on entry to infer equality. Invalidate the
    // successful pull marker on the next clipboard change or focus loss.
    if (syncedHead != null) DisposableEffect(syncedHead) {
        val clipboard = activity.getSystemService(ClipboardManager::class.java)
        val listener = ClipboardManager.OnPrimaryClipChangedListener { syncedHead = null }
        val observer = activity.window.decorView.viewTreeObserver
        val focus = android.view.ViewTreeObserver.OnWindowFocusChangeListener { if (!it) syncedHead = null }
        clipboard.addPrimaryClipChangedListener(listener)
        observer.addOnWindowFocusChangeListener(focus)
        onDispose {
            clipboard.removePrimaryClipChangedListener(listener)
            if (observer.isAlive) observer.removeOnWindowFocusChangeListener(focus)
        }
    }
    val online = p.state.optBoolean("online")
    val issue = p.capability.lastErrorCode != null
    val restricted = p.reason.isNotBlank()
    val synced = syncedHead != null && syncedHead == p.state.optString("head") && !issue && !restricted && online
    val color = when {
        issue -> MiuixTheme.colorScheme.error
        restricted -> Color(0xffed8734)
        online -> Color(0xff249b70)
        else -> Color.Gray
    }
    val document = rememberLauncherForActivityResult(OpenDocument()) { uri ->
        if (uri != null) p.run(S.file_error, { activity.upload(uri) }) { p.notify(S.uploaded) }
    }
    fun resume() {
        when (p.reason) {
            "battery_saver" -> p.savePolicy(p.policy.copy(pauseOnBatterySaver = false))
            "metered" -> p.savePolicy(p.policy.copy(pauseOnMetered = false))
            "screen_off" -> p.run(work = { Native.environment(EnvState.current(activity)) })
            else -> p.run(work = { control("Resume") })
        }
    }
    Card(Modifier.fillMaxWidth().animateContentSize(), insideMargin = PaddingValues(12.dp, 6.dp),
        onClick = { expanded = !expanded }) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            val pulse = if (online && !restricted) rememberInfiniteTransition(label = "online").animateFloat(
                .5f, 1f, infiniteRepeatable(tween(1200), RepeatMode.Reverse), label = "activity") else null
            Box(Modifier.size(11.dp).graphicsLayer { alpha = pulse?.value ?: 1f }.background(color, CircleShape))
            Text(connectionLabel(p), Modifier.weight(1f).padding(start = 8.dp),
                fontWeight = FontWeight.Bold, maxLines = 2, overflow = TextOverflow.Ellipsis)
            Chip((p.current?.displayName(activity) ?: s(S.default_profile)) + " ▾",
                Modifier.widthIn(max = 132.dp), selected = true) { picker = true }
            Tool(if (expanded) MiuixIcons.ExpandLess else MiuixIcons.ExpandMore,
                if (expanded) S.collapse else S.details) { expanded = !expanded }
        }
        if (issue || (!online && !restricted))
            Hint(s(if (issue) S.backend_issue else S.connection_error), error = true)
        if (p.reason == "battery_saver" || p.reason == "metered") Hint(s(S.paused_policy))
        Row(verticalAlignment = Alignment.CenterVertically) {
            Chip(p.backend, modifier = Modifier.weight(1f, fill = false)) { p.page = Page.Settings }
            Spacer(Modifier.weight(.1f))
            if (!p.paused) {
                if (synced) Chip(s(S.synced), selected = true) { syncedHead = null }
                else Tool(MiuixIcons.UploadCloud, S.upload, !p.busy && clipboardUploadAllowed(p.reason)) {
                    val clip = runCatching { activity.getSystemService(ClipboardManager::class.java).primaryClip }.getOrNull()
                    p.run(S.nothing, { activity.uploadClipboard(clip) }) { p.notify(S.uploaded) }
                }
                Tool(MiuixIcons.Download, S.pull, !p.busy) {
                    p.run(S.pull_error, {
                        pullLatest(export = { ExportProvider.export(activity, it) })
                    }) { (content, latest) ->
                        if (activity.hasWindowFocus()) {
                            activity.writeClip(content, p.encrypted)
                            if (latest != null) p.state = latest
                            syncedHead = latest?.takeUnless { it.isNull("head") }?.getString("head")
                            p.notify(S.copied)
                        } else p.notify(S.pull_error)
                    }
                }
                Tool(MiuixIcons.AddFolder, S.pick_file, !p.busy) { document.launch(arrayOf("*/*")) }
            }
            Tool(if (restricted) MiuixIcons.Play else MiuixIcons.Pause, if (restricted) S.resume else S.pause) {
                if (restricted) resume() else pause = true
            }
        }
        if (expanded) {
            Hint(p.endpoint)
            Hint(s(S.queue, p.state.optLong("pending")) + " · " + s(if (p.push) S.push_ready else S.push_regular))
            CompactRow {
                if (!p.paused) Action(S.pick_file) { document.launch(arrayOf("*/*")) }
                Action(S.diagnostics) { p.page = Page.Diagnostics }
            }
        }
        if (p.encrypted && p.vault.optInt("key_epoch") == 0)
            Action(if (p.admin) S.init_key else S.ask_admin) { p.page = Page.Vault }
    }
    if (picker) ProfilePicker(p) { picker = false }
    if (pause) OverlayBottomSheet(true, title = s(S.pause), onDismissRequest = { pause = false }) {
        listOf(S.pause_short to 15, S.pause_hour to 60, S.pause_forever to 0).forEach { (title, minutes) ->
            Action(title, Modifier.fillMaxWidth().padding(bottom = 8.dp)) {
                pause = false
                val until = if (minutes == 0) Long.MAX_VALUE else System.currentTimeMillis() + minutes * 60_000L
                p.run(work = { control("Pause", until) })
            }
        }
    }
}
