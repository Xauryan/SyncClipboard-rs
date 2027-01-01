package dev.syncclip

import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import android.widget.Toast
import java.io.File
import java.util.concurrent.Executors
import org.json.JSONObject

internal fun manuallyPaused(home: File, nowMs: Long = System.currentTimeMillis()) =
    MobilePolicy.pauseUntilMs(home) > nowMs

internal fun toggleCommand(paused: Boolean) =
    if (paused) "\"Resume\"" else """{"Pause":${Long.MAX_VALUE}}"""

class PauseSyncTileService : TileService() {
    // Keep rapid taps and reads in order. Reading the tile never acquires a lease.
    private val worker = Executors.newSingleThreadExecutor()
    private var listening = false

    override fun onStartListening() {
        listening = true
        worker.execute { refresh() }
    }

    override fun onStopListening() {
        listening = false
    }

    override fun onDestroy() {
        listening = false
        worker.shutdown()
        super.onDestroy()
    }

    private fun refresh() {
        val paused = runCatching { manuallyPaused(ProfileStore(this).active().home) }.getOrNull()
        mainExecutor.execute {
            if (!listening) return@execute
            val tile = qsTile ?: return@execute
            tile.state = when (paused) {
                true -> Tile.STATE_ACTIVE
                false -> Tile.STATE_INACTIVE
                null -> Tile.STATE_UNAVAILABLE
            }
            if (Build.VERSION.SDK_INT >= 29) tile.subtitle = when (paused) {
                true -> "已暂停"
                false -> "运行中"
                null -> "无法读取状态"
            }
            tile.updateTile()
        }
    }

    override fun onClick() = afterUnlock {
        if (!worker.isShutdown) worker.execute {
            val ok = runCatching {
                Engine.acquire(applicationContext)?.use { lease ->
                    val command = toggleCommand(manuallyPaused(File(lease.home)))
                    lease.isActive() && Native.control(command)?.let { JSONObject(it).optBoolean("Ok") } == true
                } == true
            }.getOrDefault(false)
            if (!ok) {
                DiagLog.record(DiagLog.Module.ENGINE, DiagLog.Level.WARN, DiagLog.Event.FAILED)
                mainExecutor.execute {
                    Toast.makeText(applicationContext, "切换同步失败，请检查配对和解锁状态", Toast.LENGTH_SHORT).show()
                }
            }
            refresh()
        }
    }
}
