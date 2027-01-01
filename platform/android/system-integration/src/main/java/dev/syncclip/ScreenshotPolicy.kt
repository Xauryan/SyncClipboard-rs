package dev.syncclip

import java.text.Normalizer

internal object ScreenshotPolicy {
    const val MAX_BYTES = 20L * 1024 * 1024
    const val DEBOUNCE_MS = 400L
    const val AGE_SEC = 90
    private val ordinary = longArrayOf(800, 1500, 3000)
    private val directories = setOf("screenshots", "screenshot", "screen_shots", "screen_shot",
        "screen-shots", "screen-shot", "截屏", "屏幕截图", "截图")

    data class Row(
        val id: Long, val dateAddedSec: Long, val directory: String, val name: String,
        val mime: String, val size: Long, val pending: Boolean
    )
    enum class Action { SKIP, WAIT, UPLOAD }

    fun allowedDirectory(path: String): Boolean {
        val parts = Normalizer.normalize(path, Normalizer.Form.NFKC).lowercase().split('/', '\\')
            .map { it.trim() }.filter { it.isNotEmpty() }
        if (parts.any { it == ".." || it == "." }) return false
        if (parts.zipWithNext().any { (a, b) -> a == "pictures" && b == "syncclipboard" }) return false
        return parts.any { it in directories }
    }

    fun supported(mime: String) = when (mime) {
        "image/png", "image/jpeg", "image/webp", "image/heic", "image/heif" -> true
        else -> false
    }

    fun action(row: Row, nowSec: Long, startedAtSec: Long, ignoreMediaIds: Set<Long>): Action = when {
        row.id in ignoreMediaIds || !allowedDirectory(row.directory) -> Action.SKIP
        row.dateAddedSec !in maxOf(nowSec - AGE_SEC, startedAtSec - 2)..nowSec -> Action.SKIP
        row.size > MAX_BYTES -> Action.SKIP
        row.pending || row.name.startsWith(".pending-", true) || row.size <= 0 -> Action.WAIT
        row.name.startsWith('.') || !supported(row.mime) -> Action.SKIP
        else -> Action.UPLOAD
    }

    fun ordered(rows: Collection<Row>) = rows.sortedWith(compareBy(Row::dateAddedSec, Row::id))

    fun retryDelay(pending: Boolean, attempt: Int): Long? =
        if (pending) 2500L.takeIf { attempt in 0 until 6 } else ordinary.getOrNull(attempt)
}
