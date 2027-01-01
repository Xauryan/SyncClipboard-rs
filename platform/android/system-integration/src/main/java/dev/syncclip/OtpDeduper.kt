package dev.syncclip

import java.security.MessageDigest

/** One process-wide instance is shared by notification, SMS and clipboard. */
internal class OtpDeduper(private val now: () -> Long = { System.nanoTime() / 1_000_000 }) {
    private val entries = ArrayDeque<Pair<ByteArray, Long>>()

    @Synchronized fun admit(code: String): Boolean {
        val time = now()
        while (entries.isNotEmpty() && time - entries.first().second >= 120_000) entries.removeFirst()
        val digest = MessageDigest.getInstance("SHA-256").digest(code.toByteArray())
        if (entries.any { MessageDigest.isEqual(it.first, digest) }) return false
        if (entries.size == 16) entries.removeFirst()
        entries.addLast(digest to time)
        return true
    }

    @Synchronized fun forget(code: String) {
        val digest = MessageDigest.getInstance("SHA-256").digest(code.toByteArray())
        entries.removeAll { MessageDigest.isEqual(it.first, digest) }
    }
}
