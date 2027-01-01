package dev.syncclip

import java.io.Closeable
import java.io.IOException
import org.junit.Assert.*
import org.junit.Test

class ScreenshotFailureTest {
    private class Endpoint : Closeable {
        var closes = 0
        override fun close() { closes++ }
    }

    @Test fun jpegExtensionIsIncludedInTheUtf8Limit() {
        assertEquals("photo.jpg", JpegPipe.filename("photo.heic"))
        assertEquals("screenshot.jpg", JpegPipe.filename("a".repeat(255)))
        assertEquals("screenshot.jpg", JpegPipe.filename("图".repeat(84) + ".a"))
        assertEquals(255, JpegPipe.filename("a".repeat(251)).toByteArray().size)
    }

    @Test fun failedPipeCreationRecyclesTheBitmap() {
        var recycled = 0
        assertThrows(IOException::class.java) {
            JpegPipe.transfer<Endpoint>({ throw IOException() }, { fail() }, { recycled++ }, { true }, { true })
        }
        assertEquals(1, recycled)
    }

    @Test fun failedThreadStartClosesBothEndsAndRecyclesOnce() {
        val ends = arrayOf(Endpoint(), Endpoint())
        var recycled = 0
        assertThrows(IllegalStateException::class.java) {
            JpegPipe.transfer({ ends }, { error("Could not start") }, { recycled++ }, { true }, { true })
        }
        assertEquals(listOf(1, 1), ends.map { it.closes })
        assertEquals(1, recycled)
    }

    @Test fun encoderRuntimeFailureCannotEscapeTheWriterOrLeakResources() {
        val ends = arrayOf(Endpoint(), Endpoint())
        var recycled = 0
        lateinit var writer: () -> Unit
        val result = JpegPipe.transfer({ ends }, { writer = it }, { recycled++ },
            { throw IllegalArgumentException() }, { false })
        assertFalse(result)
        assertEquals(listOf(1, 0), ends.map { it.closes })
        assertEquals(0, recycled)
        writer()
        assertEquals(listOf(1, 1), ends.map { it.closes })
        assertEquals(1, recycled)
        assertEquals(DiagLog.Event.READ_FAILED, DiagLog.snapshot(DiagLog.Module.SCREENSHOT).last().event)
    }

    @Test fun badFilePreservesRootAndOnlyLostDirectoryActivatesFallback() {
        var fallbacks = 0
        val errors = mutableListOf<ClipError>()
        reportCaptureFailure(ClipError.SCREENSHOT_READ_FAILED, errors::add) { fallbacks++ }
        assertEquals(0, fallbacks)
        assertTrue(errors.isEmpty())
        assertEquals(DiagLog.Event.READ_FAILED, DiagLog.snapshot(DiagLog.Module.SCREENSHOT).last().event)
        reportCaptureFailure(ClipError.SCREENSHOT_WATCH_LOST, errors::add) { fallbacks++ }
        assertEquals(1, fallbacks)
        assertEquals(listOf(ClipError.SCREENSHOT_WATCH_LOST), errors)
    }
}
