package dev.syncclip

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Process
import java.io.Closeable

internal const val LABEL = "dev.syncclip.remote"
internal val myUserId: Int get() = Process.myUid() / 100_000

fun safeText(clip: ClipData?): String? {
    if (clip == null || clip.itemCount == 0) return null
    val description = clip.description
    if (description.label?.toString() == LABEL) return null
    if (Build.VERSION.SDK_INT >= 33 &&
        description.extras?.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE) == true) return null
    return clip.getItemAt(0).text?.toString()?.takeIf { it.isNotEmpty() }
}

/** Standard access is used only from a focused Activity. A background
 * listener needs a real, explicitly granted event source. */
interface ClipboardBackend : Closeable {
    val name: String
    fun listen(changed: (String) -> Unit, disconnected: () -> Unit): Boolean
    fun write(text: String)
}

class StandardBackend(context: Context) : ClipboardBackend {
    private val clipboard = context.getSystemService(ClipboardManager::class.java)
    override val name = "手动"
    override fun listen(changed: (String) -> Unit, disconnected: () -> Unit) = false
    fun read() = safeText(clipboard.primaryClip)
    override fun write(text: String) { clipboard.setPrimaryClip(ClipData.newPlainText(LABEL, text)) }
    fun writeUri(context: Context, uri: android.net.Uri) {
        clipboard.setPrimaryClip(ClipData.newUri(context.contentResolver, LABEL, uri))
    }
    override fun close() = Unit
}
