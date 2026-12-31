package dev.syncclip

import android.app.Activity
import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.Context
import android.content.Intent
import android.os.Build
import android.service.quicksettings.TileService
import android.widget.RemoteViews
import android.widget.Toast
import dev.syncclip.quickentry.R
import java.util.concurrent.FutureTask
import kotlin.concurrent.thread

private const val UPLOAD = "dev.syncclip.upload"
private const val DOWNLOAD = "dev.syncclip.download"
private fun action(context: Context, action: String) =
    Intent(context, QuickActionActivity::class.java).setAction(action).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
private fun pending(context: Context, name: String) = PendingIntent.getActivity(
    context, 0, action(context, name), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
)

abstract class SyncTile(private val name: String) : TileService() {
    @Suppress("DEPRECATION")
    override fun onClick() {
        val launch = Runnable {
            if (Build.VERSION.SDK_INT >= 34) startActivityAndCollapse(pending(this, name))
            else startActivityAndCollapse(action(this, name))
        }
        if (isLocked) unlockAndRun(launch) else launch.run()
    }
}
class UploadTileService : SyncTile(UPLOAD)
class DownloadTileService : SyncTile(DOWNLOAD)

class SyncWidgetProvider : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        val views = RemoteViews(context.packageName, R.layout.widget)
        views.setOnClickPendingIntent(R.id.upload, pending(context, UPLOAD))
        views.setOnClickPendingIntent(R.id.download, pending(context, DOWNLOAD))
        manager.updateAppWidget(ids, views)
    }
}

abstract class Entry : Activity() {
    private var handled = false
    final override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || handled) return
        handled = true
        thread(name = "quick-entry") {
            val lease = runCatching { Engine.acquire(applicationContext) }.getOrNull()
            lease.use {
                val success = lease != null && runCatching { perform() }.getOrDefault(false)
                runOnUiThread {
                    if (isDestroyed) return@runOnUiThread
                    if (!success) Toast.makeText(this, "同步失败，请检查配对、内容和权限", Toast.LENGTH_SHORT).show()
                    finish()
                }
                // submitText/submitFd acknowledge the local outbox. Give a cold
                // engine time to deliver it before releasing the last lease.
                if (success && intent.action != DOWNLOAD) Native.awaitPending()
            }
        }
    }
    abstract fun perform(): Boolean
}

class QuickActionActivity : Entry() {
    private fun <T> focused(block: (StandardBackend) -> T): T? {
        val task = FutureTask<T?> {
            if (isDestroyed || isFinishing || !hasWindowFocus()) null
            else block(StandardBackend(this))
        }
        runOnUiThread(task)
        return task.get()
    }

    override fun perform(): Boolean {
        return when (intent.action) {
            UPLOAD -> focused { it.read() }?.let(Native::submitText) == true
            DOWNLOAD -> {
                val text = Native.pullText()
                val uri = if (text == null) ExportProvider.export(this) else null
                focused { clipboard ->
                    if (text != null) clipboard.write(text)
                    else clipboard.writeUri(this, uri ?: return@focused false)
                    true
                } == true
            }
            else -> false
        }
    }
}
