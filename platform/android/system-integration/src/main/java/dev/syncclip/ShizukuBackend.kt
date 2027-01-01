package dev.syncclip

import android.content.ComponentName
import android.content.Context
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import rikka.shizuku.Shizuku
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class ShizukuListener : IClipHelper.Stub() {
    private var listener: ClipboardListener? = null
    private var owner = -1

    @Synchronized override fun listen(
        appUid: Int, packageName: String, images: Boolean, files: Boolean, callback: IClipCallback
    ): Boolean {
        check(Process.myUid() == 2000 && appUid == Binder.getCallingUid() && owner == -1)
        owner = appUid
        val token = Binder.clearCallingIdentity()
        return try {
            callback.asBinder().linkToDeath({ destroy() }, 0)
            val events = object : ClipboardEvents {
                override fun clipboardChanged() = callback.clipboardChanged()
                override fun text(text: String) = callback.changedText(text)
                override fun probe(marker: String) = callback.probeRead(marker)
                override fun failed(code: ClipError) = callback.failed(code.name)
                override fun disconnected() = destroy()
                override fun attachment(fd: ParcelFileDescriptor, mime: String, name: String, screenshot: Boolean) {
                    if (screenshot) callback.screenshotFile(fd, mime, name)
                    else callback.changedAttachment(fd, mime, name)
                }
            }
            listener = ClipboardListener(appUid, packageName, images, files, events).also { it.start() }
            true
        } catch (e: Exception) {
            callback.failed(ClipError.read(e).name)
            false
        } finally { Binder.restoreCallingIdentity(token) }
    }

    override fun writeText(text: String, sensitive: Boolean): Boolean {
        check(owner == Binder.getCallingUid())
        val token = Binder.clearCallingIdentity()
        try {
            val clipboard = listener ?: return false
            clipboard.write(text, sensitive)
            return true
        } finally { Binder.restoreCallingIdentity(token) }
    }

    override fun destroy() {
        Binder.clearCallingIdentity()
        try { listener?.stop() }
        finally { kotlin.system.exitProcess(0) }
    }
}

object ShizukuBackend {
    fun requestPermission(): Boolean = try {
        check(Shizuku.pingBinder())
        if (Shizuku.checkSelfPermission() != PackageManager.PERMISSION_GRANTED) Shizuku.requestPermission(100)
        true
    } catch (_: Exception) {
        Capabilities.error(ClipError.SHIZUKU_FAILED)
        false
    }
}

internal class ShizukuConnection(private val context: Context) : ClipboardBackend {
    override val name = "Shizuku"
    private val args = Shizuku.UserServiceArgs(ComponentName(context, ShizukuListener::class.java))
        .daemon(false).processNameSuffix("clipboard").version(2)
    private var connection: ServiceConnection? = null
    @Volatile private var helper: IClipHelper? = null

    override fun listen(prefs: FeaturePrefs, events: ClipboardEvents): Boolean {
        if (!Shizuku.pingBinder() || Shizuku.checkSelfPermission() != PackageManager.PERMISSION_GRANTED) return false
        val ready = CountDownLatch(1)
        val callback = object : IClipCallback.Stub() {
            override fun clipboardChanged() { events.clipboardChanged() }
            override fun changedText(text: String) { events.text(text) }
            override fun probeRead(marker: String) { events.probe(marker) }
            override fun failed(code: String) { events.failed(ClipError.valueOf(code)) }
            override fun changedAttachment(pfd: ParcelFileDescriptor, mime: String, displayName: String) {
                pfd.use { events.attachment(it, mime, displayName) }
            }
            override fun screenshotFile(pfd: ParcelFileDescriptor, mime: String, displayName: String) {
                pfd.use { events.attachment(it, mime, displayName, true) }
            }
        }
        val service = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                helper = IClipHelper.Stub.asInterface(binder)
                ready.countDown()
            }
            override fun onServiceDisconnected(name: ComponentName) {
                helper = null
                events.disconnected()
            }
        }
        connection = service
        Shizuku.bindUserService(args, service)
        return ready.await(8, TimeUnit.SECONDS) && helper?.listen(Process.myUid(), context.packageName,
            prefs.backgroundImages, prefs.backgroundFiles, callback) == true
    }

    override fun fallbackText(text: String, sensitive: Boolean) = helper?.writeText(text, sensitive) == true
    override fun close() {
        connection?.let { Shizuku.unbindUserService(args, it, true) }
        helper = null
    }
}
