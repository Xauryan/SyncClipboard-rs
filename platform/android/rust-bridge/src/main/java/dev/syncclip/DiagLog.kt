package dev.syncclip

/** Deliberately no free-form message, exception, numeric identifier or metadata. */
object DiagLog {
    enum class Module { ENGINE, NETWORK, CLIPBOARD, SCREENSHOT, OTP, MEDIA, PUSH, PROFILE, QUICK_SHEET, VAULT, UI }
    enum class Level { DEBUG, INFO, WARN, ERROR }
    enum class Event {
        STARTED, STOPPED, CONNECTED, DISCONNECTED, PAUSED, RESUMED, PERMISSION_DENIED,
        INVALID_CONTENT, SKIPPED, DUPLICATE, QUEUED, COMPLETED, CANCELLED, FAILED,
        LOCKED, UNLOCKED, SWITCHED, READ_FAILED, WRITE_FAILED, TIMEOUT, UNSUPPORTED
    }
    data class Entry(val timeMs: Long, val module: Module, val level: Level, val event: Event)
    private val entries = ArrayDeque<Entry>()
    const val CAPACITY = 500

    @Synchronized fun record(module: Module, level: Level, event: Event) {
        if (entries.size == CAPACITY) entries.removeFirst()
        entries.addLast(Entry(System.currentTimeMillis(), module, level, event))
    }

    @Synchronized fun snapshot(module: Module? = null, level: Level? = null): List<Entry> =
        entries.filter { (module == null || module == it.module) && (level == null || level == it.level) }

    fun export(module: Module? = null, level: Level? = null): String =
        snapshot(module, level).joinToString("\n", prefix = "time_ms module level event\n") {
            "${it.timeMs} ${it.module} ${it.level} ${it.event}"
        }

    @Synchronized fun clear() = entries.clear()
}
