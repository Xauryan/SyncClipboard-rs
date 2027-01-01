package dev.syncclip

import android.content.Context
import java.io.Closeable
import java.io.File
import org.json.JSONObject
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
    @JvmStatic external fun waitRemoteWrite(): String?
    @JvmStatic external fun waitRevision(after: Long, timeoutMs: Int): Long
    @JvmStatic external fun notifyClipboardChanged(): Boolean
    @JvmStatic external fun onEnvironmentChanged(netAvailable: Boolean, metered: Boolean, screenOn: Boolean, batterySaver: Boolean): Boolean
    @JvmStatic external fun submitClipboardFd(rawFd: Int, mime: String, filename: String): Boolean
    @JvmStatic external fun submitScreenshotFd(rawFd: Int, mime: String, filename: String): Boolean
    @JvmStatic external fun submitOtp(code: String): Boolean
    @JvmStatic external fun exportBlobToFd(itemId: String, rawFd: Int): Boolean
    @JvmStatic external fun startMediaFetch(itemId: String): Long
    @JvmStatic external fun waitMediaFetch(jobId: Long, timeoutMs: Int): String?
    @JvmStatic external fun cancelMediaFetch(jobId: Long): Boolean

    private fun request(name: String, value: Any): JSONObject? =
        control(JSONObject().put(name, value).toString())?.let(::JSONObject)
    fun quickSnapshot(limit: Int = 12) = request("RecentItems", limit)
    fun readItemText(itemId: String) = request("ReadItemText", itemId)?.getString("Text")
    fun setEndpoint(endpoint: String) = request("SetEndpoint", endpoint)?.optBoolean("Ok") == true
    fun cacheStats() = request("CacheStats", JSONObject())?.getJSONObject("CacheStats")
    fun trimCache(targetBytes: Long) = request("TrimCache", targetBytes)?.getJSONObject("CacheStats")
    fun updateMobilePolicy(policy: MobilePolicy) = request("UpdateMobilePolicy", policy.toJson())?.optBoolean("Ok") == true
    fun ignoreSavedImage(blake3Hex: String) = request("IgnoreSavedImage", blake3Hex)?.optBoolean("Ok") == true
    fun environment(env: EnvState) = onEnvironmentChanged(env.netAvailable, env.metered, env.screenOn, env.batterySaver)

    @JvmStatic external fun awaitPending(): Boolean
    @JvmStatic external fun uiSendAction(json: String): Boolean
    @JvmStatic external fun uiPollPatch(timeoutMs: Int): String?
}

data class RemoteWrite(
    val kind: String, val itemId: String, val mime: String, val size: Long,
    val text: String?, val name: String?, val encrypted: Boolean, val generation: Long
) {
    // Avoid accidental payload disclosure from diagnostic formatting.
    override fun toString() = "RemoteWrite(redacted)"
    companion object {
        fun parse(value: String): RemoteWrite = JSONObject(value).run {
            RemoteWrite(getString("kind"), getString("item_id"), getString("mime"), getLong("size"),
                if (isNull("text")) null else getString("text"), if (isNull("name")) null else getString("name"),
                getBoolean("encrypted"), getLong("generation"))
        }
    }
}

class EngineLifecycle(
    private val start: (String, String) -> Boolean,
    private val stop: () -> Unit,
    private val waitForText: () -> String? = { Native.waitText() },
    private val detachMonitor: () -> Unit = {},
    private val waitForRemote: (() -> RemoteWrite?)? = null
) {
    private val owners = mutableSetOf<Lease>()
    private var activeHome: String? = null
    @Volatile private var reader: Thread? = null
    @Volatile private var listener: Pair<Lease, (RemoteWrite) -> Unit>? = null
    private var retiring = false
    private var retiringReader: Thread? = null

    @Suppress("PLATFORM_CLASS_MAPPED_TO_KOTLIN")
    private val monitor get() = this as java.lang.Object

    // Called under this monitor. Only the reader being joined cannot wait.
    internal fun awaitRetirementLocked(): Boolean {
        while (retiring) {
            if (Thread.currentThread() === retiringReader) return false
            try {
                monitor.wait()
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                return false
            }
        }
        return true
    }

    inner class Lease internal constructor(val home: String) : Closeable {
        override fun close() = release(this)
        fun listen(callback: (String) -> Unit) = attach(this) { it.text?.let(callback) }
        fun listenRemote(callback: (RemoteWrite) -> Unit) = attach(this, callback)
        @Volatile private var active = true
        fun isActive(): Boolean = active
        internal fun invalidate() { active = false }
    }

    @Synchronized fun acquire(
        home: String, invitation: String = "", unlock: ((String) -> Boolean)? = null
    ): Lease? {
        if (!awaitRetirementLocked()) return null
        if (owners.isEmpty()) {
            if (!(unlock?.invoke(home) ?: start(home, invitation))) return null
            activeHome = home
        } else if (activeHome != home || invitation.isNotEmpty() || unlock != null) return null
        return Lease(home).also { owners.add(it) }
    }

    @Synchronized internal fun acquirePrepared(home: String, invitation: String, boot: () -> Boolean): Lease? =
        if (owners.isEmpty()) acquire(home, invitation) { boot() } else acquire(home, invitation)

    @Synchronized fun syncOnce(home: String, timeoutMs: Int, prepare: () -> Boolean = { Native.init(home, "") }): Boolean {
        if (!awaitRetirementLocked()) return false
        if (owners.isEmpty()) {
            if (!prepare()) return false
        } else if (activeHome != home) return false
        return Native.syncOnce(timeoutMs)
    }

    fun lock(): Boolean {
        val previous = synchronized(this) {
            if (!awaitRetirementLocked() || owners.isEmpty() || !Native.lockVault()) return false
            retireLocked(alreadyStopped = true)
        }
        return finishRetirement(previous) { true }
    }

    fun retire() {
        val previous = synchronized(this) {
            if (!awaitRetirementLocked()) return
            retireLocked()
        }
        finishRetirement(previous) {}
    }

    internal fun switchProfile(
        profiles: ProfileStore, id: String, purge: () -> Boolean, open: () -> Lease?
    ): Lease? {
        val previous = synchronized(this) {
            if (!awaitRetirementLocked()) return null
            require(profiles.list().any { it.id == id })
            if (profiles.active().id == id) return open()
            retireLocked()
        }
        return finishRetirement(previous, selectProfile = {
            check(purge())
            profiles.switchTo(id)
        }, after = open)
    }

    private fun retireLocked(alreadyStopped: Boolean = false): Thread? {
        val previous = reader
        reader = null
        listener = null
        owners.forEach { it.invalidate() }
        owners.clear()
        if (activeHome != null && !alreadyStopped) stop()
        activeHome = null
        retiring = true
        retiringReader = previous
        return previous
    }

    // Never join under the lifecycle monitor. A callback can check or close
    // its lease while the releasing thread waits for it. New acquisitions
    // cannot start another engine until the old reader has drained.
    private fun <T> finishRetirement(
        previous: Thread?, selectProfile: () -> Unit = {}, after: () -> T
    ): T {
        var interrupted = false
        if (previous != null && previous !== Thread.currentThread()) {
            while (previous.isAlive) {
                try { previous.join() } catch (_: InterruptedException) { interrupted = true }
            }
        }
        if (interrupted) Thread.currentThread().interrupt()
        return synchronized(this) {
            try {
                selectProfile()
            } finally {
                retiring = false
                retiringReader = null
                monitor.notifyAll()
            }
            // open() can re-enter acquire() before waiters regain the monitor.
            after()
        }
    }

    @Synchronized private fun attach(owner: Lease, callback: (RemoteWrite) -> Unit) {
        if (owner !in owners) return
        listener = owner to callback
        if (reader?.isAlive == true) return
        val next = thread(start = false, isDaemon = true, name = "remote-clipboard") {
            while (reader === Thread.currentThread()) {
                val write = if (waitForRemote != null) waitForRemote() else waitForText()?.let {
                    RemoteWrite("text", "", "text/plain", 0, it, null, false, 0)
                }
                if (write == null || reader !== Thread.currentThread()) break
                listener?.let { (lease, notify) -> if (lease.isActive()) notify(write) }
            }
        }
        reader = next
        next.start()
    }

    private fun release(owner: Lease) {
        val previous = synchronized(this) {
            if (!owners.remove(owner)) return
            owner.invalidate()
            if (listener?.first === owner) {
                listener = null
                if (owners.isNotEmpty()) detachMonitor()
            }
            if (owners.isNotEmpty()) return
            retireLocked()
        }
        finishRetirement(previous) {}
    }
}

object Engine {
    private val lifecycle = EngineLifecycle(
        { home, invitation -> Native.init(home, invitation) && Native.start() },
        { Native.stop() },
        detachMonitor = {
            Native.onNetworkChanged(true)
            Native.onScreenStateChanged(true)
        },
        waitForRemote = { Native.waitRemoteWrite()?.let(RemoteWrite::parse) }
    )

    fun serverId(): String? = Native.status()?.let { json ->
        val state = JSONObject(json)
        if (!state.optBoolean("running")) null else listOf("pin", "space", "device", "endpoint")
            .joinToString("/") { state.getString(it) }
    }

    private fun prepare(context: Context, home: String, invitation: String): Boolean {
        DeviceKey.selectProfile(File(home).name)
        return Native.init(home, invitation) && Native.updateMobilePolicy(MobilePolicy.load(context)) &&
            Native.environment(EnvState.current(context))
    }

    fun acquire(context: Context, invitation: String = "") = synchronized(lifecycle) {
        // A pending switch may change the active home while we wait.
        if (!lifecycle.awaitRetirementLocked()) return@synchronized null
        val home = ProfileStore(context).active().home.absolutePath
        lifecycle.acquirePrepared(home, invitation) { prepare(context, home, invitation) && Native.start() }
    }

    fun acquireQuickSheet(context: Context) = acquire(context)

    fun unlock(context: Context, start: () -> Boolean) = synchronized(lifecycle) {
        if (!lifecycle.awaitRetirementLocked()) return@synchronized null
        lifecycle.acquire(ProfileStore(context).active().home.absolutePath) {
            prepare(context, it, "") && start()
        }
    }

    /** Stop the host service and retire any old push binding first. A locked
     * or unpaired selection stays active and returns null for the sign-in UI. */
    fun switchProfile(context: Context, id: String): EngineLifecycle.Lease? =
        lifecycle.switchProfile(ProfileStore(context), id, { ExportProvider.purgeAll(context) }) {
            acquire(context)
        }

    fun updateMobilePolicy(context: Context, policy: MobilePolicy) = synchronized(lifecycle) {
        policy.save(context) && Native.updateMobilePolicy(policy)
    }

    fun lock() = lifecycle.lock()

    fun syncOnce(context: Context, timeoutMs: Int): Boolean = synchronized(lifecycle) {
        if (!lifecycle.awaitRetirementLocked() || !MobilePolicy.canSyncOnce(context)) return false
        val home = ProfileStore(context).active().home.absolutePath
        lifecycle.syncOnce(home, timeoutMs) { prepare(context, home, "") }
    }
}
