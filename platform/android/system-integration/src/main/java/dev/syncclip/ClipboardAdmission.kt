package dev.syncclip

import java.lang.reflect.InvocationTargetException

internal const val LABEL = "dev.syncclip.remote"
internal const val PROBE_PREFIX = "SyncClipboard self-test "

internal object ClipboardAdmission {
    fun allowed(label: String?, sensitive: Boolean) = label != LABEL && !sensitive

    fun paused(reason: String?) = reason == "manual" || reason == "battery_saver" || reason == "metered"

    fun displayName(fallback: String?, query: () -> String?): String? {
        val name = try {
            // ShellProvider invokes the same provider API through reflection.
            try { query() } catch (e: InvocationTargetException) { throw e.targetException }
        } catch (_: UnsupportedOperationException) {
            null
        } catch (_: IllegalArgumentException) {
            null
        }
        return name ?: fallback
    }

    /** Android prefixes content authorities with a decimal user id in multi-user clips. */
    fun authority(raw: String?, pkg: String, user: Int): String? {
        if (raw.isNullOrEmpty()) return null
        val name = raw.substringAfter('@')
        if ('@' in raw && raw.substringBefore('@') != user.toString()) return null
        if (name.isBlank() || name.any { it in "@/\\:?#" || it.isISOControl() }) return null
        return name.takeUnless { it.equals("$pkg.exports", ignoreCase = true) }
    }

    fun mime(type: String?, name: String): String {
        val normalized = type?.substringBefore(';')?.trim()?.lowercase()
        if (normalized == "image/jpg") return "image/jpeg"
        if (!normalized.isNullOrBlank() && normalized != "application/octet-stream" &&
            normalized != "text/uri-list" && '*' !in normalized && '/' in normalized &&
            normalized.length <= 128 && normalized.none { it.isISOControl() }) return normalized
        return when (name.substringAfterLast('.').lowercase()) {
            "jpg", "jpeg" -> "image/jpeg"
            "png" -> "image/png"
            "webp" -> "image/webp"
            "gif" -> "image/gif"
            "heic", "heif" -> "image/heic"
            else -> "application/octet-stream"
        }
    }

    fun image(mime: String) = when (mime) {
        "image/png", "image/jpeg", "image/webp", "image/gif" -> true
        else -> false
    }

    private val reserved = Regex("CON|PRN|AUX|NUL|CONIN\\$|CONOUT\\$|(?:COM|LPT)[0-9¹²³]", RegexOption.IGNORE_CASE)

    fun fileName(raw: String?, fallback: String = "shared.bin"): String {
        val name = raw?.trim().orEmpty()
        if (name.isEmpty() || name.endsWith('.') || name.length > 255 || name.toByteArray().size > 255 ||
            reserved.matches(name.substringBefore('.').trimEnd()) ||
            name.any { it.isISOControl() || it in "/\\:<>\"|?*" }) return fallback
        return name
    }

    // Unknown-size pipes are admitted only for supported images. The streaming
    // importer caps those; submitFd has no per-user byte cap for other files.
    fun accepts(mime: String, readable: Boolean, size: Long, prefs: FeaturePrefs): Boolean {
        if (!readable || size == 0L || size < -1L) return false
        return if (image(mime)) prefs.backgroundImages
        else prefs.backgroundFiles && size in 1..prefs.backgroundFileMaxBytes
    }

    fun validHeader(mime: String, header: ByteArray): Boolean {
        fun starts(value: String, offset: Int = 0) =
            value.indices.all { header.getOrNull(offset + it)?.toInt()?.and(255) == value[it].code }
        return when (mime) {
            "image/png" -> starts("\u0089PNG\r\n\u001a\n")
            "image/jpeg" -> starts("\u00ff\u00d8\u00ff")
            "image/gif" -> starts("GIF87a") || starts("GIF89a")
            "image/webp" -> starts("RIFF") && starts("WEBP", 8)
            else -> header.isNotEmpty()
        }
    }
}

/** Saving a remote item and overwriting the system clipboard have distinct consent gates. */
internal object RemoteAdmission {
    fun save(write: RemoteWrite, autoSaveMedia: Boolean) =
        autoSaveMedia && !write.encrypted && (write.kind == "image" || write.kind == "file")

    fun write(write: RemoteWrite, generation: Long, encrypted: Boolean, e2eeAutoWriteImages: Boolean): Boolean {
        if (write.generation != generation || write.encrypted != encrypted) return false
        return when (write.kind) {
            "text" -> write.text != null
            "image" -> !encrypted || e2eeAutoWriteImages
            "file" -> !encrypted
            else -> false
        }
    }
}
