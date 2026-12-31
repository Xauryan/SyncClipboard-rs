package dev.syncclip

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import androidx.core.content.FileProvider
import java.io.File
import java.util.UUID
import java.io.FileNotFoundException

class ExportProvider : FileProvider() {
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        val expires = uri.lastPathSegment?.substringBefore('-')?.toLongOrNull() ?: 0
        if (mode != "r" || expires <= System.currentTimeMillis()) throw FileNotFoundException()
        return super.openFile(uri, "r") ?: throw FileNotFoundException()
    }

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0

    companion object {
        fun export(context: Context, item: String = ""): Uri? {
            val app = context.applicationContext
            val dir = File(app.cacheDir, "exports").apply { mkdirs() }
            val now = System.currentTimeMillis()
            dir.listFiles()?.filter { (it.name.substringBefore('-').toLongOrNull() ?: 0) <= now }
                ?.forEach { it.delete() }
            val file = File(dir, "${now + 300_000}-${UUID.randomUUID()}.bin")
            if (!Native.exportBlobToPath(item, file.absolutePath)) return null
            val uri = getUriForFile(app, "${app.packageName}.exports", file)
            android.os.Handler(app.mainLooper).postDelayed({
                app.revokeUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                file.delete()
            }, 300_000)
            return uri
        }
    }
}
