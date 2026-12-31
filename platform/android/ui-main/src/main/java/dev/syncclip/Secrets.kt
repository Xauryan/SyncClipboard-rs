package dev.syncclip

import android.graphics.Paint
import android.graphics.Typeface
import android.text.InputType
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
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

@Composable internal fun SecretField(value: SecretInput, title: String) {
    val ink = MaterialTheme.colorScheme.onSurface.toArgb()
    val muted = MaterialTheme.colorScheme.onSurfaceVariant.toArgb()
    AndroidView(factory = { context ->
        EditText(context).apply {
            setSingleLine()
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or EditorInfo.IME_ACTION_DONE
            isSaveEnabled = false
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
            if (android.os.Build.VERSION.SDK_INT >= 29)
                importantForContentCapture = View.IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS
        }
    }, modifier = Modifier.fillMaxWidth(), update = {
        value.view = it
        it.hint = title
        it.setTextColor(ink)
        it.setHintTextColor(muted)
    }, onRelease = {
        it.text.clear()
        value.view = null
    })
}

@Composable internal fun RecoveryDisplay(bytes: ByteArray, close: () -> Unit) {
    val chars = remember(bytes) { CharArray(bytes.size) { bytes[it].toInt().toChar() }.also { bytes.fill(0) } }
    DisposableEffect(chars) { onDispose { chars.fill('\u0000') } }
    AlertDialog(onDismissRequest = close, title = { Text("内容恢复码") }, text = {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("按行连续抄录，换行不属于恢复码。请离线保管。持有者可恢复内容密钥，无法恢复管理员签名身份。")
            val ink = MaterialTheme.colorScheme.onSurface.toArgb()
            Canvas(Modifier.fillMaxWidth().height(144.dp)) {
                val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
                    color = ink
                    typeface = Typeface.MONOSPACE
                    textSize = minOf(size.width / 10, size.height / 6)
                }
                for (i in chars.indices step 16) {
                    drawContext.canvas.nativeCanvas.drawText(chars, i, minOf(16, chars.size-i),
                        0f, (1+i/16)*size.height/5.3f, paint)
                }
            }
        }
    }, confirmButton = { TextButton(onClick = close) { Text("已抄录并关闭") } })
}
