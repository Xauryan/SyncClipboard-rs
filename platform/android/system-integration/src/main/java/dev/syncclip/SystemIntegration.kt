package dev.syncclip

import android.Manifest
import android.app.Application
import android.app.NotificationManager
import android.content.*
import android.content.pm.PackageManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

internal object Capabilities {
    private val main = Handler(Looper.getMainLooper())
    private val observers = mutableSetOf<(SyncCapabilitySnapshot) -> Unit>()
    @Volatile var value = SyncCapabilitySnapshot()
        private set

    @Synchronized fun update(change: (SyncCapabilitySnapshot) -> SyncCapabilitySnapshot) {
        val next = change(value)
        if (next == value) return
        value = next
        main.post { synchronized(this) { observers.toList() }.forEach { it(value) } }
    }

    fun observe(listener: (SyncCapabilitySnapshot) -> Unit): () -> Unit {
        synchronized(this) { observers.add(listener) }
        if (Looper.myLooper() == Looper.getMainLooper()) listener(value)
        else main.post { if (synchronized(this) { listener in observers }) listener(value) }
        return { synchronized(this) { observers.remove(listener) } }
    }

    fun error(code: ClipError) {
        val event = when (code) {
            ClipError.READ_DENIED, ClipError.MEDIA_DENIED -> DiagLog.Event.PERMISSION_DENIED
            ClipError.MEDIA_UNREADABLE, ClipError.READ_FAILED -> DiagLog.Event.READ_FAILED
            ClipError.WRITE_FAILED -> DiagLog.Event.WRITE_FAILED
            ClipError.DISCONNECTED -> DiagLog.Event.DISCONNECTED
            ClipError.INVALID_MEDIA -> DiagLog.Event.INVALID_CONTENT
            ClipError.PROBE_TIMEOUT -> DiagLog.Event.TIMEOUT
            else -> DiagLog.Event.FAILED
        }
        val module = if (code == ClipError.SCREENSHOT_WATCH_LOST) DiagLog.Module.SCREENSHOT else DiagLog.Module.CLIPBOARD
        DiagLog.record(module, DiagLog.Level.ERROR, event)
        update {
            when (code) {
                ClipError.READ_DENIED, ClipError.READ_FAILED, ClipError.PROBE_TIMEOUT ->
                    it.copy(canReadText = false, canReadImages = false)
                ClipError.MEDIA_DENIED, ClipError.MEDIA_UNREADABLE -> it.copy(canReadImages = false)
                ClipError.WRITE_FAILED -> it.copy(canWriteClipboard = false)
                else -> it
            }.copy(lastErrorCode = code.name)
        }
        if (code == ClipError.READ_DENIED || code == ClipError.READ_FAILED) ClipboardProbe.fail(code)
    }
}

/** Registration must finish before a probe can rely on the service listener. */
internal object ProbePolicy {
    enum class Listener { SERVICE, STARTING, STANDALONE }

    fun listener(state: SyncCapabilitySnapshot, attached: String?) = when {
        !state.running -> Listener.STANDALONE
        state.backendName == "未启动" || state.backendName != attached -> Listener.STARTING
        else -> Listener.SERVICE
    }

    fun <T : Any> restore(
        original: T?, stillMarker: () -> Boolean?, replace: (T) -> Unit, clear: () -> Unit,
        report: (ClipError) -> Unit
    ) {
        // A new copy made while the probe was waiting belongs to the user.
        val ours = runCatching(stillMarker).onFailure { report(ClipError.READ_FAILED) }.getOrNull()
        if (ours == false) return
        if (ours == true && original != null) {
            if (runCatching { replace(original) }.onFailure { report(ClipError.WRITE_FAILED) }.isSuccess) return
        }
        runCatching(clear).onFailure { report(ClipError.WRITE_FAILED) }
    }
}

internal object ClipboardProbe {
    private class Probe {
        val marker = PROBE_PREFIX + UUID.randomUUID()
        val latch = CountDownLatch(1)
        @Volatile var failure: ClipError? = null
    }
    private val pending = AtomicReference<Probe?>()

    fun read(marker: String) {
        val probe = pending.get() ?: return
        if (probe.marker == marker) probe.latch.countDown()
    }

    fun fail(code: ClipError) {
        val probe = pending.get() ?: return
        probe.failure = code
        probe.latch.countDown()
    }

    private fun backup(clip: ClipData): ClipData {
        val description = clip.description
        val first = clip.getItemAt(0)
        if (clip.itemCount == 1 && first.text != null && first.uri == null && first.intent == null &&
            first.htmlText == null && description.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN)) {
            return labeledText(first.text.toString(), description.sensitive())
        }
        // Preserve richer items and original flags when the app still has URI access.
        val types = Array(description.mimeTypeCount) { description.getMimeType(it) }
        val copy = ClipDescription(LABEL, types).apply { description.extras?.let { extras = it } }
        return ClipData(copy, first).apply {
            for (index in 1 until clip.itemCount) addItem(clip.getItemAt(index))
        }
    }

    fun run(context: Context): SelfTestResult {
        val state = Capabilities.value
        val mode = ProbePolicy.listener(state, SyncForegroundService.attachedName())
        val attached = mode == ProbePolicy.Listener.SERVICE
        val backend = if (attached) state.backendName else "Standard"
        fun result(ok: Boolean, written: Boolean, detail: String) =
            SelfTestResult(ok, backend, written, ok, detail)
        if (Looper.myLooper() == Looper.getMainLooper()) return result(false, false, "请在后台线程执行剪贴板自检")
        val clipboard = context.getSystemService(ClipboardManager::class.java)
        val probe = Probe()
        if (!pending.compareAndSet(null, probe)) return result(false, false, "自检正在进行")
        val original = runCatching { clipboard.primaryClip?.let(::backup) }
            .onFailure {
                DiagLog.record(DiagLog.Module.CLIPBOARD, DiagLog.Level.WARN,
                    if (it is SecurityException) DiagLog.Event.PERMISSION_DENIED else DiagLog.Event.READ_FAILED)
            }.getOrNull()
        val temporary = if (attached) null else ClipboardManager.OnPrimaryClipChangedListener {
            if (pending.get() !== probe) return@OnPrimaryClipChangedListener
            try {
                if (mode == ProbePolicy.Listener.STARTING) SyncForegroundService.notifyDuringStartup()
                val clip = clipboard.primaryClip
                if (clip != null && clip.itemCount == 1 && clip.description.label?.toString() == LABEL)
                    read(clip.getItemAt(0).text?.toString().orEmpty())
            } catch (e: Exception) { Capabilities.error(ClipError.read(e)) }
        }
        var written = false
        try {
            if (temporary != null) clipboard.addPrimaryClipChangedListener(temporary)
            clipboard.setPrimaryClip(labeledText(probe.marker, sensitive = true))
            written = true
            Capabilities.update { it.copy(canWriteClipboard = true) }
            if (!probe.latch.await(4, TimeUnit.SECONDS)) {
                Capabilities.error(ClipError.PROBE_TIMEOUT)
                return result(false, true, "写入请求已返回，监听未读回标记。请保持窗口焦点并检查系统剪贴板权限")
            }
            probe.failure?.let { return result(false, true, "监听读取失败（${it.name}），请检查剪贴板权限") }
            Capabilities.update { it.copy(canReadText = true, canWriteClipboard = true, lastErrorCode = null) }
            return result(true, true, "已通过 $backend 监听读回本次写入的标记")
        } catch (e: Exception) {
            val code = if (written) ClipError.READ_FAILED else ClipError.WRITE_FAILED
            Capabilities.error(code)
            return result(false, written, "自检失败（${code.name}），请检查系统读写剪贴板权限")
        } finally {
            pending.compareAndSet(probe, null)
            if (temporary != null) runCatching { clipboard.removePrimaryClipChangedListener(temporary) }
                .onFailure { Capabilities.error(ClipError.READ_FAILED) }
            if (written) ProbePolicy.restore(original, {
                clipboard.primaryClip?.let { current ->
                    current.itemCount == 1 && current.description.label?.toString() == LABEL &&
                        current.getItemAt(0).text?.toString() == probe.marker
                }
            }, clipboard::setPrimaryClip, clipboard::clearPrimaryClip, Capabilities::error)
        }
    }
}

internal fun mediaAccess(context: Context): PhotoAccess {
    fun granted(permission: String) = context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED
    val read = if (Build.VERSION.SDK_INT >= 33) Manifest.permission.READ_MEDIA_IMAGES
        else Manifest.permission.READ_EXTERNAL_STORAGE
    return when {
        granted(read) -> PhotoAccess.FULL
        Build.VERSION.SDK_INT >= 34 && granted(Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED) -> PhotoAccess.PARTIAL
        else -> PhotoAccess.DENIED
    }
}

/** Installed by ClipApplication. No permission requests or root access on startup. */
object SystemIntegration : SystemActions {
    internal const val ROOT_SOURCE = "Root"
    private lateinit var app: Application

    fun install(context: Context) {
        app = context.applicationContext as Application
        SystemControl.register(this)
        setSmsReceiverEnabled(app, SmsOtpReceiver.allowed(app))
    }

    private fun notification(context: Context) = ComponentName(context, OtpNotificationListenerService::class.java)
    private fun sms(context: Context) = ComponentName(context, SmsOtpReceiver::class.java)
    private fun service(context: Context) = Intent(context, SyncForegroundService::class.java)

    override fun snapshot(context: Context): SyncCapabilitySnapshot {
        val notification = isNotificationListenerEnabled(context)
        val sms = SmsOtpReceiver.allowed(context) && context.packageManager.getComponentEnabledSetting(sms(context)) ==
            PackageManager.COMPONENT_ENABLED_STATE_ENABLED
        Capabilities.update { it.copy(otpListenerEnabled = notification, smsFallbackEnabled = sms) }
        return Capabilities.value
    }

    override fun observeSnapshot(listener: (SyncCapabilitySnapshot) -> Unit): () -> Unit {
        snapshot(app)
        return Capabilities.observe(listener)
    }

    override fun startBackgroundSync(context: Context, allowRoot: Boolean) {
        context.startForegroundService(service(context).putExtra("root", allowRoot))
    }

    override fun stopBackgroundSync(context: Context) {
        context.stopService(service(context))
    }

    override fun refreshConfig(context: Context) {
        setSmsReceiverEnabled(context, SmsOtpReceiver.allowed(context))
        SyncForegroundService.refresh()
    }

    override fun runClipboardSelfTest(context: Context) = ClipboardProbe.run(context)

    override fun photoAccess(context: Context): PhotoAccess {
        val state = Capabilities.value
        return if (state.running && state.screenshotActive && state.screenshotSource == ROOT_SOURCE)
            PhotoAccess.ROOT_DIRECT else mediaAccess(context)
    }

    override fun isNotificationListenerEnabled(context: Context): Boolean =
        context.getSystemService(NotificationManager::class.java).isNotificationListenerAccessGranted(notification(context))

    override fun openNotificationListenerSettings(context: Context) {
        context.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    override fun grantNotificationListenerViaRoot(context: Context): Boolean {
        val pkg = context.packageName
        require(pkg.matches(Regex("[a-zA-Z0-9_.]+")))
        return try {
            val restricted = if (Build.VERSION.SDK_INT >= 33)
                "appops set --user $myUserId $pkg ACCESS_RESTRICTED_SETTINGS allow; " else ""
            val component = notification(context).flattenToString()
            val ok = rootCommand("${restricted}cmd notification allow_listener $component $myUserId")
            ok && snapshot(context).otpListenerEnabled
        } catch (_: Exception) {
            DiagLog.record(DiagLog.Module.OTP, DiagLog.Level.ERROR, DiagLog.Event.PERMISSION_DENIED)
            false
        }
    }

    override fun setSmsReceiverEnabled(context: Context, enabled: Boolean): Boolean {
        val allow = enabled && SmsOtpReceiver.allowed(context)
        val target = if (allow) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DISABLED
        return try {
            val manager = context.packageManager
            val component = sms(context)
            val current = manager.getComponentEnabledSetting(component)
            if (current != target && (allow || current != PackageManager.COMPONENT_ENABLED_STATE_DEFAULT))
                manager.setComponentEnabledSetting(component, target, PackageManager.DONT_KILL_APP)
            snapshot(context).smsFallbackEnabled == enabled
        } catch (_: Exception) {
            DiagLog.record(DiagLog.Module.OTP, DiagLog.Level.ERROR, DiagLog.Event.PERMISSION_DENIED)
            false
        }
    }

    override fun requestShizukuPermission() = ShizukuBackend.requestPermission()
}
