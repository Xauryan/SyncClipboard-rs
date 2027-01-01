package dev.syncclip

import android.net.LocalSocket
import android.os.ParcelFileDescriptor
import android.system.Os
import java.io.EOFException
import java.io.FileDescriptor
import java.io.InputStream
import java.nio.ByteBuffer
import org.json.JSONObject

internal enum class Message(val id: Int, val fd: Boolean = false) {
    CONFIG(1), READY(2), CHANGED(3), TEXT(4), ATTACHMENT(5, true), SCREENSHOT(6, true),
    PROBE(7), FAILED(8), WRITE(9), WRITE_SENSITIVE(10)
}

internal object ClipFrame {
    const val HEADER = 6
    const val MAX = 4 * 1024 * 1024
    fun header(type: Message, size: Int): ByteArray {
        require(size in 0..MAX)
        return ByteBuffer.allocate(HEADER).put(2).put(type.id.toByte()).putInt(size).array()
    }

    fun parse(header: ByteArray): Pair<Message, Int> {
        val bytes = ByteBuffer.wrap(header)
        require(bytes.get().toInt() == 2)
        val id = bytes.get().toInt()
        val size = bytes.int
        require(size in 0..MAX)
        return Message.entries.single { it.id == id } to size
    }
}

internal fun InputStream.exact(size: Int, afterRead: () -> Unit = {}): ByteArray {
    val bytes = ByteArray(size)
    var offset = 0
    while (offset < size) {
        val count = read(bytes, offset, size - offset)
        afterRead()
        if (count <= 0) throw EOFException()
        offset += count
    }
    return bytes
}

/** No read-ahead. SCM_RIGHTS belongs to the first byte of this frame, even if
 * the header arrives in fragments. Drain descriptors on malformed input too. */
internal class ClipWire(private val socket: LocalSocket) {
    private val input = socket.inputStream
    private val output = socket.outputStream

    @Synchronized fun send(type: Message, meta: String = "", fd: ParcelFileDescriptor? = null) {
        require(type.fd == (fd != null))
        val bytes = meta.toByteArray()
        val header = ClipFrame.header(type, bytes.size)
        try {
            if (fd != null) socket.setFileDescriptorsForSend(arrayOf(fd.fileDescriptor))
            output.write(header)
        } finally {
            socket.setFileDescriptorsForSend(null)
        }
        if (bytes.isNotEmpty()) output.write(bytes)
    }

    fun receive(handle: (Message, String, ParcelFileDescriptor?) -> Unit) {
        val rights = mutableListOf<FileDescriptor>()
        fun claim() {
            socket.ancillaryFileDescriptors?.let { rights.addAll(it) }
            require(rights.size <= 1)
        }
        try {
            val (type, size) = ClipFrame.parse(input.exact(ClipFrame.HEADER, ::claim))
            require(type.fd == rights.isNotEmpty())
            val meta = input.exact(size) {
                claim()
                require(type.fd == rights.isNotEmpty())
            }.decodeToString(throwOnInvalidSequence = true)
            rights.firstOrNull()?.let(ParcelFileDescriptor::dup).use { handle(type, meta, it) }
        } finally {
            rights.forEach { runCatching { Os.close(it) } }
        }
    }

    fun events() = object : ClipboardEvents {
        override fun clipboardChanged() = send(Message.CHANGED)
        override fun text(text: String) = send(Message.TEXT, text)
        override fun probe(marker: String) = send(Message.PROBE, marker)
        override fun failed(code: ClipError) = send(Message.FAILED, code.name)
        override fun disconnected() = socket.close()
        override fun attachment(fd: ParcelFileDescriptor, mime: String, name: String, screenshot: Boolean) =
            send(if (screenshot) Message.SCREENSHOT else Message.ATTACHMENT,
                JSONObject().put("mime", mime).put("name", name).toString(), fd)
    }

    fun receiveEvent(events: ClipboardEvents) = receive { type, meta, fd ->
        when (type) {
            Message.CHANGED -> events.clipboardChanged()
            Message.TEXT -> events.text(meta)
            Message.PROBE -> events.probe(meta)
            Message.FAILED -> events.failed(ClipError.valueOf(meta))
            Message.ATTACHMENT, Message.SCREENSHOT -> {
                val info = JSONObject(meta)
                events.attachment(requireNotNull(fd), info.getString("mime"), info.getString("name"),
                    type == Message.SCREENSHOT)
            }
            else -> error("Unexpected event")
        }
    }
}
