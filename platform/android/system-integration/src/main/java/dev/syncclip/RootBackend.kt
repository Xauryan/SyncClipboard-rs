package dev.syncclip

import android.content.Context
import android.net.LocalServerSocket
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.Process
import android.system.Os
import java.io.File
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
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
        val random = SecureRandom()
        val name = ByteArray(16).also(random::nextBytes).joinToString("") { "%02x".format(it) }
        val nonce = ByteArray(32).also(random::nextBytes)
        val connection = try {
            LocalServerSocket(name).use { server ->
                val apk = context.applicationInfo.sourceDir
                require('\'' !in apk)
                val appUid = Process.myUid()
                val helper = process("su", "2000", "-g", "2000", "-G", "1015,1023,9997", "-c",
                    "CLASSPATH='$apk' exec /system/bin/app_process /system/bin dev.syncclip.ClipHelper '$name' $appUid")
                child = helper
                helper.outputStream.use { it.write(nonce) }
                val accept = FutureTask {
                    val socket = server.accept()
                    try {
                        check(socket.peerCredentials.uid == 2000)
                        socket.soTimeout = 5000
                        val response = socket.inputStream.exact(32) {
                            socket.ancillaryFileDescriptors?.let { fds ->
                                fds.forEach { Os.close(it) }
                                check(fds.isEmpty())
                            }
                        }
                        check(MessageDigest.isEqual(nonce, response))
                        socket
                    } catch (e: Exception) {
                        socket.close()
                        throw e
                    }
                }
                thread(isDaemon = true, name = "clip-accept") { accept.run() }
                accept.get(15, TimeUnit.SECONDS)
            }
        } finally {
            nonce.fill(0)
        }
        peer = connection
        val channel = ClipWire(connection)
        wire = channel
        channel.send(Message.CONFIG, JSONObject().put("pkg", pkg).put("images", prefs.backgroundImages)
            .put("files", prefs.backgroundFiles).put("screenshots", prefs.screenshotUpload).toString())
        channel.receive { type, meta, _ ->
            if (type == Message.FAILED) events.failed(ClipError.valueOf(meta))
            check(type == Message.READY)
            rootScreenshots = meta.toBooleanStrict()
        }
        connection.soTimeout = 0
        thread(isDaemon = true, name = "clipboard-events") {
            try {
                while (peer === connection) channel.receiveEvent(events)
            } catch (_: Exception) {
                if (peer === connection) events.disconnected()
            }
        }
        return true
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
        try { socket?.close() }
        finally { child?.destroy() }
    }
}

object ClipHelper {
    @JvmStatic fun main(args: Array<String>) {
        require(Process.myUid() == 2000)
        val appUid = args[1].toInt()
        val nonce = System.`in`.exact(32)
        LocalSocket().use { socket ->
            socket.connect(LocalSocketAddress(args[0], LocalSocketAddress.Namespace.ABSTRACT))
            check(socket.peerCredentials.uid == appUid)
            socket.outputStream.write(nonce)
            nonce.fill(0)
            val channel = ClipWire(socket)
            val events = channel.events()
            var clipboard: ClipboardListener? = null
            var screenshots: RootScreenshots? = null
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
            } finally {
                screenshots?.close()
                clipboard?.stop()
            }
        }
    }
}
