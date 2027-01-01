package dev.syncclip

import android.annotation.SuppressLint
import android.app.Activity
import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Process
import android.service.quicksettings.TileService
import android.widget.RemoteViews
import android.widget.Toast
import dev.syncclip.quickentry.R
import java.io.File
import java.util.concurrent.FutureTask
import kotlin.concurrent.thread

private const val UPLOAD = "dev.syncclip.upload"
private const val DOWNLOAD = "dev.syncclip.download"
private const val REMOTE_LABEL = "dev.syncclip.remote"
private fun action(context: Context, action: String) =
    Intent(context, QuickActionActivity::class.java).setAction(action).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
private fun pending(context: Context, target: Intent) = PendingIntent.getActivity(
    context, 0, target, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
)

internal fun TileService.afterUnlock(run: () -> Unit) {
    if (isLocked) unlockAndRun(run) else run()
}

// Lint checks targetSdk only. API 28–33 have no PendingIntent overload.
@SuppressLint("StartActivityAndCollapseDeprecated")
@Suppress("DEPRECATION")
internal fun TileService.launchEntry(resolve: () -> Intent?) = afterUnlock {
    val target = resolve() ?: return@afterUnlock
    if (Build.VERSION.SDK_INT >= 34) startActivityAndCollapse(pending(this, target))
    else startActivityAndCollapse(target)
}

abstract class SyncTile(private val name: String) : TileService() {
    override fun onClick() = launchEntry { action(this, name) }
}
class UploadTileService : SyncTile(UPLOAD)
class DownloadTileService : SyncTile(DOWNLOAD)

class SyncWidgetProvider : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        val views = RemoteViews(context.packageName, R.layout.widget)
        views.setOnClickPendingIntent(R.id.upload, pending(context, action(context, UPLOAD)))
        views.setOnClickPendingIntent(R.id.download, pending(context, action(context, DOWNLOAD)))
        manager.updateAppWidget(ids, views)
    }
}

internal data class EntryResult(val accepted: Int, val total: Int) {
    constructor(ok: Boolean) : this(if (ok) 1 else 0, 1)

    val message: String? get() = when {
        total > 1 && accepted == total -> "已将 $total 项加入同步队列"
        total > 1 && accepted == 0 -> "全部 $total 项上传失败，请检查内容和权限"
        total > 1 -> "已加入同步队列 $accepted/$total，失败 ${total - accepted} 项"
        accepted == 0 -> "同步失败，请检查配对、内容和权限"
        else -> null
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
                val result = runCatching { lease?.let { perform(it) } }.getOrNull() ?: EntryResult(false)
                if (result.accepted < result.total)
                    DiagLog.record(DiagLog.Module.CLIPBOARD, DiagLog.Level.WARN, DiagLog.Event.FAILED)
                runOnUiThread {
                    if (isDestroyed) return@runOnUiThread
                    result.message?.let { Toast.makeText(this, it, Toast.LENGTH_SHORT).show() }
                    finish()
                }
                // A cold engine must also drain the accepted part of a mixed batch.
                if (result.accepted > 0 && intent.action != DOWNLOAD && lease?.isActive() == true)
                    Native.awaitPending()
            }
        }
    }
    internal abstract fun perform(lease: EngineLifecycle.Lease): EntryResult
}

internal fun readableContent(scheme: String?, authority: String?, packageName: String, userId: Int): Boolean {
    if (scheme != "content" || authority.isNullOrBlank()) return false
    val provider = authority.removePrefix("$userId@")
    return provider.isNotBlank() && '@' !in provider && !provider.equals("$packageName.exports", ignoreCase = true)
}

internal fun Uri.readableBy(context: Context) =
    readableContent(scheme, authority, context.packageName, Process.myUid() / 100_000)

internal fun <U> dispatchClipboard(
    sensitive: Boolean, label: CharSequence?, uri: U?, text: CharSequence?,
    submitText: (String) -> Boolean, submitImage: (U) -> Boolean
): Boolean {
    if (sensitive || label?.toString() == REMOTE_LABEL) return false
    // An image item can also carry a caption. Never fall back to the caption
    // when a URI is rejected or cannot be opened.
    if (uri != null) return submitImage(uri)
    return !text.isNullOrEmpty() && submitText(text.toString())
}

internal fun submitClipboardImage(mime: String?, submit: (String, String) -> Boolean): Boolean {
    val type = when (val normalized = mime?.substringBefore(';')?.trim()?.lowercase()) {
        "image/jpg" -> "image/jpeg"
        "image/png", "image/jpeg", "image/gif", "image/webp" -> normalized
        else -> return false
    }
    return submit(type, "clipboard.${type.substringAfter('/')}")
}

class QuickActionActivity : Entry() {
    private fun <T> focused(block: (ClipboardManager) -> T): T? {
        val task = FutureTask<T?> {
            if (isDestroyed || isFinishing || !hasWindowFocus()) null
            else block(getSystemService(ClipboardManager::class.java))
        }
        runOnUiThread(task)
        return task.get()
    }

    private fun upload(lease: EngineLifecycle.Lease): Boolean {
        val clip = focused { it.primaryClip } ?: return false
        if (!lease.isActive()) return false
        Native.notifyClipboardChanged()
        val description = clip.description
        if (clip.itemCount == 0) return false
        val item = clip.getItemAt(0)
        return dispatchClipboard(description.sensitive(), description.label, item.uri, item.text,
            submitText = { lease.isActive() && Native.submitText(it) },
            submitImage = { uploadImage(it, description, lease) })
    }

    private fun uploadImage(uri: Uri, description: ClipDescription, lease: EngineLifecycle.Lease): Boolean {
        if (!uri.readableBy(this)) return false
        val mime = contentResolver.getType(uri) ?: (0 until description.mimeTypeCount)
            .map { description.getMimeType(it) }.firstOrNull { it.startsWith("image/") }
        return submitClipboardImage(mime) { type, name ->
            contentResolver.openFileDescriptor(uri, "r")?.use {
                lease.isActive() && Native.submitClipboardFd(it.detachFd(), type, name)
            } == true
        }
    }

    internal override fun perform(lease: EngineLifecycle.Lease) = EntryResult(
        when (intent.action) {
            UPLOAD -> upload(lease)
            DOWNLOAD -> {
                val text = Native.pullText()
                val sensitive = text != null && privateSpace(File(lease.home))
                val uri = if (text == null && lease.isActive()) ExportProvider.export(this) else null
                focused { clipboard ->
                    if (!lease.isActive()) return@focused false
                    val clip = if (text != null) ClipData.newPlainText(REMOTE_LABEL, text)
                        else ExportProvider.clipboardData(this, uri ?: return@focused false)
                    if (sensitive) ExportProvider.markSensitive(clip)
                    clipboard.setPrimaryClip(clip)
                    true
                } == true
            }
            else -> false
        }
    )
}
