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

    @Test fun failedRemoteDeletionDoesNotBlockSwitchOrUnsubscribe() {
        val old = Project("old", PushOptions("project", "app", "key", "sender"))
        val replacement = old.copy(options = old.options.copy(projectId = "replacement"))
        for (next in listOf(null, old.copy(server = "new"), replacement)) {
            for (failure in listOf("token", "installation", "both")) {
                val events = mutableListOf<String>()
                var saved: Project? = old
                val registered = reconcileProject(saved, next, retiring = false, available = true,
                    retire = { previous ->
                        assertEquals(old, previous)
                        retireProject(
                            deleteToken = {
                                events.add("token")
                                if (failure != "installation") throw java.io.IOException("offline")
                            },
                            deleteInstallation = {
                                events.add("installation")
                                if (failure != "token") error("revoked")
                            },
                            deleteApp = { events.add("app") },
                            clearPreferences = { events.add("clear"); saved = null }
                        )
                    },
                    activate = { project ->
                        assertNull(saved)
                        saved = project
                        events.add("activate")
                    })
                val retired = listOf("token", "installation", "app", "clear")
                assertEquals(if (next == null) retired else retired + "activate", events)
                assertEquals(next != null, registered)
                assertEquals(next, saved)
            }
        }
    }

    @Test fun staleDefaultAppDoesNotKeepPreferencesWhenDeletionThrows() {
        var cleared = false
        retireProject({}, {}, { error("missing default app") }, { cleared = true })
        assertTrue(cleared)
    }
}
