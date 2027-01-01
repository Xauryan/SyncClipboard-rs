package dev.syncclip

import android.os.Build
import android.os.FileObserver
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import java.io.File
import java.util.concurrent.Executors

internal fun quickSheetSubtitle(locked: Boolean, encrypted: Boolean) = when {
    locked -> "解锁后查看"
    encrypted -> "加密空间"
    else -> "点击查看最近记录"
}

internal fun privateSpace(home: File) = File(home, "vault").exists() || File(home, "locked").exists()

class QuickSheetTileService : TileService() {
    private var listening = false
    private var encrypted = true
    private val worker = Executors.newSingleThreadExecutor()
    private var registry: FileObserver? = null
    private var profile: FileObserver? = null

    // The service can stay bound across several expansions and profile switches.
    // Cache only the privacy bit. Neither status() nor a snapshot is needed.
    override fun onCreate() {
        super.onCreate()
        worker.execute {
            registry = observe(filesDir, "profiles.json")
            refresh()
        }
    }

    @Suppress("DEPRECATION") // The File constructor requires API 29.
    private fun observe(dir: File, vararg names: String) = object : FileObserver(
        dir.absolutePath, FileObserver.MOVED_TO or FileObserver.CREATE or FileObserver.DELETE
    ) {
        override fun onEvent(event: Int, path: String?) {
            if (path in names) mainExecutor.execute {
                if (!worker.isShutdown) worker.execute { refresh() }
            }
        }
    }.apply { startWatching() }

    private fun refresh() {
        val protectedSpace = runCatching {
            val home = ProfileStore(this).active().home
            profile?.stopWatching()
            profile = observe(home, "vault", "locked")
            privateSpace(home)
        }.getOrDefault(true)
        mainExecutor.execute {
            encrypted = protectedSpace
            if (listening) update()
        }
    }

    override fun onStartListening() {
        listening = true
        update()
    }

    private fun update() {
        val tile = qsTile ?: return
        tile.state = Tile.STATE_INACTIVE
        if (Build.VERSION.SDK_INT >= 29) tile.subtitle = quickSheetSubtitle(isLocked, encrypted)
        tile.updateTile()
    }

    override fun onStopListening() {
        listening = false
    }

    override fun onDestroy() {
        listening = false
        worker.execute {
            profile?.stopWatching()
            registry?.stopWatching()
        }
        worker.shutdown()
        super.onDestroy()
    }

    override fun onClick() = launchEntry {
        val target = QuickSheetEntry.intent(this) ?: packageManager.getLaunchIntentForPackage(packageName)
        if (target != null) DiagLog.record(DiagLog.Module.QUICK_SHEET, DiagLog.Level.INFO, DiagLog.Event.STARTED)
        target
    }
}
