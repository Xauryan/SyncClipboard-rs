package dev.syncclip

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Job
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

    @Test fun sensitiveBuffersAreClearedEvenWhenWorkIsRejectedOrCancelled() {
        val skipped = byteArrayOf(9)
        null.wipeOnCompletion(skipped)
        assertArrayEquals(byteArrayOf(0), skipped)
        val old = byteArrayOf(1, 2)
        val next = byteArrayOf(3, 4)
        val job = Job()
        job.wipeOnCompletion(old, next)
        assertArrayEquals(byteArrayOf(3, 4), next)
        job.cancel()
        assertArrayEquals(ByteArray(2), old)
        assertArrayEquals(ByteArray(2), next)
        val late = byteArrayOf(5)
        job.wipeOnCompletion(late)
        assertArrayEquals(byteArrayOf(0), late)
    }
}
