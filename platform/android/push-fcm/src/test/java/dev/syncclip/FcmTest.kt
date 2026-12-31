package dev.syncclip

import org.junit.Assert.*
import org.junit.Test

class FcmTest {
    @Test fun onlyTheExactContentFreeSignalWakesTheClient() {
        val signal = mapOf("type" to "sync", "v" to "1")
        assertTrue(syncSignal(signal))
        assertFalse(syncSignal(signal + ("text" to "clip")))
        assertFalse(syncSignal(signal + ("seq" to "3")))
        assertFalse(syncSignal(signal + ("v" to "2")))
        assertFalse(syncSignal(signal - "type"))
        assertFalse(syncSignal(signal + ("type" to "notice")))
    }

    @Test fun projectIdentityIncludesServerAndAllFourPublicFields() {
        val options = PushOptions("project", "app", "key", "sender")
        assertTrue(options.complete())
        for (invalid in listOf(options.copy(projectId = ""), options.copy(applicationId = ""),
            options.copy(apiKey = " "), options.copy(gcmSenderId = ""))) assertFalse(invalid.complete())
        val project = Project("server", options)
        assertNotEquals(project, Project("other", options))
        assertNotEquals(project, Project("server", options.copy(applicationId = "other")))
    }
}
