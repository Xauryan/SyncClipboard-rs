package dev.syncclip

import android.content.AttributionSource
import android.content.ClipData
import android.database.Cursor
import android.net.Uri
import android.os.*
import android.provider.OpenableColumns
import java.lang.reflect.Proxy
import java.util.concurrent.Executors

private const val SHELL_PACKAGE = "com.android.shell"

/** Only instantiated in the two UID 2000 helpers. Never resolve the foreground user. */
internal class ClipboardListener(
    appUid: Int, pkg: String, images: Boolean, files: Boolean, private val events: ClipboardEvents
) {
    init { require(Process.myUid() == 2000) }

    private val user = appUid / 100_000
    private val reader = ClipReader(pkg, user, images, files, events)
    private val api = Class.forName("android.content.IClipboard")
    private val listener = Class.forName("android.content.IOnPrimaryClipChangedListener")
    private val clipboard = run {
        val service = Class.forName("android.os.ServiceManager").getMethod("getService", String::class.java)
            .invoke(null, "clipboard")
        Class.forName("android.content.IClipboard\$Stub").getMethod("asInterface", IBinder::class.java)
            .invoke(null, service)
    }
    private val worker = Executors.newSingleThreadExecutor()
    @Volatile private var stopped = false
    private val binder = object : Binder() {
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code != IBinder.FIRST_CALL_TRANSACTION) return super.onTransact(code, data, reply, flags)
            data.enforceInterface(listener.name)
            val token = clearCallingIdentity()
            try {
                if (!stopped) {
                    events.clipboardChanged()
                    // Snapshot before the next change. A slow provider must not delay
                    // the generation notification for a subsequent local copy.
                    val clip = call("getPrimaryClip") as? ClipData
                    worker.execute { if (!stopped) reader.read { clip } }
                }
            } catch (e: Exception) {
                if (!stopped) events.failed(ClipError.read(e))
            } finally {
                restoreCallingIdentity(token)
            }
            return true
        }
    }
    private val proxy = Proxy.newProxyInstance(listener.classLoader, arrayOf(listener)) { _, method, _ ->
        if (method.name == "asBinder") binder else null
    }

    private fun call(name: String, first: Any? = null): Any? {
        val method = api.methods.single { it.name == name }
        val args = mutableListOf<Any?>()
        if (first != null) args.add(first)
        if (method.parameterCount > args.size) args.add(SHELL_PACKAGE)
        if (method.parameterTypes.getOrNull(args.size) == String::class.java) args.add(null)
        if (method.parameterCount > args.size) args.add(user) else check(user == 0 && Build.VERSION.SDK_INT == 28)
        if (method.parameterCount > args.size) args.add(0) // default device
        check(method.parameterCount == args.size)
        return method.invoke(clipboard, *args.toTypedArray())
    }

    fun start() { call("addPrimaryClipChangedListener", proxy) }
    fun write(text: String, sensitive: Boolean) { call("setPrimaryClip", labeledText(text, sensitive)) }
    fun stop() {
        stopped = true
        try { call("removePrimaryClipChangedListener", proxy) }
        finally { worker.shutdownNow() }
    }
}

/** Version-specific hidden IContentProvider signatures, with a single openFile("r"). */
internal class ShellProvider private constructor(private val provider: Any) {
    private val api = Class.forName("android.content.IContentProvider")

    private fun invoke(name: String, uri: Uri, vararg trailing: Any?): Any? {
        val method = api.methods.filter { it.name == name && Uri::class.java in it.parameterTypes }
            .maxBy { it.parameterCount }
        val args = mutableListOf<Any?>()
        when (method.parameterTypes.first()) {
            Uri::class.java -> Unit
            String::class.java -> {
                args.add(SHELL_PACKAGE)
                if (method.parameterTypes[1] == String::class.java) args.add(null)
            }
            else -> if (Build.VERSION.SDK_INT >= 31) {
                check(method.parameterTypes.first() == AttributionSource::class.java)
                args.add(AttributionSource.Builder(2000).setPackageName(SHELL_PACKAGE).build())
            } else error("Unknown provider signature")
        }
        args.add(uri)
        args.addAll(trailing)
        // Older releases also have an optional final callerToken.
        if (name == "openFile" && method.parameterCount == args.size + 1) args.add(null)
        check(method.parameterCount == args.size)
        return method.invoke(provider, *args.toTypedArray())
    }

    fun type(uri: Uri) = invoke("getType", uri) as? String
    fun open(uri: Uri) = invoke("openFile", uri, "r", null) as? ParcelFileDescriptor
    fun name(uri: Uri): String? {
        val cursor = invoke("query", uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null) as? Cursor
        return cursor?.use {
            val index = it.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (index >= 0 && it.moveToFirst()) it.getString(index) else null
        }
    }

    companion object {
        fun withProvider(authority: String, userId: Int, block: (ShellProvider) -> Unit) {
            val manager = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null)
            val methods = Class.forName("android.app.IActivityManager").methods
            val acquire = methods.single { it.name == "getContentProviderExternal" }
            val release = methods.singleOrNull { it.name == "removeContentProviderExternalAsUser" }
                ?: methods.single { it.name == "removeContentProviderExternal" }.also {
                    check(Build.VERSION.SDK_INT == 28 && userId == 0)
                }
            val token = Binder()
            val holder = if (acquire.parameterCount == 4) {
                acquire.invoke(manager, authority, userId, token, SHELL_PACKAGE)
            } else {
                acquire.invoke(manager, authority, userId, token)
            } ?: error("Provider unavailable")
            try {
                block(ShellProvider(holder.javaClass.getField("provider").get(holder) ?: error("Missing provider")))
            } finally {
                if (release.parameterCount == 3) release.invoke(manager, authority, token, userId)
                else release.invoke(manager, authority, token)
            }
        }
    }
}
