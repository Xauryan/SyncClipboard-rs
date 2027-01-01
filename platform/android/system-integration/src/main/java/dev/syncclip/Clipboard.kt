package dev.syncclip

import android.content.*
import android.net.Uri
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.Process
import android.provider.OpenableColumns
import android.system.Os
import android.system.OsConstants.*
import android.system.StructPollfd
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.lang.reflect.InvocationTargetException

internal val myUserId: Int get() = Process.myUid() / 100_000

internal fun ClipDescription.sensitive(): Boolean {
    val key = if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE
        else "android.content.extra.IS_SENSITIVE"
    return extras?.getBoolean(key) == true
}

fun safeText(clip: ClipData?): String? {
    if (clip == null || clip.itemCount != 1 ||
        !ClipboardAdmission.allowed(clip.description.label?.toString(), clip.description.sensitive())) return null
    val item = clip.getItemAt(0)
    if (item.uri != null || item.intent != null) return null
    return item.text?.toString()?.takeIf { it.isNotEmpty() }
}

internal fun labeledText(text: String, sensitive: Boolean): ClipData {
    val clip = ClipData.newPlainText(LABEL, text)
    return if (sensitive) ExportProvider.markSensitive(clip) else clip
}

internal enum class ClipError {
    READ_DENIED, READ_FAILED, MEDIA_DENIED, MEDIA_UNREADABLE, INVALID_MEDIA,
    WRITE_FAILED, ROOT_FAILED, SHIZUKU_FAILED, DISCONNECTED, SCREENSHOT_WATCH_LOST, SCREENSHOT_READ_FAILED,
    PROBE_TIMEOUT;

    companion object {
        fun read(error: Exception, media: Boolean = false): ClipError {
            val cause = if (error is InvocationTargetException) error.targetException else error
            return if (media) {
                if (cause is SecurityException) MEDIA_DENIED else MEDIA_UNREADABLE
            } else if (cause is SecurityException) READ_DENIED else READ_FAILED
        }
    }
}

/** Calls are ordered. A descriptor is borrowed only for the duration of the call. */
internal interface ClipboardEvents {
    fun clipboardChanged()
    fun text(text: String)
    fun attachment(fd: ParcelFileDescriptor, mime: String, name: String, screenshot: Boolean = false)
    fun probe(marker: String)
    fun failed(code: ClipError)
    fun disconnected()
}

internal interface ClipboardBackend : Closeable {
    val name: String
    val rootScreenshots: Boolean get() = false
    fun listen(prefs: FeaturePrefs, events: ClipboardEvents): Boolean
    fun fallbackText(text: String, sensitive: Boolean): Boolean = false
}

/** Check the actual opened object, not the size reported by an untrusted provider.
 * pread and poll leave the stream positioned at the beginning for Rust. */
internal fun ParcelFileDescriptor.verifyReadable(mime: String): Long {
    val fd = fileDescriptor
    val flags = if (Build.VERSION.SDK_INT >= 30) {
        Os.fcntlInt(fd, F_GETFL, 0)
    } else {
        // fdinfo exposes the open file description's flags in octal on API 28–29.
        // Never reopen the provider URI or /proc/self/fd/N to inspect it.
        File("/proc/self/fdinfo/${this.fd}").useLines { lines ->
            lines.firstOrNull { it.startsWith("flags:") }?.substringAfter(':')?.trim()?.toIntOrNull(8)
        } ?: throw IOException()
    }
    if (flags and O_ACCMODE != O_RDONLY) throw IOException()
    val stat = Os.fstat(fd)
    if (S_ISFIFO(stat.st_mode)) {
        val poll = StructPollfd().also { it.fd = fd; it.events = POLLIN.toShort() }
        if (Os.poll(arrayOf(poll), 2000) <= 0 || poll.revents.toInt() and POLLIN == 0) throw IOException()
        return -1L
    }
    if (!S_ISREG(stat.st_mode) || stat.st_size <= 0) throw IOException()
    val header = ByteArray(12)
    val count = Os.pread(fd, header, 0, header.size, 0)
    if (count <= 0 || !ClipboardAdmission.validHeader(mime, header.copyOf(count))) throw IOException()
    return stat.st_size
}

internal class ClipReader(
    private val pkg: String,
    private val user: Int,
    private val images: Boolean,
    private val files: Boolean,
    private val events: ClipboardEvents,
    private val resolver: ContentResolver? = null
) {
    fun read(obtain: () -> ClipData?) {
        var media = false
        try {
            val clip = obtain() ?: return
            if (clip.itemCount != 1) return
            val description = clip.description
            val label = description.label?.toString()
            if (label == LABEL) {
                // Only a synthetic marker can leave this branch. The receiving
                // process must also match the outstanding random challenge.
                clip.getItemAt(0).text?.toString()?.takeIf {
                    it.startsWith(PROBE_PREFIX) && it.length == PROBE_PREFIX.length + 36
                }?.let(events::probe)
                return
            }
            if (!ClipboardAdmission.allowed(label, description.sensitive())) return
            val item = clip.getItemAt(0)
            if (item.intent != null) return
            val uri = item.uri
            if (uri == null) {
                safeText(clip)?.let(events::text)
                return
            }
            if ((!images && !files) || uri.scheme != ContentResolver.SCHEME_CONTENT) return
            val authority = ClipboardAdmission.authority(uri.authority, pkg, user) ?: return
            media = true
            val local = uri.buildUpon().authority(authority).build()
            val hint = (0 until description.mimeTypeCount).map { description.getMimeType(it) }
                .firstOrNull { it.startsWith("image/") }
            fun resolveType(type: String?) = if (type.isNullOrBlank() || type == "application/octet-stream" ||
                type == "text/uri-list" || '*' in type) hint ?: type else type
            if (resolver == null) {
                ShellProvider.withProvider(authority, user) { provider ->
                    val name = ClipboardAdmission.displayName(local.lastPathSegment) { provider.name(local) }
                    send(name, resolveType(provider.type(local))) {
                        provider.open(local)
                    }
                }
            } else {
                val name = ClipboardAdmission.displayName(local.lastPathSegment) {
                    resolver.query(local, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                        val column = it.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                        if (column >= 0 && it.moveToFirst()) it.getString(column) else null
                    }
                }
                send(name, resolveType(resolver.getType(local))) {
                    resolver.openFileDescriptor(local, "r")
                }
            }
        } catch (e: Exception) {
            events.failed(ClipError.read(e, media))
        }
    }

    private fun send(rawName: String?, type: String?, open: () -> ParcelFileDescriptor?) {
        val name = ClipboardAdmission.fileName(rawName)
        val mime = ClipboardAdmission.mime(type, name)
        val enabled = if (ClipboardAdmission.image(mime)) images else files
        if (!enabled) return
        val fd = open() ?: throw IOException()
        fd.use {
            it.verifyReadable(mime)
            events.attachment(it, mime, name)
        }
    }
}

/** Public focused Activity API retained for tiles and manual pulls. */
class StandardBackend(context: Context) : Closeable {
    private val clipboard = context.getSystemService(ClipboardManager::class.java)
    fun read(): String? = try {
        safeText(clipboard.primaryClip)
    } catch (e: Exception) {
        Capabilities.error(ClipError.read(e))
        null
    }

    // Manual text pulls can lack encryption metadata. Treat them as sensitive by default.
    fun write(text: String, sensitive: Boolean = true) {
        clipboard.setPrimaryClip(labeledText(text, sensitive))
    }

    fun writeUri(context: Context, uri: Uri, sensitive: Boolean = false) {
        clipboard.setPrimaryClip(ExportProvider.clipboardData(context, uri, sensitive))
    }

    override fun close() = Unit
}

/** The OS only delivers standard callbacks while focused on Android 10+. */
internal class StandardListener(private val context: Context) : ClipboardBackend {
    private val clipboard = context.getSystemService(ClipboardManager::class.java)
    private var listener: ClipboardManager.OnPrimaryClipChangedListener? = null
    @Volatile private var closed = false
    override val name = "Standard"

    override fun listen(prefs: FeaturePrefs, events: ClipboardEvents): Boolean {
        val reader = ClipReader(context.packageName, myUserId, prefs.backgroundImages, prefs.backgroundFiles,
            events, context.contentResolver)
        listener = ClipboardManager.OnPrimaryClipChangedListener {
            if (closed) return@OnPrimaryClipChangedListener
            events.clipboardChanged()
            // Take the clip while the Activity still has focus. Only provider
            // access and stream readiness checks run on the worker.
            try {
                val clip = clipboard.primaryClip
                worker.execute { if (!closed) reader.read { clip } }
            } catch (e: Exception) {
                if (!closed) events.failed(ClipError.read(e))
            }
        }.also(clipboard::addPrimaryClipChangedListener)
        return true
    }

    private val worker = java.util.concurrent.Executors.newSingleThreadExecutor()
    override fun close() {
        closed = true
        listener?.let(clipboard::removePrimaryClipChangedListener)
        worker.shutdownNow()
    }
}
