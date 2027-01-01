package dev.syncclip

import org.junit.Assert.*
import org.junit.Test
import dev.syncclip.ScreenshotPolicy.Action.*

class ScreenshotPolicyTest {
    private val row = ScreenshotPolicy.Row(12, 996, "Pictures/Screenshots/", "long.png", "image/png", 10, false)
    private fun decide(r: ScreenshotPolicy.Row, started: Long = 900, ignored: Set<Long> = emptySet()) =
        ScreenshotPolicy.action(r, 1000, started, ignored)

    @Test fun normalizedDirectorySegmentsOnly() {
        for (dir in listOf("screenshots", "Screenshot", "SCREEN_SHOTS", "screen_shot", "screen-shots",
                "screen-shot", "截屏", "屏幕截图", "截图", "Ｓｃｒｅｅｎｓｈｏｔｓ")) {
            assertTrue(dir, ScreenshotPolicy.allowedDirectory("/storage/emulated/10/DCIM\\ $dir //"))
        }
        for (path in listOf("", "Pictures", "Screenshots.bak", "my-screenshot", "我的截图", "ScreenShots.png",
                "DCIM/../Screenshots", "Pictures/SyncClipboard/Screenshots", "pictures\\SYNCCLIPBOARD\\截图")) {
            assertFalse(path, ScreenshotPolicy.allowedDirectory(path))
        }
    }

    @Test fun ageStartAndSizeLimitsInclusive() {
        assertEquals(UPLOAD, decide(row.copy(dateAddedSec = 910, size = 20L * 1024 * 1024)))
        assertEquals(SKIP, decide(row.copy(dateAddedSec = 909)))
        assertEquals(SKIP, decide(row.copy(dateAddedSec = 1001)))
        assertEquals(SKIP, decide(row.copy(size = 20L * 1024 * 1024 + 1)))
        assertEquals(UPLOAD, decide(row, started = 998))
        assertEquals(SKIP, decide(row, started = 999))
    }

    @Test fun loopGuardsBeforePendingAndOnlyScreenshots() {
        assertEquals(SKIP, decide(row.copy(pending = true), ignored = setOf(12L)))
        assertEquals(SKIP, decide(row.copy(directory = "Pictures/SyncClipboard")))
        assertEquals(SKIP, decide(row.copy(directory = "Pictures", name = "screenshot.png")))
        assertEquals(SKIP, decide(row.copy(name = ".tmp.png")))
        assertEquals(SKIP, decide(row.copy(mime = "image/gif")))
        for (mime in listOf("image/jpeg", "image/png", "image/webp", "image/heic", "image/heif"))
            assertEquals(UPLOAD, decide(row.copy(mime = mime)))
    }

    @Test fun longScreenshotRetriesAreBounded() {
        assertEquals(WAIT, decide(row.copy(pending = true)))
        assertEquals(WAIT, decide(row.copy(name = ".pending-1234.png")))
        assertEquals(WAIT, decide(row.copy(size = 0)))
        assertEquals(400L, ScreenshotPolicy.DEBOUNCE_MS)
        assertEquals(listOf(800L, 1500L, 3000L, null), (0..3).map { ScreenshotPolicy.retryDelay(false, it) })
        assertEquals(List(6) { 2500L }, (0..5).map { ScreenshotPolicy.retryDelay(true, it) })
        assertNull(ScreenshotPolicy.retryDelay(true, 6))
    }

    @Test fun burstOrderUsesIdForTies() {
        val rows = listOf(row, row.copy(id = 1, dateAddedSec = 997), row.copy(id = 22, dateAddedSec = 995),
            row.copy(id = 7))
        assertEquals(listOf(22L, 7L, 12L, 1L), ScreenshotPolicy.ordered(rows).map { it.id })
    }
}
