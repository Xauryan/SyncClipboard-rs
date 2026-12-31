package dev.syncclip

import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.*
import org.junit.Test

class EngineLifecycleTest {
    @Test fun stoppingServiceKeepsActivityAndQuickEntryAlive() {
        val events = mutableListOf<String>()
        val engine = EngineLifecycle({ _, _ -> events.add("start") }, { events.add("stop") })
        val service = checkNotNull(engine.acquire("home"))
        val activity = checkNotNull(engine.acquire("home"))
        val quick = checkNotNull(engine.acquire("home"))
        service.close()
        activity.close()
        assertEquals(listOf("start"), events)
        assertNull(engine.acquire("home", "pair again"))
        quick.close()
        val next = checkNotNull(engine.acquire("home"))
        quick.close()
        service.close()
        assertEquals(listOf("start", "stop", "start"), events)
        next.close()
        assertEquals(listOf("start", "stop", "start", "stop"), events)
    }

    @Test fun concurrentOwnersShareOneStartAndOnlyFinalReleaseStops() {
        val starts = AtomicInteger()
        val stops = AtomicInteger()
        val engine = EngineLifecycle({ _, _ -> starts.incrementAndGet(); true }, { stops.incrementAndGet() })
        val pool = Executors.newFixedThreadPool(8)
        val ready = CountDownLatch(8)
        val release = CountDownLatch(1)
        val ui = checkNotNull(engine.acquire("home"))
        try {
            val jobs = List(8) {
                pool.submit {
                    checkNotNull(engine.acquire("home")).use {
                        ready.countDown()
                        check(release.await(5, TimeUnit.SECONDS))
                    }
                }
            }
            assertTrue(ready.await(5, TimeUnit.SECONDS))
            release.countDown()
            jobs.forEach { it.get(5, TimeUnit.SECONDS) }
            assertEquals(1, starts.get())
            assertEquals(0, stops.get())
        } finally {
            release.countDown()
            ui.close()
            pool.shutdownNow()
        }
        assertEquals(1, stops.get())
    }

    @Test fun serviceRestartReusesReaderAndDetachesOnlyItsOwnCallbacks() {
        val writes = LinkedBlockingQueue<String>()
        val delivered = LinkedBlockingQueue<String>()
        val entered = CountDownLatch(1)
        val threads = mutableSetOf<Thread>()
        var detached = 0
        val engine = EngineLifecycle(
            { _, _ -> true }, { writes.offer("stop") },
            waitForText = {
                synchronized(threads) { threads.add(Thread.currentThread()) }
                entered.countDown()
                writes.take().takeUnless { it == "stop" }
            },
            detachMonitor = { detached++ }
        )
        val ui = checkNotNull(engine.acquire("home"))
        val previous = checkNotNull(engine.acquire("home"))
        previous.listen { delivered.offer("old $it") }
        assertTrue(entered.await(5, TimeUnit.SECONDS))
        val service = checkNotNull(engine.acquire("home"))
        service.listen { delivered.offer("new $it") }
        previous.close()
        assertEquals(0, detached)
        writes.put("copy")
        assertEquals("new copy", delivered.poll(5, TimeUnit.SECONDS))
        service.close()
        assertEquals(1, detached)
        ui.close()
        assertEquals(1, threads.size)
        assertTrue(delivered.isEmpty())
    }

    @Test fun failedStartupDoesNotRetainAnOwner() {
        var stops = 0
        val engine = EngineLifecycle({ _, invitation -> invitation == "valid" }, { stops++ })
        assertNull(engine.acquire("home"))
        assertEquals(0, stops)
        checkNotNull(engine.acquire("home", "valid")).close()
        assertEquals(1, stops)
    }
}
