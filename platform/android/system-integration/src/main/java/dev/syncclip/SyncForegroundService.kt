package dev.syncclip

import android.app.*
import android.content.*
import android.net.*
import android.os.*
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import org.json.JSONObject

class SyncForegroundService : Service() {
    companion object {
        @Volatile private var current: SyncForegroundService? = null
        internal fun attachedName(): String? = current?.let { service ->
            if (service.active() && service.attached) service.backend?.name else null
        }

        internal fun notifyDuringStartup() {
            val service = current ?: return
            if (service.active() && !service.attached) Native.notifyClipboardChanged()
        }

        fun observe(listener: (String) -> Unit) = Capabilities.observe { listener(it.summary) }
        internal fun refresh() {
            current?.let { service ->
                service.enqueue { service.configure(FeaturePrefs.load(service)) }
            }
        }
    }

    private val main = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor()
    private val environment = Executors.newSingleThreadExecutor()
    private lateinit var connectivity: ConnectivityManager
    @Volatile private var closed = false
    @Volatile private var lease: EngineLifecycle.Lease? = null
    @Volatile private var backend: ClipboardBackend? = null
    @Volatile private var attached = false
    private var screenshots: ScreenshotWatcher? = null
    private var prefs = FeaturePrefs()

    private fun active() = !closed && lease?.isActive() == true

    private fun reportEnvironment() {
        if (closed) return
        try {
            environment.execute {
                if (active()) {
                    try { Native.environment(EnvState.current(this)) }
                    catch (_: Exception) {
                        DiagLog.record(DiagLog.Module.NETWORK, DiagLog.Level.WARN, DiagLog.Event.FAILED)
                    }
                }
            }
        } catch (_: RejectedExecutionException) { /* service retired */ }
    }

    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = reportEnvironment()
        override fun onLost(network: Network) = reportEnvironment()
        override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) = reportEnvironment()
    }
    private val power = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = reportEnvironment()
    }

    private fun enqueue(discard: () -> Unit = {}, block: () -> Unit) {
        if (closed) return discard()
        try {
            worker.execute {
                if (closed) discard() else try { block() }
                catch (_: Exception) {
                    DiagLog.record(DiagLog.Module.ENGINE, DiagLog.Level.ERROR, DiagLog.Event.FAILED)
                }
            }
        } catch (_: RejectedExecutionException) { discard() }
    }

    private fun status(summary: String) {
        main.post {
            if (closed) return@post
            Capabilities.update { it.copy(running = true, summary = summary) }
            foreground(summary)
        }
    }

    private fun foreground(summary: String) {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("sync", "剪贴板同步", NotificationManager.IMPORTANCE_LOW))
        startForeground(1, Notification.Builder(this, "sync")
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("SyncClipboard")
            .setContentText("剪贴板同步 · $summary")
            .setOngoing(true).build())
    }

    private fun events(candidate: ClipboardBackend) = object : ClipboardEvents {
        private fun listening() = active() && backend === candidate

        private fun canSubmitMedia(): Boolean {
            if (!listening()) return false
            val state = Native.status()?.let(::JSONObject) ?: return false
            return state.optBoolean("running") && !ClipboardAdmission.paused(state.optString("pause_reason"))
        }

        override fun clipboardChanged() {
            // Never queue generation bumps behind export, provider I/O or a pending write.
            if (listening()) Native.notifyClipboardChanged()
        }

        override fun text(text: String) = enqueue {
            if (!listening()) return@enqueue
            Capabilities.update { it.copy(canReadText = true) }
            if (!OtpSync.clipboard(text, FeaturePrefs.load(this@SyncForegroundService).otpEnabled))
                DiagLog.record(DiagLog.Module.CLIPBOARD, DiagLog.Level.WARN, DiagLog.Event.SKIPPED)
        }

        override fun attachment(fd: ParcelFileDescriptor, mime: String, name: String, screenshot: Boolean) {
            if (!listening()) return
            val owned = try { ParcelFileDescriptor.dup(fd.fileDescriptor) }
            catch (_: Exception) {
                return failed(if (screenshot) ClipError.SCREENSHOT_READ_FAILED else ClipError.MEDIA_UNREADABLE)
            }
            enqueue(discard = { owned.close() }) {
                owned.use {
                    if (!listening()) return@use
                    val current = FeaturePrefs.load(this@SyncForegroundService)
                    try {
                        if (screenshot) {
                            if (candidate is RootBackend && current.screenshotUpload)
                                ScreenshotWatcher.submit(it, mime, name) { listening() }
                            return@use
                        }
                        val size = it.verifyReadable(mime)
                        if (!ClipboardAdmission.accepts(mime, true, size, current) || !canSubmitMedia()) return@use
                        val file = ClipboardAdmission.fileName(name)
                        val ok = if (ClipboardAdmission.image(mime)) {
                            Capabilities.update { snapshot -> snapshot.copy(canReadImages = true) }
                            Native.submitClipboardFd(it.detachFd(), mime, file)
                        } else {
                            Native.submitFd(it.detachFd(), mime, file)
                        }
                        // The environment may have paused the engine during the import.
                        if (!ok && canSubmitMedia()) failed(ClipError.INVALID_MEDIA)
                    } catch (e: Exception) {
                        failed(if (screenshot) ClipError.SCREENSHOT_READ_FAILED else ClipError.read(e, true))
                    }
                }
            }
        }

        override fun probe(marker: String) {
            if (listening()) ClipboardProbe.read(marker)
        }

        override fun failed(code: ClipError) {
            if (!listening()) return
            reportCaptureFailure(code, Capabilities::error) {
                enqueue { if (listening()) startScreenshots(false) }
            }
        }

        override fun disconnected() = enqueue {
            if (listening()) {
                Capabilities.error(ClipError.DISCONNECTED)
                closeBackend()
                chooseBackend(false, candidate is RootBackend)
            }
        }
    }

    private fun startScreenshots(root: Boolean) {
        screenshots?.close()
        screenshots = null
        val enabled = prefs.screenshotUpload
        // Keep the observer on fully authorized devices too. It covers OEM
        // directories outside the two root watches and silent watch failures.
        if (enabled && mediaAccess(this) == PhotoAccess.FULL) {
            val watcher = ScreenshotWatcher(this, ::active)
            if (watcher.start()) screenshots = watcher else watcher.close()
        }
        val source = when {
            !enabled -> "未开启"
            root -> SystemIntegration.ROOT_SOURCE
            screenshots != null -> "MediaStore"
            else -> "需要完整照片权限"
        }
        Capabilities.update { it.copy(screenshotActive = enabled && (root || screenshots != null), screenshotSource = source) }
    }

    private fun closeBackend() {
        val old = backend
        attached = false
        backend = null
        try { old?.close() }
        catch (_: Exception) { Capabilities.error(ClipError.DISCONNECTED) }
    }

    private fun configure(config: FeaturePrefs) {
        if (!active()) return
        prefs = config
        closeBackend()
        screenshots?.close()
        screenshots = null
        Capabilities.update { it.copy(lastErrorCode = null, canReadText = false, canReadImages = false,
            screenshotActive = false, screenshotSource = "未开启") }
        reportEnvironment()
        chooseBackend(config.allowRoot, true)
    }

    private fun chooseBackend(root: Boolean, shizuku: Boolean) {
        val candidates = buildList<ClipboardBackend> {
            if (root) add(RootBackend(this@SyncForegroundService))
            if (shizuku) add(ShizukuConnection(this@SyncForegroundService))
            add(StandardListener(this@SyncForegroundService))
        }
        for (candidate in candidates) {
            if (!active()) return
            backend = candidate
            val connected = try { candidate.listen(prefs, events(candidate)) }
            catch (e: Exception) {
                Capabilities.error(when (candidate) {
                    is RootBackend -> ClipError.ROOT_FAILED
                    is ShizukuConnection -> ClipError.SHIZUKU_FAILED
                    else -> ClipError.read(e)
                })
                false
            }
            if (connected && active()) {
                attached = true
                val manual = candidate is StandardListener && Build.VERSION.SDK_INT >= 29
                Capabilities.update { it.copy(backendName = candidate.name,
                    canReadText = !manual, canReadImages = !manual && prefs.backgroundImages) }
                startScreenshots(candidate.rootScreenshots)
                status(if (manual) "仅前台读取 · Standard" else "正在监听 · ${candidate.name}")
                return
            }
            closeBackend()
        }
        if (active()) {
            startScreenshots(false)
            status("剪贴板监听不可用")
        }
    }

    private fun mayWrite(write: RemoteWrite): Boolean {
        if (!active()) return false
        val allowEncryptedImage = write.kind == "image" && write.encrypted && MobilePolicy.load(this).e2eeAutoWriteImages
        val state = Native.status()?.let(::JSONObject) ?: return false
        return active() && state.optBoolean("running") && RemoteAdmission.write(write,
            state.getLong("local_clipboard_generation"), state.getBoolean("encrypted"), allowEncryptedImage)
    }

    private fun remote(write: RemoteWrite) {
        if (!active()) return
        val media = write.kind == "image" || write.kind == "file"
        if (media && RemoteAdmission.save(write, FeaturePrefs.load(this).autoSaveMedia) && active()) {
            val fallback = if (write.kind == "image") "SyncClipboard.${write.mime.substringAfter('/')}" else "shared.bin"
            val name = ClipboardAdmission.fileName(write.name, fallback)
            if (MediaStoreSaver.save(this, write.itemId, name, automatic = true) == null)
                DiagLog.record(DiagLog.Module.MEDIA, DiagLog.Level.WARN, DiagLog.Event.WRITE_FAILED)
        }
        if (!mayWrite(write)) return
        try {
            val clipboard = getSystemService(ClipboardManager::class.java)
            val data = when {
                media -> {
                    val uri = ExportProvider.export(this, write.itemId) ?: return Capabilities.error(ClipError.WRITE_FAILED)
                    ExportProvider.clipboardData(this, uri, write.encrypted)
                }
                write.kind == "text" && write.text != null -> labeledText(requireNotNull(write.text), write.encrypted)
                else -> return
            }
            if (!mayWrite(write)) return
            clipboard.setPrimaryClip(data)
            Capabilities.update { it.copy(canWriteClipboard = true) }
        } catch (_: Exception) {
            Capabilities.error(ClipError.WRITE_FAILED)
            val text = write.text ?: return
            if (write.kind == "text" && mayWrite(write)) {
                try {
                    if (backend?.fallbackText(text, write.encrypted) == true)
                        Capabilities.update { it.copy(canWriteClipboard = true) }
                } catch (_: Exception) { Capabilities.error(ClipError.WRITE_FAILED) }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        current = this
        foreground("正在连接")
        Capabilities.update { it.copy(running = true, summary = "正在连接") }
        connectivity = getSystemService(ConnectivityManager::class.java)
        connectivity.registerDefaultNetworkCallback(network)
        val powerFilter = IntentFilter(Intent.ACTION_SCREEN_ON).apply {
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED)
        }
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(power, powerFilter, Context.RECEIVER_NOT_EXPORTED)
        else registerReceiver(power, powerFilter)
        enqueue {
            val owner = try { Engine.acquire(applicationContext) }
            catch (_: Exception) { null }
            if (owner == null) {
                DiagLog.record(DiagLog.Module.ENGINE, DiagLog.Level.ERROR, DiagLog.Event.FAILED)
                stopSelf()
                return@enqueue
            }
            lease = owner
            if (!active()) return@enqueue
            Native.environment(EnvState.current(this))
            owner.listenRemote { write -> enqueue { if (owner.isActive()) remote(write) } }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        enqueue {
            val config = FeaturePrefs.load(this)
            configure(config.copy(allowRoot = intent?.getBooleanExtra("root", config.allowRoot) ?: config.allowRoot))
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        closed = true
        current = null
        Capabilities.update { SyncCapabilitySnapshot(otpListenerEnabled = it.otpListenerEnabled,
            smsFallbackEnabled = it.smsFallbackEnabled) }
        connectivity.unregisterNetworkCallback(network)
        unregisterReceiver(power)
        environment.shutdownNow()
        worker.execute {
            try {
                closeBackend()
                screenshots?.close()
            } finally {
                lease?.close()
                lease = null
            }
        }
        worker.shutdown()
        super.onDestroy()
    }
    override fun onBind(intent: Intent?): IBinder? = null
}
