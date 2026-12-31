package dev.syncclip

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class UiActionsTest {
    @Test fun actionsRunOffCallerInOrderEvenAcrossReopen() {
        val caller = Thread.currentThread()
        val received = mutableListOf<Pair<String, Thread>>()
        val release = CountDownLatch(1)
        val queue = UiActions { json ->
            if (json == "show") release.await(3, TimeUnit.SECONDS)
            received.add(json to Thread.currentThread())
        }
        val actions = listOf("show", "query", "select", "scroll", "hide", "reopen")
        val jobs = actions.map(queue::post)
        assertFalse(jobs.last().isCompleted)
        release.countDown()
        runBlocking { jobs.last().join() }
        assertEquals(actions, received.map { it.first })
        assertTrue(received.none { it.second == caller })
    }
}
