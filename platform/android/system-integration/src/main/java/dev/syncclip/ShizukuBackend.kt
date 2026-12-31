package dev.syncclip

import android.content.ComponentName
import android.content.Context
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.Binder
import android.os.IBinder
import rikka.shizuku.Shizuku
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class ShizukuListener : IClipHelper.Stub() {
    private var listener: ClipboardListener? = null
    private var owner = -1
    override fun listen(userId: Int, callback: IClipCallback): Boolean {
        val uid = Binder.getCallingUid()
        check(userId == uid / 100_000 && listener == null)
        owner = uid
        val token = Binder.clearCallingIdentity()
        return try {
            callback.asBinder().linkToDeath({ destroy() }, 0)
            listener = ClipboardListener(userId) { callback.changed(it) }.also { it.start() }
            true
        } finally { Binder.restoreCallingIdentity(token) }
    }
    override fun write(text: String) {
        check(owner == Binder.getCallingUid())
        val token = Binder.clearCallingIdentity()
        try { listener?.write(text) } finally { Binder.restoreCallingIdentity(token) }
    }
    override fun destroy() {
        listener?.stop()
        kotlin.system.exitProcess(0)
    }
}

class ShizukuBackend(private val context: Context) : ClipboardBackend {
    override val name = "Shizuku"
    private val args by lazy {
        Shizuku.UserServiceArgs(ComponentName(context, ShizukuListener::class.java))
            .daemon(false).processNameSuffix("clipboard").version(1)
    }
    private var connection: ServiceConnection? = null
    @Volatile private var helper: IClipHelper? = null
    override fun listen(changed: (String) -> Unit, disconnected: () -> Unit): Boolean {
        if (!Shizuku.pingBinder() || Shizuku.checkSelfPermission() != PackageManager.PERMISSION_GRANTED) return false
        val ready = CountDownLatch(1)
        val callback = object : IClipCallback.Stub() {
            override fun changed(text: String) { changed.invoke(text) }
        }
        val service = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                helper = IClipHelper.Stub.asInterface(binder)
                ready.countDown()
            }
            override fun onServiceDisconnected(name: ComponentName) { disconnected() }
        }
        connection = service
        Shizuku.bindUserService(args, service)
        return ready.await(8, TimeUnit.SECONDS) && helper?.listen(myUserId, callback) == true
    }
    override fun write(text: String) { helper?.write(text) }
    override fun close() { connection?.let { Shizuku.unbindUserService(args, it, true) } }

    companion object {
        fun requestPermission(): Boolean = runCatching {
            check(Shizuku.pingBinder())
            if (Shizuku.checkSelfPermission() != PackageManager.PERMISSION_GRANTED)
                Shizuku.requestPermission(100)
            true
        }.getOrDefault(false)
    }
}
