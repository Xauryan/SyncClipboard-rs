package dev.syncclip

import android.content.Context
import android.net.LocalServerSocket
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.Process
import android.system.Os
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

private fun DataInputStream.readFrame(): String {
    val size = readInt()
    require(size in 1..4_194_304)
    return ByteArray(size).also { readFully(it) }.decodeToString()
}
private fun DataOutputStream.send(text: String) {
    val bytes = text.toByteArray()
    if (bytes.size !in 1..4_194_304) return
    synchronized(this) { writeInt(bytes.size); write(bytes); flush() }
}

internal class RootBackend(private val context: Context) : ClipboardBackend {
    override val name = "Root"
    private var process: java.lang.Process? = null
    private var peer: LocalSocket? = null
    private var out: DataOutputStream? = null

    override fun listen(changed: (String) -> Unit, disconnected: () -> Unit): Boolean {
        val dir = File(context.filesDir, "helper").apply { mkdirs() }
        Os.chmod(dir.path, 0x1c0) // 0700
        val path = File(dir, "clipboard.sock")
        path.delete()
        val socket = LocalSocket()
        socket.bind(LocalSocketAddress(path.path, LocalSocketAddress.Namespace.FILESYSTEM))
        Os.chmod(path.path, 0x1c0)
        val server = LocalServerSocket(socket.fileDescriptor)
        try {
            val apk = context.applicationInfo.sourceDir
            require(!apk.contains("'") && !path.path.contains("'"))
            val uid = Process.myUid()
            process = ProcessBuilder("su", "-c",
                "CLASSPATH='$apk' exec /system/bin/app_process /system/bin dev.syncclip.RootHelper '${path.path}' $uid")
                .redirectOutput(File("/dev/null"))
                .redirectError(File("/dev/null"))
                .start()
            val accept = FutureTask {
                val connection = server.accept()
                // getPeerCredentials performs SO_PEERCRED on the connected UDS.
                if (connection.peerCredentials.uid != 0) {
                    connection.close()
                    error("Unexpected helper UID")
                }
                connection
            }
            thread(isDaemon = true) { accept.run() }
            val connection = accept.get(15, TimeUnit.SECONDS)
            peer = connection
            connection.soTimeout = 5000
            val input = DataInputStream(connection.inputStream)
            check(input.readInt() == myUserId)
            connection.soTimeout = 0
            out = DataOutputStream(connection.outputStream)
            thread(isDaemon = true, name = "clipboard-events") {
                runCatching { while (true) changed(input.readFrame()) }
                disconnected()
            }
            return true
        } finally {
            runCatching { server.close() }
            runCatching { socket.close() }
            path.delete()
        }
    }

    override fun write(text: String) { out?.send(text) }
    override fun close() {
        runCatching { peer?.close() }
        process?.destroy()
    }
}

object RootHelper {
    @JvmStatic fun main(args: Array<String>) {
        require(Process.myUid() == 0)
        val appUid = args[1].toInt()
        val user = appUid / 100_000
        LocalSocket().use { socket ->
            socket.connect(LocalSocketAddress(args[0], LocalSocketAddress.Namespace.FILESYSTEM))
            check(socket.peerCredentials.uid == appUid)
            val input = DataInputStream(socket.inputStream)
            val output = DataOutputStream(socket.outputStream)
            val clipboard = ClipboardListener(user) { output.send(it) }
            synchronized(output) {
                clipboard.start()
                output.writeInt(user)
                output.flush()
            }
            try { while (true) clipboard.write(input.readFrame()) }
            finally { clipboard.stop() }
        }
    }
}
