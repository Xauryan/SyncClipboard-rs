package dev.syncclip

import android.content.Context
import java.io.Closeable
import java.io.File
import kotlin.concurrent.thread

object Native {
    init { System.loadLibrary("sc_ffi_android") }
    @JvmStatic external fun init(home: String, invitation: String): Boolean
    @JvmStatic external fun start(): Boolean
    @JvmStatic external fun stop(): Boolean
    @JvmStatic external fun onNetworkChanged(available: Boolean): Boolean
    @JvmStatic external fun onScreenStateChanged(on: Boolean): Boolean
    @JvmStatic external fun submitText(text: String): Boolean
    // Ownership transfers at entry, even if MIME or filename validation fails.
    @JvmStatic external fun submitFd(rawFd: Int, mime: String, filename: String): Boolean
    @JvmStatic external fun exportBlobToPath(item: String, path: String): Boolean
    @JvmStatic external fun pullText(): String?
    @JvmStatic external fun waitText(): String?
    @JvmStatic external fun awaitPending(): Boolean
    @JvmStatic external fun uiSendAction(json: String): Boolean
    @JvmStatic external fun uiPollPatch(timeoutMs: Int): String?
}

// Acquire and release are serialized on background callers. Lease identity
// makes a duplicate close harmless even after a stop and subsequent restart.
class EngineLifecycle(
    private val start: (String, String) -> Boolean,
    private val stop: () -> Unit,
    private val waitForText: () -> String? = { Native.waitText() },
    private val detachMonitor: () -> Unit = {}
) {
    private val owners = mutableSetOf<Lease>()
    private var reader: Thread? = null
    @Volatile private var listener: Pair<Lease, (String) -> Unit>? = null
    @Volatile private var stopping = false

    inner class Lease internal constructor() : Closeable {
        override fun close() = release(this)
        fun listen(callback: (String) -> Unit) = attach(this, callback)
    }

    @Synchronized fun acquire(home: String, invitation: String = ""): Lease? {
        if (owners.isEmpty()) {
            if (!start(home, invitation)) return null
            stopping = false
        } else if (invitation.isNotEmpty()) return null
        return Lease().also { owners.add(it) }
    }

    // waitText blocks until a remote write or native shutdown. Keep one reader
    // per engine, detach the service immediately and never compete for events
    // with a stale service thread after a restart.
    @Synchronized private fun attach(owner: Lease, callback: (String) -> Unit) {
        check(owner in owners)
        listener = owner to callback
        if (reader?.isAlive == true) return
        reader = thread(isDaemon = true, name = "remote-clipboard") {
            while (!stopping) {
                val text = waitForText() ?: break
                listener?.second?.invoke(text)
            }
        }
    }

    @Synchronized private fun release(owner: Lease) {
        if (!owners.remove(owner)) return
        if (listener?.first === owner) {
            listener = null
            if (owners.isNotEmpty()) detachMonitor()
        }
        if (owners.isNotEmpty()) return
        stopping = true
        stop()
        reader?.join()
        reader = null
    }
}

object Engine {
    private val lifecycle = EngineLifecycle(
        { home, invitation -> Native.init(home, invitation) && Native.start() },
        { Native.stop() },
        detachMonitor = {
            // With no service to deliver future callbacks, release any offline
            // or screen-off gate it set. The client resumes normal reconnects.
            Native.onNetworkChanged(true)
            Native.onScreenStateChanged(true)
        }
    )
    fun acquire(context: Context, invitation: String = "") =
        lifecycle.acquire(File(context.filesDir, "engine").absolutePath, invitation)
}
