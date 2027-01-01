package dev.syncclip

import java.security.MessageDigest

/** One process-wide instance is shared by notification, SMS and clipboard. */
internal class OtpDeduper(private val now: () -> Long = { System.nanoTime() / 1_000_000 }) {
    enum class Source { AUTOMATIC, CLIPBOARD }

    class Ticket internal constructor(
        internal val digest: ByteArray, internal val source: Source, internal val time: Long
    ) {
        internal var submitted = false
    }

    private val entries = ArrayDeque<Ticket>()

    /** Automatic sources exclude one another, including in-flight deliveries.
     * Explicit copies are suppressed only after a successful automatic submission. */
    @Synchronized fun reserve(code: String, source: Source): Ticket? {
        val time = now()
        while (entries.isNotEmpty() && time - entries.first().time >= 120_000) entries.removeFirst()
        val digest = MessageDigest.getInstance("SHA-256").digest(code.toByteArray())
        for (entry in entries) {
            if (!MessageDigest.isEqual(entry.digest, digest)) continue
            if (source == Source.AUTOMATIC || (entry.source == Source.AUTOMATIC && entry.submitted)) return null
        }
        if (entries.size == 16) entries.removeFirst()
        return Ticket(digest, source, time).also(entries::addLast)
    }

    @Synchronized fun finish(ticket: Ticket, submitted: Boolean, copiedLocally: Boolean = false) {
        if (!submitted && !copiedLocally) {
            entries.remove(ticket)
            return
        }
        // A local-only copy still suppresses notification refreshes. A later
        // manual copy is free to submit and starts its own 120-second window.
        ticket.submitted = submitted
        entries.removeAll {
            it !== ticket && it.source == Source.CLIPBOARD && it.submitted && it.time <= ticket.time &&
                MessageDigest.isEqual(it.digest, ticket.digest)
        }
    }
}
