package dev.syncclip

import android.content.Context
import java.io.Closeable
import java.io.File
import kotlin.concurrent.thread

object Native {
    init { System.loadLibrary("sc_ffi_android") }
    @JvmStatic external fun init(home: String, invitation: String): Boolean
    @JvmStatic external fun start(): Boolean
    @JvmStatic external fun status(): String?
    @JvmStatic external fun control(json: String): String?
    @JvmStatic external fun parseInvitation(uri: String, endpoint: String): String?
    @JvmStatic external fun pairVault(uri: String, create: Boolean, admin: String, pass: ByteArray, remember: Boolean): Boolean
    @JvmStatic external fun unlockVault(pass: ByteArray): Boolean
    @JvmStatic external fun lockVault(): Boolean
    @JvmStatic external fun changePassphrase(current: ByteArray, next: ByteArray): Boolean
    @JvmStatic external fun setKeystore(enabled: Boolean, pass: ByteArray): Boolean
    @JvmStatic external fun recoveryCode(): ByteArray?
    @JvmStatic external fun recoverVault(code: ByteArray): Boolean
    @JvmStatic external fun imageBytes(itemId: String): ByteArray?
    @JvmStatic external fun imageShare(itemId: String): String?
    @JvmStatic external fun syncOnce(timeoutMs: Int): Boolean
    @JvmStatic external fun registerPushToken(token: String, fid: String): Boolean
    @JvmStatic external fun unregisterPushToken(): Boolean

    // Called synchronously from the Rust OsKeystore adapter.
    @JvmStatic private fun wrapKey(bytes: ByteArray) = DeviceKey.wrap(bytes)
    @JvmStatic private fun unwrapKey(bytes: ByteArray) = DeviceKey.unwrap(bytes)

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

    @Synchronized fun acquire(
        home: String, invitation: String = "", unlock: ((String) -> Boolean)? = null
    ): Lease? {
        if (owners.isEmpty()) {
            if (!(unlock?.invoke(home) ?: start(home, invitation))) return null
            stopping = false
        } else if (invitation.isNotEmpty() || unlock != null) return null
        return Lease().also { owners.add(it) }
    }

    @Synchronized fun syncOnce(home: String, timeoutMs: Int): Boolean {
        if (owners.isEmpty() && !Native.init(home, "")) return false
        return Native.syncOnce(timeoutMs)
    }

    @Synchronized fun lock(): Boolean {
        if (owners.isEmpty() || !Native.lockVault()) return false
        owners.clear()
        listener = null
        stopping = true
        reader?.join()
        reader = null
        return true
    }

    // waitText blocks until a remote write or native shutdown. Keep one reader
    // per engine, detach the service immediately and never compete for events
    // with a stale service thread after a restart.
    @Synchronized private fun attach(owner: Lease, callback: (String) -> Unit) {
        if (owner !in owners) return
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
    fun serverId(): String? = Native.status()?.let { json ->
        val state = org.json.JSONObject(json)
        if (!state.optBoolean("running")) null else listOf("pin", "space", "device", "endpoint")
            .joinToString("/") { state.getString(it) }
    }

    private fun home(context: Context) = File(context.filesDir, "engine").absolutePath
    fun acquire(context: Context, invitation: String = "") = lifecycle.acquire(home(context), invitation)
    fun unlock(context: Context, start: () -> Boolean) = lifecycle.acquire(home(context)) {
        Native.init(it, "") && start()
    }
    fun lock() = lifecycle.lock()
    fun syncOnce(context: Context, timeoutMs: Int) = lifecycle.syncOnce(home(context), timeoutMs)
}
