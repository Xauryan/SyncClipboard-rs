package dev.syncclip

import android.content.Intent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.*
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.theme.MiuixTheme

// Never concatenate the search query, self-test detail, profile or clipboard
// metadata into exported diagnostics. Only typed DiagLog events enter here.
internal fun diagnosticLines(entries: List<DiagLog.Entry>, level: DiagLog.Level?, search: String): List<String> {
    val formatter = DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.MEDIUM)
    return entries.asReversed().asSequence().take(DiagLog.CAPACITY)
        .filter { level == null || it.level == level }
        .map { "${formatter.format(Date(it.timeMs))}  ${it.level}  ${it.module}  ${it.event}" }
        .filter { it.contains(search.trim(), ignoreCase = true) }.toList()
}

@Composable private fun CheckRow(label: Int, ok: Boolean, value: String = s(if (ok) S.ready else S.off),
                                 click: (() -> Unit)? = null) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Icon(if (ok) MiuixIcons.Ok else MiuixIcons.Info, null, Modifier.size(19.dp),
            tint = if (ok) Color(0xff249b70) else Color(0xffd97706))
        Text(s(label), Modifier.weight(1f))
        if (click == null) Hint(value) else Chip(value, click = click)
    }
}

@Composable internal fun Diagnostics(p: Panel) {
    val activity = p.activity
    val system = SystemControl.get()
    var level by remember { mutableStateOf<DiagLog.Level?>(null) }
    val input = remember { TextFieldState() }
    var entries by remember { mutableStateOf(DiagLog.snapshot()) }
    var test by remember { mutableStateOf<SelfTestResult?>(null) }
    var clear by remember { mutableStateOf(false) }
    LaunchedEffect(p.refresh) {
        while (isActive) { entries = DiagLog.snapshot(); delay(3000) }
    }
    val search = input.text.toString()
    val lines = remember(entries, level, search) { diagnosticLines(entries, level, search) }
    var export by remember { mutableStateOf("") }
    val destination = rememberLauncherForActivityResult(CreateDocument("text/plain")) { uri ->
        val content = export
        export = ""
        if (uri != null) p.run(work = {
            activity.contentResolver.openOutputStream(uri, "wt")?.bufferedWriter()?.use { it.write(content); true }
        }) { p.notify(S.saved) }
    }
    val photos = system?.photoAccess(activity)
    val latest = p.mirror.rows.maxOfOrNull { it.time }
    LazyColumn(Modifier.fillMaxSize().imePadding(), verticalArrangement = Arrangement.spacedBy(6.dp),
        contentPadding = PaddingValues(bottom = 28.dp)) {
        item {
            Text(p.current?.displayName(activity).orEmpty() + " · " + connectionLabel(p))
            if (latest != null) Hint(s(S.last_item, DateFormat.getDateTimeInstance().format(Date(latest))))
            Group(S.checkup) {
                CheckRow(S.notifications, p.notifications(), click = p::permissions)
                CheckRow(S.background, p.capability.running, p.backend) { p.page = Page.Settings }
                CheckRow(S.photos, photos == PhotoAccess.FULL || photos == PhotoAccess.ROOT_DIRECT, click = p::permissions)
                if (photos == PhotoAccess.PARTIAL) Hint(s(S.photos_partial), Modifier.padding(12.dp), true)
                CheckRow(S.listener, system?.isNotificationListenerEnabled(activity) == true) {
                    runCatching { checkNotNull(system).openNotificationListenerSettings(activity) }
                        .onFailure { p.notify(S.unavailable) }
                }
                CheckRow(S.push, p.push, s(if (p.push) S.push_ready else S.push_regular))
            }
            Group(S.test_clipboard) {
                Hint(s(S.test_warning), Modifier.padding(12.dp))
                Action(S.test_clipboard, Modifier.padding(12.dp), primary = true, enabled = !p.busy) {
                    p.run(S.unavailable, { SystemControl.get()?.runClipboardSelfTest(activity) }) { test = it }
                }
                test?.let { result ->
                    CheckRow(S.write, result.writeOk, s(if (result.writeOk) S.pass_test else S.test_failed))
                    CheckRow(S.read_back, result.readBackOk, s(if (result.readBackOk) S.pass_test else S.test_failed))
                    if (!result.ok) Hint(s(if (!result.writeOk) S.fix_write else S.fix_read), Modifier.padding(12.dp), true)
                }
            }
            SmallTitle(s(S.logs))
            Input(input, S.log_search, leading = { Icon(MiuixIcons.Search, null) })
            CompactRow(Modifier.padding(vertical = 8.dp)) {
                Chip(s(S.all), selected = level == null) { level = null }
                DiagLog.Level.entries.forEach { option -> Chip(option.name, selected = level == option) { level = option } }
            }
            CompactRow {
                Tool(MiuixIcons.Refresh, S.refresh) { p.refresh++ }
                Tool(MiuixIcons.Copy, S.copy, lines.isNotEmpty()) {
                    runCatching { activity.writeClip(lines.joinToString("\n"), false) }
                        .onSuccess { p.notify(S.copied) }.onFailure { p.notify(S.fix_write) }
                }
                Tool(MiuixIcons.Share, S.share, lines.isNotEmpty()) {
                    runCatching {
                        activity.startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).apply {
                            type = "text/plain"
                            putExtra(Intent.EXTRA_TEXT, lines.joinToString("\n"))
                        }, null))
                    }.onFailure { p.notify(S.failed) }
                }
                Action(S.export, enabled = lines.isNotEmpty()) {
                    export = lines.joinToString("\n")
                    destination.launch("SyncClipboard-diagnostics.txt")
                }
                Action(S.clear, enabled = entries.isNotEmpty()) { clear = true }
            }
            if (lines.isEmpty()) Hint(s(S.log_empty))
        }
        items(lines) { line ->
            Card(Modifier.fillMaxWidth(), insideMargin = PaddingValues(10.dp)) {
                Text(line, fontFamily = FontFamily.Monospace, style = MiuixTheme.textStyles.footnote1)
            }
        }
    }
    if (clear) Confirm(s(S.log_clear), s(S.log_clear_info), { clear = false }) {
        clear = false
        DiagLog.clear()
        entries = emptyList()
    }
}
