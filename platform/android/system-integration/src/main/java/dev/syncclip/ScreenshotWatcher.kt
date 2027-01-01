package dev.syncclip

import android.content.ContentUris
import android.content.Context
import android.content.ContentResolver
import android.database.ContentObserver
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.net.Uri
import android.os.*
import android.provider.MediaStore
import android.system.Os
import android.system.OsConstants.*
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.nio.channels.FileChannel
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlin.math.ceil
import kotlin.math.sqrt

internal fun screenshotFailure(permission: Boolean = false) {
    DiagLog.record(DiagLog.Module.SCREENSHOT, DiagLog.Level.WARN,
        if (permission) DiagLog.Event.PERMISSION_DENIED else DiagLog.Event.READ_FAILED)
}

private fun nowSec() = System.currentTimeMillis() / 1000

/** The encoder owns both the bitmap and the writer only after a successful start. */
internal object JpegPipe {
    fun filename(name: String) = ClipboardAdmission.fileName(name.substringBeforeLast('.') + ".jpg", "screenshot.jpg")

    fun <T : Closeable> transfer(
        create: () -> Array<T>, launch: (() -> Unit) -> Unit, recycle: () -> Unit,
        compress: (T) -> Boolean, consume: (T) -> Boolean
    ): Boolean {
        var started = false
        try {
            val (read, write) = create()
            return read.use {
                try {
                    launch {
                        try {
                            if (!write.use(compress)) screenshotFailure()
                        } catch (_: Exception) {
                            screenshotFailure()
                        } finally { recycle() }
                    }
                    started = true
                } finally {
                    if (!started) write.close()
                }
                consume(it)
            }
        } finally {
            if (!started) recycle()
        }
    }
}

/** A bad individual file does not invalidate the watch on its parent directory. */
internal fun reportCaptureFailure(code: ClipError, report: (ClipError) -> Unit, lostWatch: () -> Unit) {
    if (code == ClipError.SCREENSHOT_READ_FAILED) {
        screenshotFailure()
        return
    }
    report(code)
    if (code == ClipError.SCREENSHOT_WATCH_LOST) lostWatch()
}

/** A single serial queue orders bursts and owns all retry state. */
internal class ScreenshotWatcher(
    private val context: Context, private val active: () -> Boolean
) : Closeable {
    private val resolver = context.contentResolver
    private val collection = MediaStore.Images.Media.EXTERNAL_CONTENT_URI
    private val startedAtSec = nowSec()
    private val worker = Executors.newSingleThreadScheduledExecutor()
    private val finished = mutableMapOf<Long, Long>()
    private val pending = mutableMapOf<Long, Int>()
    private var debounce: ScheduledFuture<*>? = null
    private var retry: ScheduledFuture<*>? = null
    private var waitPending: ScheduledFuture<*>? = null
    @Volatile private var closed = false
    private val observer = object : ContentObserver(null) {
        override fun onChange(selfChange: Boolean) = changed()
        override fun onChange(selfChange: Boolean, uri: Uri?) = changed()
    }

    fun start(): Boolean = try {
        resolver.registerContentObserver(collection, true, observer)
        changed()
        true
    } catch (e: Exception) {
        screenshotFailure(e is SecurityException)
        false
    }

    @Synchronized private fun changed() {
        if (closed) return
        debounce?.cancel(false)
        debounce = worker.schedule({ scan(0) }, ScreenshotPolicy.DEBOUNCE_MS, TimeUnit.MILLISECONDS)
    }

    private fun available() = !closed && active() && FeaturePrefs.load(context).screenshotUpload

    @Suppress("DEPRECATION")
    private fun rows(now: Long): List<ScreenshotPolicy.Row> {
        val modern = Build.VERSION.SDK_INT >= 29
        val columns = arrayOf("_id", "date_added", "_display_name", "mime_type", "_size") +
            if (modern) arrayOf("relative_path", "is_pending") else arrayOf("_data")
        val selection = "date_added >= ?"
        val args = arrayOf(maxOf(startedAtSec - 2, now - ScreenshotPolicy.AGE_SEC).toString())
        val rows = mutableListOf<ScreenshotPolicy.Row>()
        val cursor = if (Build.VERSION.SDK_INT >= 30) {
            resolver.query(collection, columns, Bundle().apply {
                putString(ContentResolver.QUERY_ARG_SQL_SELECTION, selection)
                putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS, args)
                putInt(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_INCLUDE)
            }, null)
        } else {
            val source = if (modern) MediaStore.setIncludePending(collection) else collection
            resolver.query(source, columns, selection, args, null)
        } ?: throw IOException()
        cursor.use {
            while (it.moveToNext()) {
                val path = it.getString(5).orEmpty()
                val name = it.getString(2).orEmpty()
                rows.add(ScreenshotPolicy.Row(it.getLong(0), it.getLong(1),
                    if (modern) path else path.substringBeforeLast('/', ""), name,
                    ClipboardAdmission.mime(it.getString(3), name), it.getLong(4),
                    modern && it.getInt(6) != 0))
            }
        }
        return ScreenshotPolicy.ordered(rows)
    }

    private fun scan(attempt: Int, pendingTick: Boolean = false) {
        if (!available()) return
        val now = nowSec()
        var found = false
        var retryRead = false
        val waiting = mutableSetOf<Long>()
        var pendingDelay: Long? = null
        finished.entries.removeAll { it.value < now - ScreenshotPolicy.AGE_SEC }
        try {
            for (row in rows(now)) {
                if (row.id in finished) continue
                when (ScreenshotPolicy.action(row, now, startedAtSec, MediaStoreSaver.ignoreMediaIds)) {
                    ScreenshotPolicy.Action.SKIP -> continue
                    ScreenshotPolicy.Action.WAIT -> {
                        found = true
                        val count = (pending[row.id] ?: 0) + if (pendingTick) 1 else 0
                        pending[row.id] = count
                        waiting.add(row.id)
                        ScreenshotPolicy.retryDelay(true, count)?.let { pendingDelay = it }
                    }
                    ScreenshotPolicy.Action.UPLOAD -> {
                        found = true
                        if (!available()) return
                        try {
                            val uri = ContentUris.withAppendedId(collection, row.id)
                            val descriptor = resolver.openFileDescriptor(uri, "r") ?: throw IOException()
                            descriptor.use { submit(it, row.mime, row.name, ::available) }
                            // An online-only submission is never queued for a reconnect.
                            finished[row.id] = row.dateAddedSec
                        } catch (e: Exception) {
                            screenshotFailure(e is SecurityException)
                            retryRead = true
                        }
                    }
                }
            }
            pending.keys.retainAll(waiting)
        } catch (e: Exception) {
            screenshotFailure(e is SecurityException)
            retryRead = true
        }
        synchronized(this) {
            if (closed) return
            pendingDelay?.let { delay ->
                if (waitPending == null) {
                    waitPending = worker.schedule({
                        waitPending = null
                        scan(0, true)
                    }, delay, TimeUnit.MILLISECONDS)
                }
            }
            if ((!pendingTick && !found) || retryRead) {
                ScreenshotPolicy.retryDelay(false, attempt)?.let {
                    retry?.cancel(false)
                    retry = worker.schedule({ scan(attempt + 1) }, it, TimeUnit.MILLISECONDS)
                }
            }
        }
    }

    @Synchronized override fun close() {
        closed = true
        worker.shutdownNow()
        resolver.unregisterContentObserver(observer)
    }

    companion object {
        /** Borrows the PFD. Only the JNI call detaches it. */
        fun submit(fd: ParcelFileDescriptor, mime: String, rawName: String, active: () -> Boolean) {
            if (!active() || !ScreenshotPolicy.supported(mime)) return
            val size = fd.verifyReadable(mime)
            if (size > ScreenshotPolicy.MAX_BYTES) return
            val name = ClipboardAdmission.fileName(rawName, "screenshot.jpg")
            val success = if (mime == "image/heic" || mime == "image/heif") {
                if (size <= 0) throw IOException()
                jpeg(fd, size, JpegPipe.filename(name), active)
            } else active() && Native.submitScreenshotFd(fd.detachFd(), mime, name)
            if (!success && active())
                DiagLog.record(DiagLog.Module.SCREENSHOT, DiagLog.Level.WARN, DiagLog.Event.INVALID_CONTENT)
        }

        private fun jpeg(fd: ParcelFileDescriptor, size: Long, name: String, active: () -> Boolean): Boolean {
            val stream = ParcelFileDescriptor.AutoCloseInputStream(ParcelFileDescriptor.dup(fd.fileDescriptor))
            val bitmap = stream.use {
                val input = it.channel.map(FileChannel.MapMode.READ_ONLY, 0, size)
                ImageDecoder.decodeBitmap(ImageDecoder.createSource(input)) { decoder, info, _ ->
                    decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                    val pixels = info.size.width.toLong() * info.size.height
                    decoder.setTargetSampleSize(ceil(sqrt(pixels / 12_000_000.0)).toInt().coerceAtLeast(1))
                }
            }
            return JpegPipe.transfer(
                create = { ParcelFileDescriptor.createPipe() },
                launch = { task -> thread(isDaemon = true, name = "screenshot-jpeg", block = task) },
                recycle = bitmap::recycle,
                compress = { writer ->
                    ParcelFileDescriptor.AutoCloseOutputStream(writer).use {
                        bitmap.compress(Bitmap.CompressFormat.JPEG, 94, it)
                    }
                },
                consume = { active() && Native.submitScreenshotFd(it.detachFd(), "image/jpeg", name) }
            )
        }
    }
}

/** Optional second source in the Root helper only. Never inspect another user's storage. */
internal class RootScreenshots(private val user: Int, private val events: ClipboardEvents) : Closeable {
    private val observers = mutableListOf<FileObserver>()
    private val worker = Executors.newSingleThreadScheduledExecutor()
    private val started = nowSec()
    private val queued = mutableMapOf<File, ScheduledFuture<*>>()
    @Volatile private var closed = false

    @Suppress("DEPRECATION")
    fun start(): Boolean {
        for (base in listOf("Pictures", "DCIM")) {
            val dir = File("/storage/emulated/$user/$base/Screenshots")
            try {
                if (!dir.isDirectory || !dir.canRead() || dir.canonicalFile != dir) continue
                val observer = object : FileObserver(dir.path, CLOSE_WRITE or MOVED_TO or DELETE_SELF or MOVE_SELF) {
                    override fun onEvent(event: Int, path: String?) {
                        if (event and (DELETE_SELF or MOVE_SELF) != 0) {
                            events.failed(ClipError.SCREENSHOT_WATCH_LOST)
                            return
                        }
                        if (path == null || path.startsWith('.') || '/' in path || '\\' in path) return
                        enqueue(File(dir, path))
                    }
                }
                observer.startWatching()
                observers.add(observer)
            } catch (_: Exception) {
                // The READY response reports whether any directory was accessible.
                continue
            }
        }
        return observers.isNotEmpty()
    }

    @Synchronized private fun enqueue(file: File, attempt: Int = 0, delay: Long = ScreenshotPolicy.DEBOUNCE_MS) {
        if (closed) return
        queued.remove(file)?.cancel(false)
        queued[file] = worker.schedule({
            synchronized(this) { queued.remove(file) }
            if (closed) return@schedule
            try {
                val mime = ClipboardAdmission.mime(null, file.name)
                if (!ScreenshotPolicy.supported(mime) || file.canonicalFile != file) return@schedule
                val raw = Os.open(file.path, O_RDONLY or O_NOFOLLOW or O_NONBLOCK or O_CLOEXEC, 0)
                val fd = try { ParcelFileDescriptor.dup(raw) } finally { Os.close(raw) }
                fd.use {
                    val stat = Os.fstat(it.fileDescriptor)
                    if (!S_ISREG(stat.st_mode)) return@use
                    val row = ScreenshotPolicy.Row(0, stat.st_mtime, file.parent.orEmpty(),
                        file.name, mime, stat.st_size, false)
                    when (ScreenshotPolicy.action(row, nowSec(), started, emptySet())) {
                        ScreenshotPolicy.Action.UPLOAD -> events.attachment(it, mime, file.name, true)
                        ScreenshotPolicy.Action.WAIT -> retry(file, attempt, true)
                        ScreenshotPolicy.Action.SKIP -> Unit
                    }
                }
            } catch (_: Exception) {
                retry(file, attempt, false)
            }
        }, delay, TimeUnit.MILLISECONDS)
    }

    private fun retry(file: File, attempt: Int, pending: Boolean) {
        val delay = ScreenshotPolicy.retryDelay(pending, attempt)
        if (delay == null) events.failed(ClipError.SCREENSHOT_READ_FAILED)
        else enqueue(file, attempt + 1, delay)
    }

    @Synchronized override fun close() {
        closed = true
        observers.forEach { it.stopWatching() }
        worker.shutdownNow()
    }
}
