package dev.syncclip

import android.content.Context
import android.net.LocalServerSocket
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.Process
import android.system.Os
import android.system.OsConstants
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import kotlin.concurrent.thread
import org.json.JSONObject

private fun process(vararg command: String): java.lang.Process = ProcessBuilder(*command)
    .redirectOutput(File("/dev/null")).redirectError(File("/dev/null")).start()

internal fun rootCommand(command: String): Boolean {
    val task = process("su", "-c", command)
    try {
        task.outputStream.close()
        return task.waitFor(10, TimeUnit.SECONDS) && task.exitValue() == 0
    } finally {
        task.destroy()
    }
}

internal object RootLaunch {
    private val groups = listOf("-g", "2000", "-G", "1015", "-G", "1023", "-G", "9997")

    fun <T> connect(cleanup: () -> Unit, attempt: (List<String>) -> T): T {
        val preferred = listOf("su") + groups + listOf("2000", "-c")
        try {
            return attempt(preferred)
        } catch (e: Exception) {
            cleanup()
            if (e is InterruptedException) throw e
        }
        // Some su implementations only understand the target UID. The helper
        // and SO_PEERCRED checks are identical for both launches.
        return try { attempt(listOf("su", "2000", "-c")) }
        catch (e: Exception) {
            cleanup()
            throw e
        }
    }
}

/** The accept thread registers ownership before doing any blocking reads.
 * Closing and taking the socket are mutually exclusive, including late accepts. */
internal class RootHandshake<T : Closeable>(
    nonce: ByteArray, accept: () -> T, authenticate: (T, ByteArray) -> Unit
) : Closeable {
    private val expected = nonce.copyOf()
    private var socket: T? = null
    private var retired = false
    private val task = FutureTask {
        try {
            val incoming = accept()
            synchronized(this) {
                if (retired) {
                    incoming.close()
                    throw IOException("Handshake expired")
                }
                socket = incoming
            }
            authenticate(incoming, expected)
        } finally {
            expected.fill(0)
        }
    }

    fun await(alive: () -> Boolean, timeoutMs: Long = 15_000): T {
        try {
            thread(isDaemon = true, name = "clip-accept") { task.run() }
        } catch (e: Throwable) {
            expected.fill(0)
            throw e
        }
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMs)
        try {
            while (true) {
                if (!alive()) throw IOException("Helper exited before authentication")
                val remaining = deadline - System.nanoTime()
                if (remaining <= 0) throw TimeoutException()
                try {
                    task.get(minOf(remaining, TimeUnit.MILLISECONDS.toNanos(100)), TimeUnit.NANOSECONDS)
                    return synchronized(this) { checkNotNull(socket).also { socket = null } }
                } catch (_: TimeoutException) {
                    // A rejected su invocation can exit before opening a socket.
                }
            }
        } finally {
            close()
        }
    }

    @Synchronized override fun close() {
        retired = true
        val pending = socket
        socket = null
        runCatching { pending?.close() }
    }
}

internal class RootBackend(private val context: Context) : ClipboardBackend {
    override val name = "Root"
    private var child: java.lang.Process? = null
    @Volatile private var peer: LocalSocket? = null
    private var wire: ClipWire? = null
    @Volatile override var rootScreenshots = false
        private set

    override fun listen(prefs: FeaturePrefs, events: ClipboardEvents): Boolean {
        val pkg = context.packageName
        require(pkg.matches(Regex("[a-zA-Z0-9_.]+")))
        if (!rootCommand("appops set --user $myUserId $pkg WRITE_CLIPBOARD allow")) {
            DiagLog.record(DiagLog.Module.CLIPBOARD, DiagLog.Level.WARN, DiagLog.Event.PERMISSION_DENIED)
        }
        val channel = RootLaunch.connect(::close) { command -> connect(command, prefs, events) }
        wire = channel
        val connection = checkNotNull(peer)
        thread(isDaemon = true, name = "clipboard-events") {
            try {
                while (peer === connection) channel.receiveEvent(events)
            } catch (_: Exception) {
                if (peer === connection) events.disconnected()
            }
        }
        return true
    }

    private fun connect(command: List<String>, prefs: FeaturePrefs, events: ClipboardEvents): ClipWire {
        val random = SecureRandom()
        val name = ByteArray(16).also(random::nextBytes).joinToString("") { "%02x".format(it) }
        val nonce = ByteArray(32).also(random::nextBytes)
        val connection = try {
            LocalServerSocket(name).use { server ->
                val apk = context.applicationInfo.sourceDir
                require('\'' !in apk)
                val appUid = Process.myUid()
                val helper = process(*command.toTypedArray(),
                    "CLASSPATH='$apk' exec /system/bin/app_process /system/bin dev.syncclip.ClipHelper '$name' $appUid")
                child = helper
                helper.outputStream.use { it.write(nonce) }
                val handshake = RootHandshake(nonce, server::accept) { socket, expected ->
                    check(socket.peerCredentials.uid == 2000)
                    socket.soTimeout = 5000
                    val response = socket.inputStream.exact(32) {
                        socket.ancillaryFileDescriptors?.let { fds ->
                            fds.forEach { runCatching { Os.close(it) } }
                            check(fds.isEmpty())
                        }
                    }
                    try { check(MessageDigest.isEqual(expected, response)) }
                    finally { response.fill(0) }
                }
                try {
                    handshake.await({ helper.isAlive || helper.exitValue() == 0 }).also { peer = it }
                } finally {
                    // A blocked accept on another thread may outlive close(2).
                    if (peer == null) runCatching { Os.shutdown(server.fileDescriptor, OsConstants.SHUT_RDWR) }
                }
            }
        } finally {
            nonce.fill(0)
        }
        val channel = ClipWire(connection)
        channel.send(Message.CONFIG, JSONObject().put("pkg", context.packageName).put("images", prefs.backgroundImages)
            .put("files", prefs.backgroundFiles).put("screenshots", prefs.screenshotUpload).toString())
        channel.receive { type, meta, _ ->
            if (type == Message.FAILED) events.failed(ClipError.valueOf(meta))
            check(type == Message.READY)
            rootScreenshots = meta.toBooleanStrict()
        }
        connection.soTimeout = 0
        return channel
    }

    override fun fallbackText(text: String, sensitive: Boolean): Boolean {
        val channel = wire ?: return false
        channel.send(if (sensitive) Message.WRITE_SENSITIVE else Message.WRITE, text)
        return true
    }

    override fun close() {
        val socket = peer
        peer = null
        wire = null
        runCatching { socket?.close() }
        runCatching { child?.destroy() }
        child = null
    }
}

object ClipHelper {
    internal fun shutdown(
        stopScreenshots: () -> Unit, stopClipboard: () -> Unit, closeSocket: () -> Unit, exit: () -> Nothing
    ): Nothing {
        runCatching(stopScreenshots)
        runCatching(stopClipboard)
        runCatching(closeSocket)
        return exit()
    }

    @JvmStatic fun main(args: Array<String>) {
        require(Process.myUid() == 2000)
        val socket = LocalSocket()
        var clipboard: ClipboardListener? = null
        var screenshots: RootScreenshots? = null
        try {
            val appUid = args[1].toInt()
            val nonce = System.`in`.exact(32)
            try {
                socket.connect(LocalSocketAddress(args[0], LocalSocketAddress.Namespace.ABSTRACT))
                check(socket.peerCredentials.uid == appUid)
                socket.outputStream.write(nonce)
            } finally { nonce.fill(0) }
            val channel = ClipWire(socket)
            val events = channel.events()
            try {
                channel.receive { type, meta, _ ->
                    require(type == Message.CONFIG)
                    val config = JSONObject(meta)
                    val listener = ClipboardListener(appUid, config.getString("pkg"),
                        config.getBoolean("images"), config.getBoolean("files"), events)
                    // Serialize READY before any callbacks triggered by registration.
                    synchronized(channel) {
                        listener.start()
                        clipboard = listener
                        if (config.getBoolean("screenshots")) {
                            screenshots = RootScreenshots(appUid / 100_000, events)
                        }
                        channel.send(Message.READY, (screenshots?.start() == true).toString())
                    }
                }
                while (true) channel.receive { type, text, _ ->
                    require(type == Message.WRITE || type == Message.WRITE_SENSITIVE)
                    try { clipboard!!.write(text, type == Message.WRITE_SENSITIVE) }
                    catch (_: Exception) { events.failed(ClipError.WRITE_FAILED) }
                }
            } catch (e: Exception) {
                if (clipboard == null) events.failed(ClipError.read(e))
            }
        } finally {
            // FileObserver owns a non-daemon framework thread in this app_process.
            shutdown({ screenshots?.close() }, { clipboard?.stop() }, { socket.close() }) {
                kotlin.system.exitProcess(0)
            }
        }
    }
}
