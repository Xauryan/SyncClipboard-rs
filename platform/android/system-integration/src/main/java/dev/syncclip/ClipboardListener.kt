package dev.syncclip

import android.content.ClipData
import android.os.Binder
import android.os.Build
import android.os.IBinder
import android.os.Parcel
import android.os.Process
import java.lang.reflect.Proxy

/** Runs only in the authorized app_process or Shizuku user service.
 * Android has added attribution and device IDs over time. Accept only
 * known signatures, and never query the global "current user". */
internal class ClipboardListener(private val user: Int, private val changed: (String) -> Unit) {
    private val api = Class.forName("android.content.IClipboard")
    private val listener = Class.forName("android.content.IOnPrimaryClipChangedListener")
    private val clipboard = run {
        val service = Class.forName("android.os.ServiceManager").getMethod("getService", String::class.java)
            .invoke(null, "clipboard")
        Class.forName("android.content.IClipboard\$Stub").getMethod("asInterface", IBinder::class.java)
            .invoke(null, service)
    }
    private val events = object : Binder() {
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code != IBinder.FIRST_CALL_TRANSACTION) return super.onTransact(code, data, reply, flags)
            data.enforceInterface(listener.name)
            // Release the incoming Binder identity before reading as this helper.
            val token = clearCallingIdentity()
            try {
                runCatching { safeText(call("getPrimaryClip") as? ClipData)?.let(changed) }
            } finally { restoreCallingIdentity(token) }
            return true
        }
    }
    private val proxy = Proxy.newProxyInstance(listener.classLoader, arrayOf(listener)) { _, method, _ ->
        if (method.name == "asBinder") events else null
    }

    private fun call(name: String, first: Any? = null): Any? {
        val method = api.methods.single { it.name == name }
        val args = mutableListOf<Any?>()
        if (first != null) args.add(first)
        args.add(if (Process.myUid() == 0) "android" else "com.android.shell")
        if (method.parameterTypes.getOrNull(args.size) == String::class.java) args.add(null)
        if (method.parameterCount > args.size) args.add(user) else check(user == 0 && Build.VERSION.SDK_INT == 28)
        if (method.parameterCount > args.size) args.add(0) // default device
        check(method.parameterCount == args.size)
        return method.invoke(clipboard, *args.toTypedArray())
    }

    fun start() { call("addPrimaryClipChangedListener", proxy) }
    fun write(text: String) { call("setPrimaryClip", ClipData.newPlainText(LABEL, text)) }
    fun stop() { runCatching { call("removePrimaryClipChangedListener", proxy) } }
}
