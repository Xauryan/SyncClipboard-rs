package dev.syncclip

import androidx.compose.runtime.snapshots.Snapshot
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.Channel
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class UiLifecycleTest {
    @Test fun stoppedSheetReleasesItsLeaseAndDownloadWithoutWaitingForRevision() = runBlocking {
        val engine = EngineLifecycle({ _, _ -> true }, {})
        val main = checkNotNull(engine.acquire("home"))
        val session = QuickSheetSession(Dispatchers.Unconfined)
        val ready = CompletableDeferred<EngineLifecycle.Lease>()
        val lease = session.scope.launch {
            session.holdLease({ engine.acquire("home") }) { ready.complete(checkNotNull(it)) }
        }
        val owner = withTimeout(3000) { ready.await() }
        val block = CountDownLatch(1)
        val waiting = CompletableDeferred<Unit>()
        val refreshed = CompletableDeferred<Unit>()
        val watcher = session.scope.launch {
            withContext(Dispatchers.IO) {
                waiting.complete(Unit)
                block.await(5, TimeUnit.SECONDS)
            }
            refreshed.complete(Unit)
        }
        val started = CompletableDeferred<Unit>()
        val releaseFetch = CountDownLatch(1)
        val cancelled = CompletableDeferred<Long>()
        val transfers = Transfers(session.scope, owner::isActive,
            startFetch = { 42L }, waitFetch = {
                started.complete(Unit)
                releaseFetch.await(5, TimeUnit.SECONDS)
                """{"state":"running","received_bytes":8,"total_bytes":16}"""
            }, cancelFetch = { cancelled.complete(it) })
        try {
            transfers.download("file")
            withTimeout(3000) { waiting.await(); started.await() }
            assertTrue(session.stop())
            releaseFetch.countDown()
            withTimeout(3000) {
                lease.join()
                assertEquals(42L, cancelled.await())
            }
            assertTrue(watcher.isCancelled)
            assertFalse(owner.isActive())
            assertTrue(main.isActive())
        } finally {
            releaseFetch.countDown()
            block.countDown()
            session.close()
            session.scope.coroutineContext.job.join()
            main.close()
        }
        assertFalse(refreshed.isCompleted)
        assertTrue(transfers.progress.getValue("file").cancelled)
    }

    @Test fun documentPickerKeepsLeaseUntilResultAndOrdinaryStopReleasesIt() = runBlocking {
        val engine = EngineLifecycle({ _, _ -> true }, {})
        val session = QuickSheetSession(Dispatchers.Unconfined)
        val ready = CompletableDeferred<EngineLifecycle.Lease>()
        val lease = session.scope.launch {
            session.holdLease({ engine.acquire("home") }) { ready.complete(checkNotNull(it)) }
        }
        val owner = withTimeout(3000) { ready.await() }
        session.choosingDocument = true
        assertFalse(session.stop())
        assertTrue(owner.isActive())
        session.choosingDocument = false
        assertTrue(session.stop())
        withTimeout(3000) { lease.join() }
        assertFalse(owner.isActive())
    }

    @Test fun closingDuringAcquisitionCannotLeakTheLateLease() = runBlocking {
        val started = CompletableDeferred<Unit>()
        val release = CountDownLatch(1)
        val stops = AtomicInteger()
        val engine = EngineLifecycle({ _, _ -> true }, { stops.incrementAndGet() })
        val session = QuickSheetSession(Dispatchers.Unconfined)
        val published = CompletableDeferred<Unit>()
        val job = session.scope.launch {
            session.holdLease({
                started.complete(Unit)
                release.await(3, TimeUnit.SECONDS)
                engine.acquire("home")
            }) { published.complete(Unit) }
        }
        withTimeout(3000) { started.await() }
        session.close()
        release.countDown()
        withTimeout(3000) { job.join() }
        assertFalse(published.isCompleted)
        assertEquals(1, stops.get())
    }

    @Test fun cancelledDownloadCanImmediatelyRetryTheSameItem() = runBlocking {
        val started = CompletableDeferred<Unit>()
        val release = CountDownLatch(1)
        val attempts = AtomicInteger()
        val cancellations = AtomicInteger()
        val transfers = Transfers(this, { true }, startFetch = { attempts.incrementAndGet().toLong() },
            waitFetch = { handle ->
                if (handle == 1L) {
                    started.complete(Unit)
                    release.await(3, TimeUnit.SECONDS)
                    """{"state":"running"}"""
                } else """{"state":"complete"}"""
            }, cancelFetch = { cancellations.incrementAndGet() })
        transfers.download("same")
        withTimeout(3000) { started.await() }
        transfers.cancel("same")
        release.countDown()
        coroutineContext.job.children.toList().joinAll()
        assertTrue(transfers.progress.getValue("same").cancelled)
        transfers.download("same")
        coroutineContext.job.children.toList().joinAll()
        assertEquals(2, attempts.get())
        assertEquals(1, cancellations.get())
        assertTrue(transfers.downloaded.getValue("same"))
        assertFalse("same" in transfers.progress)
    }

    @Test fun cancelledFetchIsDistinctFromFailureAndConsumedOnlyOnce() = runBlocking {
        val transfers = Transfers(this, { true }, startFetch = { if (it == "cancel") 1L else 2L },
            waitFetch = { JSONObject().put("state", if (it == 1L) "cancelled" else "failed").toString() },
            cancelFetch = { fail("Terminal wait already released the native handle") })
        transfers.download("cancel")
        transfers.download("fail")
        coroutineContext.job.children.toList().joinAll()
        assertTrue(transfers.progress.getValue("cancel").cancelled)
        assertFalse(transfers.progress.getValue("cancel").failed)
        assertFalse(transfers.progress.getValue("fail").cancelled)
        assertTrue(transfers.progress.getValue("fail").failed)
    }

    private fun rows(version: Int, count: Int, kind: String): JSONObject {
        val items = JSONArray()
        repeat(count) { index ->
            items.put(JSONObject().put("item_id", JSONArray(List(32) { index }))
                .put("kind", kind).put("record_rev", version).put("starred", false)
                .put("pinned", false).put("deleted", false))
        }
        return JSONObject().put("ResetSnapshot", JSONObject().put("revision", version).put("rows", items))
    }

    @Test fun mediaCacheFollowsPatchesAndTrimWithoutPollingOrTabResets() = runBlocking {
        val mirror = Mirror()
        val calls = Channel<Int>(Channel.UNLIMITED)
        val id = "00".repeat(32)
        val observer = launch {
            mirror.observeMetadata { limit ->
                calls.trySend(limit)
                val image = JSONObject().put("item_id", id).put("kind", "image").put("cached", true)
                JSONObject().put("RecentItems", JSONArray().put(image))
            }
        }
        fun update(version: Int, count: Int, kind: String) {
            mirror.apply(rows(version, count, kind))
            Snapshot.sendApplyNotifications()
        }
        suspend fun expectLimit(expected: Int) {
            withTimeout(3000) {
                assertEquals(expected, calls.receive())
                while (mirror.metadata[id]?.cached != true) yield()
            }
        }
        try {
            update(1, 50, "Text")
            delay(250)
            assertTrue(calls.tryReceive().isFailure)
            update(2, 5, "Image")
            expectLimit(32)
            val retained = mirror.metadata
            // Non-history UI changes do not invalidate the cache.
            mirror.grid = true
            mirror.online = true
            Snapshot.sendApplyNotifications()
            delay(250)
            assertSame(retained, mirror.metadata)
            assertTrue(calls.tryReceive().isFailure)
            update(3, 40, "Image")
            update(4, 80, "Image")
            expectLimit(80)
            update(5, 220, "File")
            expectLimit(200)
            mirror.invalidateCache()
            assertTrue(mirror.metadata.isEmpty())
            Snapshot.sendApplyNotifications()
            expectLimit(200)
            assertTrue(Mirror().metadata.isEmpty())
        } finally {
            observer.cancelAndJoin()
        }
    }

    @Test fun manualLockDiscardsPendingServiceRestart() {
        assertTrue(restoreAfterStop(lock = false, pending = false) { true })
        assertFalse(restoreAfterStop(lock = false, pending = false) { false })
        assertTrue(restoreAfterStop(lock = false, pending = true) { false })
        assertFalse(restoreAfterStop(lock = true, pending = false) { true })
        assertFalse(restoreAfterStop(lock = true, pending = true) { error("No snapshot on lock") })
    }

    @Test fun automaticPauseDisablesClipboardUploadButNotScreenOff() {
        for (reason in listOf("manual", "battery_saver", "metered")) assertFalse(clipboardUploadAllowed(reason))
        assertTrue(clipboardUploadAllowed(""))
        assertTrue(clipboardUploadAllowed("screen_off"))
    }

    @Test fun successfulPullReadsTheNewHeadAndFailedPullDoesNotMarkSynced() {
        var head = "old"
        val result = pullLatest(export = { error("Text does not need an export") },
            pull = { head = "new"; JSONObject().put("Text", "sample") },
            status = { JSONObject().put("head", head).toString() })
        assertEquals("sample", result?.first)
        assertEquals("new", result?.second?.getString("head"))
        assertNull(pullLatest({ null }, { null }, { error("No successful pull") }))
    }

    @Test fun exportSanitizesTheRemoteDisplayName() {
        val file = Item("id", "file", 42, "", "dir/file?.txt", "", true, false, false)
        assertEquals("dir_file_.txt", file.exportName())
        assertEquals("shared.bin", file.copy(name = "CON").exportName())
    }
}
