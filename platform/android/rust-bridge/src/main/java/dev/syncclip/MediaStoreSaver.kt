package dev.syncclip

import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import org.json.JSONObject

object MediaStoreSaver {
    private val ignored = LinkedHashSet<Long>()
    val ignoreMediaIds: Set<Long> get() = synchronized(ignored) { ignored.toSet() }

    internal fun remember(id: Long) = synchronized(ignored) {
        ignored.remove(id)
        ignored.add(id)
        if (ignored.size > 128) ignored.remove(ignored.first())
    }

    internal fun allowSave(encrypted: Boolean, automatic: Boolean) = !(encrypted && automatic)

    /** Call with a live lease on a background thread. A public item becomes
     * visible only after a complete authenticated export and loop registration. */
    fun save(context: Context, itemId: String, displayName: String, automatic: Boolean = false): Uri? {
        if (Build.VERSION.SDK_INT < 29) return null
        val epoch = ExportProvider.epoch
        val info = Native.imageShare(itemId)?.let(::JSONObject) ?: return null
        if (!allowSave(info.getBoolean("encrypted"), automatic)) return null
        val mime = info.getString("mime")
        val image = mime.startsWith("image/")
        if (!image && mime != "application/vnd.syncclip.file") return null
        val name = displayName.trim()
        if (name.isEmpty() || name == "." || name == ".." || name.any { it == '/' || it == '\\' || it.isISOControl() }) return null
        val resolver = context.contentResolver
        val collection = if (image) MediaStore.Images.Media.EXTERNAL_CONTENT_URI else MediaStore.Downloads.EXTERNAL_CONTENT_URI
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.MIME_TYPE, if (image) mime else "application/octet-stream")
            put(MediaStore.MediaColumns.RELATIVE_PATH, if (image) "Pictures/SyncClipboard" else "Download/SyncClipboard")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = runCatching { resolver.insert(collection, values) }.getOrNull() ?: return null
        var published = false
        try {
            if (image) remember(ContentUris.parseId(uri))
            val file = resolver.openFileDescriptor(uri, "w") ?: return null
            val exported = file.use { Native.exportBlobToFd(info.getString("item"), it.detachFd()) }
            if (!exported || epoch != ExportProvider.epoch) return null
            if (image && !info.isNull("blake3_hex") && !Native.ignoreSavedImage(info.getString("blake3_hex"))) return null
            values.clear()
            values.put(MediaStore.MediaColumns.IS_PENDING, 0)
            if (resolver.update(uri, values, null, null) != 1) return null
            published = true
            return uri
        } catch (_: Exception) {
            return null
        } finally {
            if (!published) {
                runCatching { resolver.delete(uri, null, null) }
                DiagLog.record(DiagLog.Module.MEDIA, DiagLog.Level.ERROR, DiagLog.Event.WRITE_FAILED)
            }
        }
    }
}
