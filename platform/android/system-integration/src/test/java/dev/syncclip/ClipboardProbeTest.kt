package dev.syncclip

import org.junit.Assert.*
import org.junit.Test
import dev.syncclip.ProbePolicy.Listener.*

class ClipboardProbeTest {
    @Test fun startupAndBackendTransitionsNeedATemporaryListener() {
        val starting = SyncCapabilitySnapshot(running = true)
        assertEquals(STARTING, ProbePolicy.listener(starting, null))
        assertEquals(STARTING, ProbePolicy.listener(starting, "未启动"))
        val listening = starting.copy(backendName = "Root")
        assertEquals(STARTING, ProbePolicy.listener(listening, null))
        assertEquals(STARTING, ProbePolicy.listener(listening, "Shizuku"))
        assertEquals(STANDALONE, ProbePolicy.listener(listening.copy(running = false), "Root"))
        assertEquals(STANDALONE, ProbePolicy.listener(SyncCapabilitySnapshot(), null))
        assertEquals(SERVICE, ProbePolicy.listener(listening, "Root"))
    }

    @Test fun restoreOnlyOurOwnMarkerAndPreserveTheSavedContent() {
        val saved = Any()
        var clipboard: Any? = null
        ProbePolicy.restore(saved, { true }, { clipboard = it }, { fail() }, { fail() })
        assertSame(saved, clipboard)
        ProbePolicy.restore(saved, { false }, { fail("Overwrote a new copy") }, { fail("Cleared a new copy") }, { fail() })
    }

    @Test fun missingOrUnreadableBackupClearsMarkerAndFailuresStayContained() {
        val errors = mutableListOf<ClipError>()
        var clears = 0
        ProbePolicy.restore<String>(null, { true }, { fail() }, { clears++ }, errors::add)
        ProbePolicy.restore("backup", { true }, { throw SecurityException() }, { clears++ }, errors::add)
        ProbePolicy.restore("backup", { throw SecurityException() }, { fail() },
            { clears++; throw SecurityException() }, errors::add)
        assertEquals(3, clears)
        assertEquals(listOf(ClipError.WRITE_FAILED, ClipError.READ_FAILED, ClipError.WRITE_FAILED), errors)
    }
}
