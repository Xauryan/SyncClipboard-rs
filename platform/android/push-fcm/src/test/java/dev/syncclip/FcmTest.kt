package dev.syncclip

import org.junit.Assert.*
import org.junit.Test

class FcmTest {
    private val project = Project("server-a", PushOptions("project-a", "app-a", "key-a", "sender-a"))
    private val signal = mapOf("type" to "sync", "v" to "1")

    @Test fun onlyTheExactContentFreeSignalWakesTheClient() {
        assertTrue(syncSignal(signal))
        assertFalse(syncSignal(signal + ("text" to "clip")))
        assertFalse(syncSignal(signal + ("seq" to "3")))
        assertFalse(syncSignal(signal + ("v" to "2")))
        assertFalse(syncSignal(signal - "type"))
        assertFalse(syncSignal(signal + ("type" to "notice")))
    }

    @Test fun rejectedEnvelopeNeverChecksPolicyOrTouchesTheEngine() {
        val binding = PushBinding()
        fun reject(data: Map<String, String>, sender: String?) {
            binding.receive(data, sender, { error("policy") }, { error("profile") }, { error("engine") })
        }
        reject(signal, project.options.gcmSenderId)
        binding.current = project
        reject(signal, null)
        reject(signal, "sender-b")
        reject(signal + ("text" to "private"), project.options.gcmSenderId)
    }

    @Test fun deniedWakeupsStopBeforeProfileLookupAndEngineWithOnlyARedactedEvent() {
        val binding = PushBinding().apply { current = project }
        val policy = MobilePolicy(pauseOnMetered = true)
        val env = EnvState(netAvailable = true, metered = false, screenOn = true, batterySaver = false)
        // The bridge returns false before evaluating the environment for a
        // locked or unpaired profile. Use its real environment gates otherwise.
        val denied = mapOf(
            "locked or unpaired" to false,
            "manual" to policy.allowsSyncOnce(env, Long.MAX_VALUE, 100),
            "battery saver" to policy.allowsSyncOnce(env.copy(batterySaver = true), 0, 100),
            "metered" to policy.allowsSyncOnce(env.copy(metered = true), 0, 100),
            "offline" to policy.allowsSyncOnce(env.copy(netAvailable = false), 0, 100)
        )
        var engineCalls = 0
        for ((reason, allowed) in denied) {
            DiagLog.clear()
            binding.receive(signal, project.options.gcmSenderId, { allowed },
                { error("unexpected profile access for $reason") }, { engineCalls++ })
            assertEquals(reason, 0, engineCalls)
            val entry = DiagLog.snapshot().single()
            assertEquals(DiagLog.Module.PUSH, entry.module)
            assertEquals(DiagLog.Level.INFO, entry.level)
            assertEquals(DiagLog.Event.SKIPPED, entry.event)
        }
    }

    @Test fun validWakeupsIncludingScreenOffRunOnceAfterTheGate() {
        val binding = PushBinding().apply { current = project }
        for (screenOn in listOf(true, false)) {
            val env = EnvState(netAvailable = true, metered = false, screenOn, batterySaver = false)
            val steps = mutableListOf<String>()
            binding.receive(signal, project.options.gcmSenderId,
                { steps.add("policy"); MobilePolicy().allowsSyncOnce(env, 0) },
                { steps.add("profile"); project.profileId }, { steps.add("engine") })
            assertEquals(listOf("policy", "profile", "engine"), steps)
        }
    }

    @Test fun switchingWhileAWakeOrRegistrationIsPendingInvalidatesTheOldBinding() {
        val binding = PushBinding()
        val first = binding.changing(project.server, project.options)
        assertTrue(binding.publish(first, project))
        val next = project.copy(server = "server-b", options = project.options.copy(gcmSenderId = "sender-b"),
            profileId = "second")
        var engineCalls = 0
        binding.receive(signal, project.options.gcmSenderId, { true }, { next.profileId }, { engineCalls++ })
        var request = 0L
        binding.receive(signal, project.options.gcmSenderId, {
            request = binding.changing(next.server, next.options)
            true
        }, { project.profileId }, { engineCalls++ })
        assertNull(binding.current)
        assertFalse(binding.isLatest(first))
        assertTrue(binding.isLatest(request))
        assertFalse(binding.publish(first, project))
        assertTrue(binding.publish(request, next))
        binding.receive(signal, project.options.gcmSenderId, { true }, { next.profileId }, { engineCalls++ })
        assertEquals(0, engineCalls)
        binding.receive(signal, next.options.gcmSenderId, { true }, { next.profileId }, { engineCalls++ })
        assertEquals(1, engineCalls)
        binding.changing(next.server, null)
        assertNull(binding.current)
        assertFalse(binding.publish(request, next))
    }

    @Test fun projectChangesRetireBeforeRebindingAndNoFcmClearsTheLastRoute() {
        val events = mutableListOf<String>()
        val binding = PushBinding().apply { current = project }
        var saved: Project? = project
        val newServer = project.copy(server = "server-b")
        val updated = newServer.copy(options = newServer.options.copy(apiKey = "updated"))
        val newProfile = updated.copy(profileId = "second")
        for (next in listOf(newServer, updated, newProfile, null)) {
            val before = saved
            val request = binding.changing(next?.server.orEmpty(), next?.options)
            events.clear()
            val registered = reconcileProject(saved, next, retiring = false, available = true,
                retire = {
                    assertEquals(before, it)
                    binding.current = null
                    saved = null
                    events.add("retire")
                },
                activate = {
                    assertNull(saved)
                    saved = it
                    events.add("activate")
                    binding.publish(request, it)
                })
            assertEquals(next != null, registered)
            assertEquals(next, saved)
            assertEquals(next, binding.current)
            assertEquals(if (next == null) listOf("retire") else listOf("retire", "activate"), events)
        }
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
