package dev.syncclip

import android.content.ClipDescription
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns

private fun Intent.sensitive() = Build.VERSION.SDK_INT >= 33 &&
    clipData?.description?.extras?.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE) == true

class ProcessTextActivity : Entry() {
    override fun perform() = intent.action == Intent.ACTION_PROCESS_TEXT && !intent.sensitive() &&
        intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)?.toString()?.let(Native::submitText) == true
}

private val reservedName = Regex("""CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[0-9¹²³]""")

internal fun sharedName(displayName: String?): String {
    val name = displayName.orEmpty().trimEnd(' ', '.').map {
        if (it.isISOControl() || it in "/\\:<>\"|?*") '_' else it
    }.joinToString("")
    val stem = name.substringBefore('.').trimEnd().uppercase()
    return if (name.isBlank() || name.toByteArray().size > 255 || reservedName.matches(stem))
        "shared.bin" else name
}

class ShareActivity : Entry() {
    private fun submit(uri: Uri): Boolean {
        if (uri.scheme != "content" || uri.authority == "$packageName.exports") return false
        val resolver = contentResolver
        val displayName = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { cursor ->
                val column = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (column >= 0 && cursor.moveToFirst()) cursor.getString(column) else null
            }
        val name = sharedName(displayName)
        val mime = resolver.getType(uri) ?: intent.type ?: "application/octet-stream"
        return resolver.openFileDescriptor(uri, "r")?.use {
            Native.submitFd(it.detachFd(), mime, name)
        } == true
    }

    @Suppress("DEPRECATION")
    override fun perform(): Boolean {
        if (intent.sensitive()) return false
        val streams = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
            Intent.ACTION_SEND_MULTIPLE -> intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
            else -> return false
        }
        if (streams.isNotEmpty()) return streams.map { runCatching { submit(it) }.getOrDefault(false) }.all { it }
        return intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.let(Native::submitText) == true
    }
}
