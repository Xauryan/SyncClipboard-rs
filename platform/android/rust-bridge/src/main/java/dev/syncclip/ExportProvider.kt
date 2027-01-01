package dev.syncclip

import android.content.Context
import android.content.ClipData
import android.content.ClipDescription
import android.os.PersistableBundle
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
    override fun getType(uri: Uri): String? = streams[uri]?.getString("mime") ?: super.getType(uri)

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?,
                       selectionArgs: Array<out String>?, sortOrder: String?): Cursor {
        val image = streams[uri] ?: return super.query(uri, projection, selection, selectionArgs, sortOrder)
        val values = mapOf(OpenableColumns.DISPLAY_NAME to uri.lastPathSegment,
            OpenableColumns.SIZE to image.getLong("size"))
        val columns = projection?.filter { it in values } ?: values.keys.toList()
        return MatrixCursor(columns.toTypedArray(), 1).apply { addRow(columns.map { values[it] }) }
    }

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        val expires = uri.lastPathSegment?.substringBefore('-')?.toLongOrNull() ?: 0
        if (mode != "r" || expires <= System.currentTimeMillis()) throw FileNotFoundException()
        val image = streams[uri] ?: return super.openFile(uri, "r") ?: throw FileNotFoundException()
        return openPipeHelper(uri, image.getString("mime"), null, image.getString("item")) { fd, _, _, _, id ->
            // A tile can release the last lease before the recipient opens
            // the URI. A manual lock also blocks a new cold acquisition.
            val app = context?.applicationContext ?: return@openPipeHelper
            if (id == null || streams[uri] !== image) return@openPipeHelper
            val epoch = generation
            Engine.acquire(app)?.use {
                if (streams[uri] !== image || epoch != generation || expires <= System.currentTimeMillis()) return@use
                // openPipeHelper closes its own writer. Only the duplicate
                // changes ownership at the JNI boundary.
                val ok = runCatching {
                    Native.exportBlobToFd(id, ParcelFileDescriptor.dup(fd.fileDescriptor).detachFd())
                }.getOrDefault(false)
                if (!ok) DiagLog.record(DiagLog.Module.MEDIA, DiagLog.Level.WARN, DiagLog.Event.WRITE_FAILED)
            }
        }
    }

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0

    companion object {
        private const val TTL = 300_000L
        private val streams = ConcurrentHashMap<Uri, JSONObject>()
        // Cache eviction can remove a file while its read grant is still live.
        private val activeGrants = mutableSetOf<Uri>()
        @Volatile private var generation = 0L

        internal val epoch: Long get() = generation

        fun markSensitive(clip: ClipData): ClipData = clip.apply {
            description.extras = (description.extras ?: PersistableBundle()).apply {
                val key = if (android.os.Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE
                    else "android.content.extra.IS_SENSITIVE"
                putBoolean(key, true)
            }
        }

        fun clipboardData(context: Context, uri: Uri, sensitive: Boolean = false): ClipData {
            val data = ClipData.newUri(context.contentResolver, "dev.syncclip.remote", uri)
            return if (sensitive || streams[uri]?.optBoolean("encrypted") == true) markSensitive(data) else data
        }

        @Synchronized fun purgeAll(context: Context): Boolean {
            val app = context.applicationContext
            generation++
            val grants = activeGrants.toMutableSet()
            activeGrants.clear()
            streams.clear()
            // Files may outlive the process that originally granted access.
            val dir = File(app.cacheDir, "exports")
            val files = dir.listFiles()
            var clean = files != null || !dir.exists()
            files?.forEach { file ->
                runCatching { grants.add(getUriForFile(app, "${app.packageName}.exports", file)) }
                    .onFailure { clean = false }
                if (!file.delete() && file.exists()) clean = false
            }
            grants.forEach { uri ->
                runCatching { app.revokeUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
                    .onFailure { clean = false }
            }
            return clean
        }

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
            val started = generation
            val image = Native.imageShare(item)?.let(::JSONObject) ?: return null
            val extension = when (val mime = image.getString("mime")) {
                "image/png", "image/jpeg", "image/gif", "image/webp" -> mime.substringAfter('/')
                "text/plain;charset=utf-8" -> "txt"
                else -> "bin"
            }
            val file = File(dir, "${System.currentTimeMillis() + TTL}-${UUID.randomUUID()}.$extension")
            val uri = getUriForFile(app, "${app.packageName}.exports", file)
            // Never publish an export that raced a lock, even if the user
            // has already unlocked the vault again. Keep network I/O outside.
            synchronized(this) {
                if (started != generation) {
                    file.delete()
                    return null
                }
                activeGrants.add(uri)
                streams[uri] = image
            }
            android.os.Handler(app.mainLooper).postDelayed({
                synchronized(this) {
                    if (!activeGrants.remove(uri)) return@postDelayed
                    streams.remove(uri)
                }
                try { app.revokeUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
                finally { file.delete() }
            }, TTL)
            return uri
        }
    }
}
