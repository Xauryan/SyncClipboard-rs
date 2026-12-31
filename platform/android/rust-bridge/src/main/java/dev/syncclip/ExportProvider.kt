package dev.syncclip

import android.content.Context
import android.content.Intent
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.io.FileNotFoundException
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

class ExportProvider : FileProvider() {
    override fun getType(uri: Uri): String? = images[uri]?.getString("mime") ?: super.getType(uri)

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?,
                       selectionArgs: Array<out String>?, sortOrder: String?): Cursor {
        val image = images[uri] ?: return super.query(uri, projection, selection, selectionArgs, sortOrder)
        val values = mapOf(OpenableColumns.DISPLAY_NAME to uri.lastPathSegment,
            OpenableColumns.SIZE to image.getLong("size"))
        val columns = projection?.filter { it in values } ?: values.keys.toList()
        return MatrixCursor(columns.toTypedArray(), 1).apply { addRow(columns.map { values[it] }) }
    }

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        val expires = uri.lastPathSegment?.substringBefore('-')?.toLongOrNull() ?: 0
        if (mode != "r" || expires <= System.currentTimeMillis()) throw FileNotFoundException()
        val image = images[uri] ?: return super.openFile(uri, "r") ?: throw FileNotFoundException()
        return openPipeHelper(uri, image.getString("mime"), null, image.getString("item")) { fd, _, _, _, id ->
            // The provider owns the descriptor. The consumer may close its
            // pipe early, and locking the vault prevents any further reads.
            val bytes = Native.imageBytes(id ?: return@openPipeHelper) ?: return@openPipeHelper
            try { ParcelFileDescriptor.AutoCloseOutputStream(fd).use { it.write(bytes) } }
            catch (_: java.io.IOException) { /* reader disconnected */ }
            finally { bytes.fill(0) }
        }
    }

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0

    companion object {
        private const val TTL = 300_000L
        private val images = ConcurrentHashMap<Uri, JSONObject>()

        fun cleanup(context: Context) {
            val now = System.currentTimeMillis()
            File(context.cacheDir, "exports").listFiles()?.forEach { file ->
                val expiry = file.name.substringBefore('-').toLongOrNull() ?: (file.lastModified() + TTL)
                if (expiry <= now) file.delete()
            }
        }

        fun export(context: Context, item: String = ""): Uri? {
            val app = context.applicationContext
            val dir = File(app.cacheDir, "exports").apply { mkdirs() }
            cleanup(app)
            val image = Native.imageShare(item)?.let(::JSONObject)
            val extension = image?.getString("mime")?.substringAfter('/') ?: "bin"
            val file = File(dir, "${System.currentTimeMillis() + TTL}-${UUID.randomUUID()}.$extension")
            if (image == null && !Native.exportBlobToPath(item, file.absolutePath)) return null
            val uri = getUriForFile(app, "${app.packageName}.exports", file)
            if (image != null) images[uri] = image
            android.os.Handler(app.mainLooper).postDelayed({
                images.remove(uri)
                app.revokeUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                file.delete()
            }, TTL)
            return uri
        }
    }
}
