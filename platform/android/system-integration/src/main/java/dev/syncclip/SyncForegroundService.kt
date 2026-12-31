package dev.syncclip

import android.app.*
import android.content.*
import android.net.*
import android.os.*
import java.util.concurrent.Executors

class SyncForegroundService : Service() {
    // Service and UI live in the same process. Only the main thread publishes
    // capability changes, including a fallback after a privileged listener dies.
    companion object {
        private var capability = "后台监听未启动"
        private val observers = mutableSetOf<(String) -> Unit>()

        fun observe(listener: (String) -> Unit): () -> Unit {
            observers.add(listener)
            listener(capability)
            return { observers.remove(listener) }
        }

        private fun report(value: String) {
            capability = value
            observers.toList().forEach { it(value) }
        }
    }

    private val main = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor()
    private var lease: EngineLifecycle.Lease? = null
    private lateinit var connectivity: ConnectivityManager
    private var backend: ClipboardBackend? = null
    private var current: Network? = null
    @Volatile private var closed = false

    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(value: Network) {
            current = value
            enqueue { Native.onNetworkChanged(true) }
        }
        override fun onLost(value: Network) {
            if (current == value) {
                current = null
                enqueue { Native.onNetworkChanged(false) }
            }
        }
    }
    private val screen = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            enqueue { Native.onScreenStateChanged(intent.action == Intent.ACTION_SCREEN_ON) }
        }
    }

    private fun enqueue(block: () -> Unit) {
        if (!closed) runCatching { worker.execute { if (!closed) block() } }
    }

    private fun status(name: String) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            main.post { if (!closed) status(name) }
            return
        }
        report(name)
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("sync", "剪贴板同步", NotificationManager.IMPORTANCE_LOW))
        startForeground(1, Notification.Builder(this, "sync")
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("SyncClipboard")
            .setContentText("剪贴板同步 · $name")
            .setOngoing(true).build())
    }

    private fun chooseBackend(allowRoot: Boolean, allowShizuku: Boolean) {
        val candidates = buildList<ClipboardBackend> {
            if (allowRoot) add(RootBackend(this@SyncForegroundService))
            if (allowShizuku) add(ShizukuBackend(this@SyncForegroundService))
        }
        for (candidate in candidates) {
            val connected = runCatching {
                candidate.listen({ text ->
                    enqueue { if (backend === candidate) Native.submitText(text) }
                }, {
                    enqueue {
                        if (backend === candidate) {
                            runCatching { candidate.close() }
                            chooseBackend(false, candidate is RootBackend)
                        }
                    }
                })
            }.getOrDefault(false)
            if (connected && !closed) {
                backend = candidate
                status("正在监听 · ${candidate.name}")
                return
            }
            runCatching { candidate.close() }
            if (closed) return
        }
        backend = null
        status("仅手动入口")
    }

    override fun onCreate() {
        super.onCreate()
        status("正在连接")
        connectivity = getSystemService(ConnectivityManager::class.java)
        enqueue {
            val owner = Engine.acquire(applicationContext)
            if (owner == null) { stopSelf(); return@enqueue }
            lease = owner
            if (closed) return@enqueue
            Native.onScreenStateChanged(getSystemService(PowerManager::class.java).isInteractive)
            Native.onNetworkChanged(connectivity.activeNetwork != null)
            owner.listen { text ->
                enqueue { backend?.let { runCatching { it.write(text) } } }
            }
        }
        connectivity.registerDefaultNetworkCallback(network)
        registerReceiver(screen, IntentFilter(Intent.ACTION_SCREEN_ON).apply { addAction(Intent.ACTION_SCREEN_OFF) })
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val root = intent?.getBooleanExtra("root", false) == true
        enqueue {
            if (lease == null) return@enqueue
            runCatching { backend?.close() }
            chooseBackend(root, true)
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        closed = true
        report("后台监听未启动")
        connectivity.unregisterNetworkCallback(network)
        unregisterReceiver(screen)
        worker.execute {
            runCatching { backend?.close() }
            lease?.close()
            lease = null
        }
        worker.shutdown()
        super.onDestroy()
    }
    override fun onBind(intent: Intent?): IBinder? = null
}
