package dev.syncclip

import java.io.Closeable
import java.io.IOException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.*
import org.junit.Test

class HelperLifecycleTest {
    private class Socket : Closeable {
        val closed = CountDownLatch(1)
        val closes = AtomicInteger()
        override fun close() {
            closes.incrementAndGet()
            closed.countDown()
        }
    }

    @Test fun shutdownExitsEvenIfAllThreeCleanupOperationsFail() {
        val calls = mutableListOf<String>()
        fun failClose(name: String) {
            calls += name
            throw IOException()
        }
        class Exit : Exception()
        assertThrows(Exit::class.java) {
            ClipHelper.shutdown({ failClose("watch") }, { failClose("listener") }, { failClose("socket") }) {
                calls += "exit"
                throw Exit()
            }
        }
        assertEquals(listOf("watch", "listener", "socket", "exit"), calls)
    }

    @Test fun groupedShellOptionsPrecedeUidAndRetryUsesOnlyUid() {
        val commands = mutableListOf<List<String>>()
        var closes = 0
        val connected = RootLaunch.connect({ closes++ }) { command ->
            commands.add(command)
            if (commands.size == 1) throw IOException()
            assertEquals(1, closes)
            true
        }
        assertTrue(connected)
        assertEquals(listOf("su", "-g", "2000", "-G", "1015", "-G", "1023", "-G", "9997", "2000", "-c"),
            commands.first())
        assertEquals(listOf("su", "2000", "-c"), commands.last())
        assertEquals(2, commands.size)
        assertEquals(1, closes)
    }

    @Test fun twoFailedHandshakesCloseBothAttemptsAndStop() {
        var attempts = 0
        var closes = 0
        assertThrows(TimeoutException::class.java) {
            RootLaunch.connect({ closes++ }) {
                attempts++
                throw TimeoutException()
            }
        }
        assertEquals(2, attempts)
        assertEquals(2, closes)
    }

    @Test fun authenticatedSocketTransfersOnceAndEachSideWipesItsOwnNonce() {
        val nonce = ByteArray(32) { 42 }
        val socket = Socket()
        lateinit var copy: ByteArray
        val handshake = RootHandshake(nonce, { socket }) { _, expected ->
            copy = expected
            assertNotSame(nonce, expected)
            assertArrayEquals(ByteArray(32) { 42 }, expected)
        }
        nonce.fill(0)
        assertSame(socket, handshake.await({ true }))
        assertArrayEquals(ByteArray(32), copy)
        assertEquals(0, socket.closes.get())
        socket.close()
    }

    @Test fun authenticationFailureReleasesDescriptorAndWipesNonce() {
        val socket = Socket()
        lateinit var copy: ByteArray
        val handshake = RootHandshake(ByteArray(32) { 1 }, { socket }) { _, expected ->
            copy = expected
            throw SecurityException()
        }
        assertThrows(ExecutionException::class.java) { handshake.await({ true }) }
        assertArrayEquals(ByteArray(32), copy)
        assertEquals(1, socket.closes.get())
    }

    @Test fun acceptReturningAfterTimeoutClosesWithoutAuthentication() {
        val release = CountDownLatch(1)
        val socket = Socket()
        val handshake = RootHandshake(ByteArray(32), {
            release.await(5, TimeUnit.SECONDS)
            socket
        }) { _, _ -> fail("Late socket reached authentication") }
        assertThrows(TimeoutException::class.java) { handshake.await({ true }, 0) }
        release.countDown()
        assertTrue(socket.closed.await(5, TimeUnit.SECONDS))
        assertEquals(1, socket.closes.get())
    }

    @Test fun timeoutClosesAnAlreadyAcceptedSocketWithoutRacingNonceWipe() {
        val reading = CountDownLatch(1)
        val resume = CountDownLatch(1)
        val verified = CountDownLatch(1)
        val socket = Socket()
        val nonce = ByteArray(32) { 7 }
        val handshake = RootHandshake(nonce, { socket }) { _, expected ->
            reading.countDown()
            resume.await(5, TimeUnit.SECONDS)
            if (expected.all { it == 7.toByte() }) verified.countDown()
        }
        assertThrows(TimeoutException::class.java) {
            handshake.await({ reading.await(5, TimeUnit.SECONDS) }, 0)
        }
        assertEquals(1, socket.closes.get())
        nonce.fill(0)
        resume.countDown()
        assertTrue(verified.await(5, TimeUnit.SECONDS))
    }

    @Test fun earlyChildExitDoesNotWaitForHandshakeDeadline() {
        val socket = Socket()
        val handshake = RootHandshake(ByteArray(32), { socket }) { _, _ -> }
        assertThrows(IOException::class.java) { handshake.await({ false }) }
        assertTrue(socket.closed.await(5, TimeUnit.SECONDS))
    }
}
