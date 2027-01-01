package dev.syncclip

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import kotlinx.coroutines.delay
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.overlay.OverlayDialog
import top.yukonga.miuix.kmp.preference.*
import top.yukonga.miuix.kmp.theme.MiuixTheme

@Composable internal fun s(id: Int, vararg args: Any): String = stringResource(id, *args)

@Composable internal fun Hint(value: String, modifier: Modifier = Modifier, error: Boolean = false) {
    val colors = MiuixTheme.colorScheme
    Text(value, modifier, color = if (error) colors.error else colors.onSurfaceVariantSummary,
        style = MiuixTheme.textStyles.footnote1.copy(fontFeatureSettings = "tnum"))
}

@Composable internal fun Action(label: Int, modifier: Modifier = Modifier, primary: Boolean = false,
                                enabled: Boolean = true, click: () -> Unit) {
    TextButton(s(label), click, modifier, enabled, minWidth = 0.dp, insideMargin = PaddingValues(12.dp, 8.dp),
        colors = if (primary) ButtonDefaults.textButtonColorsPrimary() else ButtonDefaults.textButtonColors())
}

@Composable internal fun Tool(icon: ImageVector, label: Int, enabled: Boolean = true, click: () -> Unit) {
    IconButton(click, enabled = enabled) { Icon(icon, s(label)) }
}

@Composable internal fun Chip(label: String, modifier: Modifier = Modifier, selected: Boolean = false,
                             click: (() -> Unit)? = null) {
    val c = MiuixTheme.colorScheme
    Text(label, modifier.clip(CircleShape).background(if (selected) c.tertiaryContainer else c.surfaceContainerHigh)
        .then(if (click == null) Modifier else Modifier.clickable(onClick = click)).padding(12.dp, 7.dp),
        color = if (selected) c.primary else c.onSurface, fontWeight = FontWeight.Medium,
        style = MiuixTheme.textStyles.footnote1, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

@Composable internal fun CompactRow(modifier: Modifier = Modifier, content: @Composable RowScope.() -> Unit) {
    Row(modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically, content = content)
}

@Composable internal fun Group(title: Int, content: @Composable ColumnScope.() -> Unit) {
    Column {
        SmallTitle(s(title))
        Card(Modifier.fillMaxWidth(), content = content)
    }
}

@Composable internal fun Toggle(title: Int, value: Boolean, summary: String? = null, enabled: Boolean = true,
                               change: (Boolean) -> Unit) {
    SwitchPreference(value, change, title = s(title), summary = summary, enabled = enabled)
}

@Composable internal fun Choice(title: Int, labels: List<String>, selected: Int, change: (Int) -> Unit) {
    OverlayDropdownPreference(labels, selected, s(title), onSelectedIndexChange = change)
}

@Composable internal fun Confirm(title: String, detail: String, dismiss: () -> Unit, proceed: () -> Unit) {
    OverlayDialog(show = true, title = title, summary = detail, onDismissRequest = dismiss,
        renderInRootScaffold = false) {
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Action(S.cancel, Modifier.weight(1f), click = dismiss)
            Action(S.confirm, Modifier.weight(1f), primary = true, click = proceed)
        }
    }
}

@Composable internal fun guardBack(dirty: Boolean, back: () -> Unit): () -> Unit {
    var confirm by remember { mutableStateOf(false) }
    val request = { if (dirty) confirm = true else back() }
    BackHandler { request() }
    if (confirm) Confirm(s(S.discard), s(S.discard_info), { confirm = false }) {
        confirm = false
        back()
    }
    return request
}

// Some IMEs briefly report zero height while switching to password mode.
// Keep the fields composed (including EditText) and animate only the scroll tail.
@Composable internal fun Form(content: @Composable ColumnScope.() -> Unit) {
    val density = LocalDensity.current
    val bottom = WindowInsets.ime.getBottom(density)
    var target by remember { mutableIntStateOf(0) }
    LaunchedEffect(bottom) {
        if (bottom == 0) delay(120)
        target = bottom
    }
    val inset by animateDpAsState(with(density) { target.toDp() }, label = "ime")
    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = inset + 24.dp)) {
        item {
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp), content = content)
        }
    }
}

@Composable internal fun Modifier.revealOnFocus(): Modifier {
    val requester = remember { BringIntoViewRequester() }
    var focus by remember { mutableStateOf(false) }
    val height = WindowInsets.ime.getBottom(LocalDensity.current)
    LaunchedEffect(focus, height) {
        if (focus) { delay(250); requester.bringIntoView() }
    }
    return bringIntoViewRequester(requester).onFocusChanged { focus = it.hasFocus }
}

@Composable internal fun Input(state: TextFieldState, title: Int, modifier: Modifier = Modifier,
                              secret: Boolean = false, number: Boolean = false,
                              leading: (@Composable () -> Unit)? = null, trailing: (@Composable () -> Unit)? = null) {
    TextField(state, modifier.fillMaxWidth().revealOnFocus(), label = s(title),
        useLabelAsPlaceholder = true, lineLimits = TextFieldLineLimits.SingleLine,
        insideMargin = DpSize(14.dp, 11.dp), leadingIcon = leading, trailingIcon = trailing,
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done, keyboardType = when {
            secret -> KeyboardType.Password
            number -> KeyboardType.Number
            else -> KeyboardType.Text
        }),
        outputTransformation = if (!secret) null else OutputTransformation { replace(0, length, "•".repeat(length)) })
}

internal fun String.cleanAddress() = trim().filterNot { it.isWhitespace() || it == '\u200b' || it == '\ufeff' }
internal fun String.groups() = chunked(4).joinToString(" ")
internal fun sizeLabel(bytes: Long): String = when {
    bytes >= 1024L * 1024 * 1024 -> "%.1f GB".format(bytes / 1073741824.0)
    bytes >= 1024 * 1024 -> "%.1f MB".format(bytes / 1048576.0)
    else -> "%.1f KB".format(bytes / 1024.0)
}
