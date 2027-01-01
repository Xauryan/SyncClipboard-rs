package dev.syncclip

import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread
import java.nio.file.Files
import java.nio.file.attribute.PosixFilePermissions
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class WaveOneTest {
    @get:Rule val temp = TemporaryFolder()

    @Test fun legacyDirectoryMovesAsOneUnitAndReopenKeepsIdentity() {
        val root = temp.root
        val legacy = File(root, "engine").apply { mkdir() }
        val files = listOf("device", "vault", "key-envelope", "client.db", "client.db-wal",
            "locked", "pause", "client/cas/blobs/ab/cd/file")
        files.forEachIndexed { i, name ->
            File(legacy, name).apply { parentFile!!.mkdirs(); writeBytes(byteArrayOf(0, i.toByte(), -1)) }
        }
        val store = ProfileStore(root)
        val original = store.active()
        assertEquals("default", original.id)
        assertEquals(File(root, "profiles/default"), original.home)
        assertFalse(legacy.exists())
        assertEquals("rwx------", PosixFilePermissions.toString(Files.getPosixFilePermissions(original.home.toPath())))
        assertEquals(original, ProfileStore(root).active())
        files.forEachIndexed { i, name ->
            assertArrayEquals(byteArrayOf(0, i.toByte(), -1), File(original.home, name).readBytes())
        }
        val second = store.create("另一台服务器")
        assertTrue(second.home.isDirectory)
        assertTrue(second.home.listFiles()!!.isEmpty())
        assertFalse(store.delete(original.id))
        store.switchTo(second.id)
        assertFalse(store.delete(second.id))
        assertEquals(second.id, ProfileStore(root).active().id)
        store.rename(second.id, "new")
        assertEquals("new", store.active().name)
        assertEquals(2, store.list().size)
        store.switchTo(original.id)
        assertTrue(store.delete(second.id))
        assertFalse(second.home.exists())
        assertEquals(listOf(original), store.list())
        assertEquals("dev.syncclip.local.v1", DeviceKey.aliasFor(original.id))
        assertNotEquals(DeviceKey.aliasFor(original.id), DeviceKey.aliasFor(second.id))
    }

    @Test fun interruptedRegistryCreationAndUnexpectedLegacyCollisionPreserveAllFiles() {
        val target = File(temp.root, "profiles/default").apply { mkdirs() }
        File(target, "device").writeText("kept")
        val legacy = File(temp.root, "engine").apply { mkdir() }
        File(legacy, "device").writeText("other")
        val store = ProfileStore(temp.root)
        assertThrows(IllegalStateException::class.java) { store.active() }
        assertEquals("other", File(legacy, "device").readText())
        assertEquals("kept", File(target, "device").readText())
        legacy.renameTo(File(temp.root, "unrelated"))
        assertEquals(target, store.active().home)
        assertFalse(store.delete("../unrelated"))
        assertEquals("kept", File(target, "device").readText())
    }

    @Test fun independentLeasesNeverAttachToTheWrongProfile() {
        val starts = mutableListOf<String>()
        var stops = 0
        val lifecycle = EngineLifecycle({ home, _ -> starts.add(home) }, { stops++ })
        val main = checkNotNull(lifecycle.acquire("one"))
        val quick = checkNotNull(lifecycle.acquire("one"))
        assertNull(lifecycle.acquire("two"))
        quick.close()
        assertTrue(main.isActive())
        lifecycle.retire()
        val current = checkNotNull(lifecycle.acquire("two"))
        assertFalse(main.isActive())
        main.close()
        assertTrue(current.isActive())
        assertEquals(1, stops)
        current.close()
        assertEquals(2, stops)
        assertEquals(listOf("one", "two"), starts)
    }

    @Test fun retirementDoesNotJoinAReaderWhileHoldingTheLifecycleMonitor() {
        for (switch in listOf(false, true)) {
            val store = ProfileStore(temp.newFolder())
            val one = store.active()
            val two = store.create("next")
            val entered = CountDownLatch(1)
            val stopping = CountDownLatch(1)
            val callbackDone = CountDownLatch(1)
            val inactive = AtomicBoolean()
            val lifecycle = EngineLifecycle({ _, _ -> true }, { stopping.countDown() },
                waitForRemote = { RemoteWrite("text", "", "text/plain", 1, "x", null, false, 0) })
            val owner = checkNotNull(lifecycle.acquire(one.home.absolutePath))
            owner.listenRemote {
                entered.countDown()
                if (stopping.await(3, TimeUnit.SECONDS)) {
                    inactive.set(!owner.isActive())
                    // The exiting reader must never wait for its own retirement.
                    check(lifecycle.acquire(one.home.absolutePath) == null)
                    owner.close()
                    callbackDone.countDown()
                }
            }
            assertTrue(entered.await(3, TimeUnit.SECONDS))
            var next: EngineLifecycle.Lease? = null
            val closer = thread(isDaemon = true) {
                if (switch) {
                    next = lifecycle.switchProfile(store, two.id, { true }) {
                        lifecycle.acquire(store.active().home.absolutePath)
                    }
                } else owner.close()
            }
            assertTrue(callbackDone.await(3, TimeUnit.SECONDS))
            closer.join(3000)
            assertFalse(closer.isAlive)
            assertTrue(inactive.get())
            if (switch) {
                assertEquals(two.home.absolutePath, next?.home)
                assertTrue(next?.isActive() == true)
                next?.close()
            }
        }
    }

    @Test fun switchProfileWaitsForTheLastOwnersReaderToExit() {
        fun awaitWaiting(worker: Thread) {
            val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(3)
            while (worker.isAlive && worker.state != Thread.State.WAITING && System.nanoTime() < deadline) {
                worker.join(1)
            }
            assertEquals(Thread.State.WAITING, worker.state)
        }
        val store = ProfileStore(temp.root)
        val one = store.active()
        val two = store.create("next")
        val entered = CountDownLatch(1)
        val stopping = CountDownLatch(1)
        val releaseReader = CountDownLatch(1)
        val lifecycle = EngineLifecycle({ _, _ -> true }, { stopping.countDown() }, { "text" })
        val owner = checkNotNull(lifecycle.acquire(one.home.absolutePath))
        owner.listen {
            entered.countDown()
            releaseReader.await(10, TimeUnit.SECONDS)
        }
        assertTrue(entered.await(3, TimeUnit.SECONDS))
        val closer = thread(isDaemon = true) { owner.close() }
        assertTrue(stopping.await(3, TimeUnit.SECONDS))
        awaitWaiting(closer)
        val purges = AtomicInteger()
        var next: EngineLifecycle.Lease? = null
        val switcher = thread(isDaemon = true) {
            next = lifecycle.switchProfile(store, two.id, { purges.incrementAndGet(); true }) {
                lifecycle.acquire(store.active().home.absolutePath)
            }
        }
        try {
            awaitWaiting(switcher)
            val interrupted = AtomicBoolean()
            val waiter = thread(isDaemon = true) {
                val lease = lifecycle.acquire(one.home.absolutePath)
                interrupted.set(lease == null && Thread.currentThread().isInterrupted)
            }
            awaitWaiting(waiter)
            waiter.interrupt()
            waiter.join(3000)
            assertTrue(interrupted.get())
            assertEquals(one.id, store.active().id)
            assertEquals(0, purges.get())
        } finally {
            releaseReader.countDown()
        }
        closer.join(3000)
        switcher.join(3000)
        assertFalse(closer.isAlive)
        assertFalse(switcher.isAlive)
        assertEquals(1, purges.get())
        assertEquals(two.id, store.active().id)
        assertEquals(two.home.absolutePath, next?.home)
        assertTrue(next?.isActive() == true)
        next?.close()
    }

    @Test fun coldWakeRejectsUnpairedAndLockedProfilesBeforeCheckingTheEnvironment() {
        val home = temp.newFolder()
        for (file in listOf("device", "vault")) {
            assertFalse(MobilePolicy.canSyncOnce(home) { error("unpaired") })
            val credentials = File(home,file).apply { writeText("fixture") }
            assertTrue(MobilePolicy.canSyncOnce(home) { it == 0L })
            val lock = File(home,"locked").apply { writeText("1") }
            assertFalse(MobilePolicy.canSyncOnce(home) { error("locked") })
            lock.delete()
            credentials.delete()
        }
    }

    @Test fun onlyTheBitmapDecoderIsSerialized() {
        val methods = ImageDecode::class.java.declaredMethods.associateBy { it.name }
        assertFalse(java.lang.reflect.Modifier.isSynchronized(methods.getValue("decode").modifiers))
        assertTrue(java.lang.reflect.Modifier.isSynchronized(methods.getValue("decodeBytes").modifiers))
    }

    @Test fun diagnosticsOnlyAcceptEnumsAndDiscardTheOldest() {
        DiagLog.clear()
        DiagLog.record(DiagLog.Module.OTP, DiagLog.Level.ERROR, DiagLog.Event.FAILED)
        repeat(499) { DiagLog.record(DiagLog.Module.MEDIA, DiagLog.Level.INFO, DiagLog.Event.COMPLETED) }
        DiagLog.record(DiagLog.Module.PROFILE, DiagLog.Level.WARN, DiagLog.Event.SWITCHED)
        assertEquals(500, DiagLog.snapshot().size)
        assertTrue(DiagLog.snapshot(DiagLog.Module.OTP).isEmpty())
        assertEquals(499, DiagLog.snapshot(level = DiagLog.Level.INFO).size)
        assertEquals(1, DiagLog.snapshot(DiagLog.Module.PROFILE, DiagLog.Level.WARN).size)
        assertFalse(DiagLog.export().contains("FAILED"))
        assertTrue(DiagLog::class.java.declaredMethods.filter { it.name == "record" }
            .single().parameterTypes.all { it.isEnum })
        assertTrue(DiagLog.export().lines().drop(1).all { Regex("[0-9]+ [A-Z_]+ [A-Z_]+ [A-Z_]+").matches(it) })
        DiagLog.clear()
    }

    @Test fun coldPolicyRoundTripsWithoutLoadingNative() {
        val dark = EnvState(true, false, false, false)
        val policy = MobilePolicy(pauseOnMetered = true)
        assertEquals(policy, MobilePolicy.fromJson(policy.toJson()))
        assertEquals(5L * 1024 * 1024, policy.autoDownloadMaxBytes)
        assertFalse(policy.e2eeAutoWriteImages)
        assertFalse(policy.autoDownloadOnMetered)
        assertTrue(policy.allowsSyncOnce(dark, 100, 100))
        assertFalse(policy.allowsSyncOnce(dark, 101, 100))
        assertFalse(policy.allowsSyncOnce(dark.copy(batterySaver = true), 0))
        assertFalse(policy.allowsSyncOnce(dark.copy(metered = true), 0))
        assertFalse(policy.allowsSyncOnce(dark.copy(netAvailable = false), 0))
        val home = temp.newFolder()
        File(home, "pause").writeText(Long.MAX_VALUE.toString())
        assertEquals(Long.MAX_VALUE, MobilePolicy.pauseUntilMs(home))
    }

    @Test fun mediaBoundsAndPublicSaveLoopGuard() {
        assertEquals(4, ImageDecode.sampleSize(4096, 2160, 1024))
        assertEquals(2, ImageDecode.sampleSize(1024, 1537, 1536))
        assertThrows(IllegalArgumentException::class.java) { ImageDecode.sampleSize(0, 1, 1024) }
        val oversized = ByteArray(ImageDecode.MAX_BYTES + 1) { 3 }
        assertNull(ImageDecode.decodeBytes(oversized))
        assertTrue(oversized.all { it == 0.toByte() })
        assertFalse(MediaStoreSaver.allowSave(encrypted = true, automatic = true))
        assertTrue(MediaStoreSaver.allowSave(encrypted = true, automatic = false))
        for (id in 1L..129L) MediaStoreSaver.remember(id)
        assertEquals(128, MediaStoreSaver.ignoreMediaIds.size)
        assertFalse(1L in MediaStoreSaver.ignoreMediaIds)
        assertTrue(129L in MediaStoreSaver.ignoreMediaIds)
    }
}
