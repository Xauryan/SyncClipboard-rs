package dev.syncclip

import android.content.ClipDescription
import android.content.Intent
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.FrameLayout
import android.widget.TextView
import dev.syncclip.quickentry.R

internal fun ClipDescription.sensitive(): Boolean {
    val key = if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE
        else "android.content.extra.IS_SENSITIVE"
    return extras?.getBoolean(key) == true
}

private fun Intent.sensitive() = clipData?.description?.sensitive() == true

class ProcessTextActivity : Entry() {
    internal override fun perform(lease: EngineLifecycle.Lease) = EntryResult(
        intent.action == Intent.ACTION_PROCESS_TEXT && !intent.sensitive() &&
            intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)?.toString()?.let {
                lease.isActive() && Native.submitText(it)
            } == true
    )
}

private val reservedName = Regex("""CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[0-9¹²³]""")

internal fun sharedName(displayName: String?): String {
    val name = displayName.orEmpty().trimEnd(' ', '.').map {
        if (it.isISOControl() || it in "/\\:<>\"|?*") '_' else it
    }.joinToString("")
    val stem = name.substringBefore('.').trimEnd().uppercase()
    return if (name.isBlank() || name.toByteArray().size > 255 || reservedName.matches(stem))
        "shared.bin" else name
}

internal fun <T> submitBatch(items: List<T>, progress: (Int, Int) -> Unit, submit: (T) -> Boolean): EntryResult {
    var accepted = 0
    items.forEachIndexed { index, item ->
        if (items.size > 1) progress(index + 1, items.size)
        if (runCatching { submit(item) }.getOrDefault(false)) accepted++
    }
    return EntryResult(accepted, items.size)
}

class ShareActivity : Entry() {
    private val counter by lazy {
        val dp = resources.displayMetrics.density
        val label = TextView(this).apply {
            setTextColor(Color.WHITE)
            textSize = 16f
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            background = GradientDrawable().apply {
                cornerRadius = 16 * dp
                setColor(0xEE202124.toInt())
            }
            val x = (24 * dp).toInt()
            val y = (16 * dp).toInt()
            setPadding(x, y, x, y)
        }
        setContentView(FrameLayout(this).apply {
            addView(label, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER))
        })
        label
    }

    private fun progress(index: Int, total: Int) = runOnUiThread {
        if (!isDestroyed && !isFinishing) counter.text = getString(R.string.share_progress, index, total)
    }

    private fun submit(uri: Uri, lease: EngineLifecycle.Lease): Boolean {
        if (!lease.isActive() || !uri.readableBy(this)) return false
        val resolver = contentResolver
        val displayName = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { cursor ->
                val column = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (column >= 0 && cursor.moveToFirst()) cursor.getString(column) else null
            }
        val name = sharedName(displayName)
        val mime = resolver.getType(uri) ?: intent.type ?: "application/octet-stream"
        return resolver.openFileDescriptor(uri, "r")?.use {
            lease.isActive() && Native.submitFd(it.detachFd(), mime, name)
        } == true
    }

    @Suppress("DEPRECATION")
    internal override fun perform(lease: EngineLifecycle.Lease): EntryResult {
        if (intent.sensitive()) return EntryResult(false)
        val streams = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
            Intent.ACTION_SEND_MULTIPLE -> intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
            else -> return EntryResult(false)
        }
        if (streams.isNotEmpty()) return submitBatch(streams, ::progress) { submit(it, lease) }
        return EntryResult(intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.let {
            lease.isActive() && Native.submitText(it)
        } == true)
    }
}
