package dev.syncclip

import android.graphics.Paint
import android.graphics.Typeface
import android.text.InputType
import androidx.core.widget.doAfterTextChanged
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.*
import android.text.method.PasswordTransformationMethod
import androidx.compose.foundation.border
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.Alignment
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.sp
import dev.syncclip.uimain.R.string as S
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.overlay.OverlayDialog
import top.yukonga.miuix.kmp.squircle.squircleSurface
import top.yukonga.miuix.kmp.theme.MiuixTheme
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import java.nio.CharBuffer

// Keep credentials out of saveable Compose state, Kotlin Strings and
// autofill. Copy directly from Editable into a wipeable UTF-8 buffer.
internal class SecretInput {
    var view: EditText? = null
    var hasInput by mutableStateOf(false)
    fun take(): ByteArray {
        val edit = view?.text ?: return ByteArray(0)
        return try {
            val bytes = Charsets.UTF_8.encode(CharBuffer.wrap(edit))
            try { ByteArray(bytes.remaining()).also { bytes.get(it) } }
            finally {
                bytes.clear()
                while (bytes.hasRemaining()) bytes.put(0)
            }
        } finally { edit.clear() }
    }
}

@Composable internal fun SecretField(value: SecretInput, title: Int, next: SecretInput? = null) {
    val colors = MiuixTheme.colorScheme
    val label = s(title)
    var focused by remember { mutableStateOf(false) }
    var show by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().squircleSurface(color = colors.surfaceContainerHigh, cornerRadius = 14.dp)
        .border(1.dp, if (focused) colors.primary else Color.Transparent, RoundedCornerShape(14.dp))
        .padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
        AndroidView(factory = { context ->
            EditText(context).apply {
                setSingleLine()
                background = null
                textSize = 16f
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                isSaveEnabled = false
                importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
                if (android.os.Build.VERSION.SDK_INT >= 30)
                    importantForContentCapture = View.IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS
                doAfterTextChanged { value.hasInput = !it.isNullOrEmpty() }
                setOnFocusChangeListener { _, hasFocus -> focused = hasFocus }
            }
        }, modifier = Modifier.weight(1f).heightIn(min = 52.dp).revealOnFocus(), update = {
            value.view = it
            it.hint = label
            it.imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or
                if (next != null) EditorInfo.IME_ACTION_NEXT else EditorInfo.IME_ACTION_DONE
            it.setOnEditorActionListener { _, action, _ ->
                action == EditorInfo.IME_ACTION_NEXT && next?.view?.requestFocus() == true
            }
            val transform = if (show) null else PasswordTransformationMethod.getInstance()
            if (it.transformationMethod !== transform) {
                val end = it.selectionEnd
                it.transformationMethod = transform
                it.setSelection(end.coerceIn(0, it.length()))
            }
            it.setTextColor(colors.onSurface.toArgb())
            it.setHintTextColor(colors.onSurfaceVariantSummary.toArgb())
        }, onRelease = {
            it.text.clear()
            value.view = null
        })
        Tool(if (show) MiuixIcons.Hide else MiuixIcons.Show, if (show) S.hide else S.show) { show = !show }
    }
}

@Composable internal fun RecoveryDisplay(bytes: ByteArray, close: () -> Unit) {
    val chars = remember(bytes) { CharArray(bytes.size) { bytes[it].toInt().toChar() }.also { bytes.fill(0) } }
    DisposableEffect(chars) { onDispose { chars.fill('\u0000') } }
    OverlayDialog(true, title = s(S.recovery), summary = s(S.recovery_hint), onDismissRequest = close) {
        val ink = MiuixTheme.colorScheme.onSurface.toArgb()
        val lines = (chars.size + 15) / 16
        Canvas(Modifier.fillMaxWidth().height((26 * lines).dp)) {
            val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
                color = ink
                typeface = Typeface.MONOSPACE
                textSize = minOf(size.width / 10, 19.sp.toPx())
            }
            for (i in chars.indices step 16) {
                drawContext.canvas.nativeCanvas.drawText(chars, i, minOf(16, chars.size - i),
                    0f, (0.8f + i / 16) * size.height / lines, paint)
            }
        }
        Action(S.recorded, Modifier.fillMaxWidth(), click = close)
    }
}
