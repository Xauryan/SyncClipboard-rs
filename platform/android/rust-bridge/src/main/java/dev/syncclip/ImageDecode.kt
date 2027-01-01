package dev.syncclip

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import org.json.JSONObject

/** Background calls share one decoder, including admission of encoded bytes.
 * No bitmap cache survives a profile change or lock. */
object ImageDecode {
    const val THUMBNAIL = 1024
    const val PREVIEW = 1536
    const val MAX_BYTES = 12 * 1024 * 1024

    internal fun sampleSize(width: Int, height: Int, bound: Int): Int {
        require(bound == THUMBNAIL || bound == PREVIEW)
        require(width in 1..65535 && height in 1..65535 && width.toLong() * height <= 64L * 1024 * 1024)
        var sample = 1
        while (maxOf(width, height) > sample * bound) sample *= 2
        return sample
    }

    @Synchronized fun decode(itemId: String, bound: Int = THUMBNAIL): Bitmap? {
        val epoch = ExportProvider.epoch
        val info = Native.imageShare(itemId)?.let(::JSONObject) ?: return null
        if (!info.getString("mime").startsWith("image/") || info.getLong("size") !in 1L..MAX_BYTES.toLong()) return null
        val bytes = Native.imageBytes(info.getString("item")) ?: return null
        return decodeBytes(bytes, bound)?.also {
            if (epoch != ExportProvider.epoch) {
                it.recycle()
                return null
            }
        }
    }

    @Synchronized fun decodeBytes(bytes: ByteArray, bound: Int = THUMBNAIL): Bitmap? {
        try {
            if (bytes.isEmpty() || bytes.size > MAX_BYTES) return null
            val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
            opts.inSampleSize = sampleSize(opts.outWidth, opts.outHeight, bound)
            opts.inPreferredConfig = Bitmap.Config.ARGB_8888
            opts.inJustDecodeBounds = false
            val bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts) ?: return null
            if (bitmap.allocationByteCount > MAX_BYTES || maxOf(bitmap.width, bitmap.height) > bound) {
                bitmap.recycle()
                return null
            }
            return bitmap
        } catch (_: IllegalArgumentException) {
            return null
        } finally { bytes.fill(0) }
    }
}
