package dev.syncclip

import org.junit.Assert.*
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.EOFException

class ClipboardAdmissionTest {
    @Test fun ownExportsLabelsAndSensitiveClipsNeverPass() {
        assertFalse(ClipboardAdmission.allowed(LABEL, false))
        assertFalse(ClipboardAdmission.allowed(null, true))
        assertTrue(ClipboardAdmission.allowed(null, false))
        assertTrue(ClipboardAdmission.allowed("not $LABEL", false))
        for (authority in listOf(null, "", "dev.syncclip.exports", "10@dev.syncclip.exports",
                "10@DEV.SYNCCLIP.EXPORTS", "10@0@media", "0@media", "12@media", "name@media",
                "-1@media", "@media", "10@", "10@media/path"))
            assertNull(authority, ClipboardAdmission.authority(authority, "dev.syncclip", 10))
        assertEquals("media", ClipboardAdmission.authority("10@media", "dev.syncclip", 10))
        assertEquals("media", ClipboardAdmission.authority("media", "dev.syncclip", 10))
    }

    @Test fun unreadableEmptyAndUnboundedFilesNeverReachSubmission() {
        val prefs = FeaturePrefs(backgroundImages = true, backgroundFiles = true, backgroundFileMaxBytes = 1024)
        for (mime in listOf("image/png", "application/pdf")) {
            assertFalse(ClipboardAdmission.accepts(mime, false, 12, prefs))
            assertFalse(ClipboardAdmission.accepts(mime, true, 0, prefs))
            assertFalse(ClipboardAdmission.accepts(mime, true, -2, prefs))
        }
        assertFalse(ClipboardAdmission.accepts("application/pdf", true, -1, prefs))
        assertFalse(ClipboardAdmission.accepts("application/pdf", true, 1025, prefs))
        assertTrue(ClipboardAdmission.accepts("application/pdf", true, 1024, prefs))
        assertTrue(ClipboardAdmission.accepts("image/png", true, -1, prefs))
        assertFalse(ClipboardAdmission.accepts("image/png", true, 120, prefs.copy(backgroundImages = false)))
        assertFalse(ClipboardAdmission.accepts("application/pdf", true, 120, FeaturePrefs()))
        assertFalse(ClipboardAdmission.accepts("application/pdf", true, 1, prefs.copy(backgroundFileMaxBytes = 0)))
    }

    @Test fun mimeAndHeaderMustAgree() {
        assertEquals("image/jpeg", ClipboardAdmission.mime("IMAGE/JPG; charset=utf-8", "test"))
        assertEquals("image/webp", ClipboardAdmission.mime("image/*", "test.WeBp"))
        assertEquals("application/octet-stream", ClipboardAdmission.mime(null, "test"))
        assertFalse(ClipboardAdmission.image("image/heic"))
        val headers = mapOf("image/png" to byteArrayOf(-119, 80, 78, 71, 13, 10, 26, 10),
            "image/gif" to "GIF89a".toByteArray(), "image/jpeg" to byteArrayOf(-1, -40, -1),
            "image/webp" to "RIFF0123WEBP".toByteArray())
        for ((mime, bytes) in headers) {
            assertTrue(ClipboardAdmission.validHeader(mime, bytes))
            assertFalse(ClipboardAdmission.validHeader(mime, bytes.copyOf(bytes.size - 1)))
            assertFalse(ClipboardAdmission.validHeader(mime, "invalid".toByteArray()))
        }
    }

    @Test fun exportedNamesAreSingleSafeComponents() {
        for (bad in listOf(null, "", "..", "../photo.jpg", "a\\b", "NUL.txt", "COM1", "file.", "a\u0000b",
                "a:b", "a?b", "图".repeat(86))) assertEquals("shared.bin", ClipboardAdmission.fileName(bad))
        assertEquals("截图 01.png", ClipboardAdmission.fileName(" 截图 01.png "))
    }

    @Test fun frameHeaderIsBigEndianBoundedAndReadWithoutLookahead() {
        val bytes = ClipFrame.header(Message.ATTACHMENT, 0x010203)
        assertArrayEquals(byteArrayOf(2, 5, 0, 1, 2, 3), bytes)
        val stream = object : ByteArrayInputStream(bytes + byteArrayOf(42)) {
            override fun read(b: ByteArray, off: Int, len: Int) = super.read(b, off, minOf(2, len))
        }
        var claims = 0
        assertEquals(Message.ATTACHMENT to 0x010203, ClipFrame.parse(stream.exact(6) { claims++ }))
        assertEquals(3, claims)
        assertEquals(42, stream.read())
        assertThrows(EOFException::class.java) { stream.exact(1) }
        assertThrows(IllegalArgumentException::class.java) { ClipFrame.header(Message.TEXT, ClipFrame.MAX + 1) }
        assertThrows(IllegalArgumentException::class.java) { ClipFrame.parse(bytes.clone().apply { this[0] = 1 }) }
        assertThrows(IllegalArgumentException::class.java) { ClipFrame.parse(bytes.clone().apply { this[2] = -1 }) }
        assertThrows(NoSuchElementException::class.java) { ClipFrame.parse(bytes.clone().apply { this[1] = 100 }) }
        assertFalse(Message.TEXT.fd)
        assertTrue(Message.SCREENSHOT.fd)
    }

    @Test fun remoteWriteRevalidatesGenerationAfterPreparingExport() {
        val image = RemoteWrite("image", "id", "image/png", 42, null, "photo.png", false, 10)
        assertTrue(RemoteAdmission.write(image, 10, false, false))
        assertFalse(RemoteAdmission.write(image, 11, false, false))
        assertFalse(RemoteAdmission.write(image, 10, true, true))
        assertTrue(RemoteAdmission.save(image, true))
        assertFalse(RemoteAdmission.save(image, false))
        assertTrue(RemoteAdmission.save(image.copy(kind = "file"), true))
        assertFalse(RemoteAdmission.save(image.copy(kind = "text"), true))
    }

    @Test fun encryptedOptInOnlyChangesImageWriteBackNeverAutoSave() {
        val image = RemoteWrite("image", "id", "image/jpeg", 42, null, "photo.jpg", true, 5)
        assertFalse(RemoteAdmission.write(image, 5, true, MobilePolicy().e2eeAutoWriteImages))
        assertTrue(RemoteAdmission.write(image, 5, true, true))
        assertFalse(RemoteAdmission.write(image, 6, true, true))
        assertFalse(RemoteAdmission.save(image, true))
        assertFalse(RemoteAdmission.save(image.copy(kind = "file"), true))
        assertFalse(RemoteAdmission.write(image.copy(kind = "file"), 5, true, true))
        assertTrue(RemoteAdmission.write(image.copy(kind = "file", encrypted = false), 5, false, false))
        assertTrue(RemoteAdmission.write(image.copy(kind = "text", text = "example"), 5, true, false))
        assertFalse(RemoteAdmission.write(image.copy(kind = "text"), 5, true, false))
        assertFalse(RemoteAdmission.write(image.copy(kind = "tree"), 5, true, true))
    }

    @Test fun unsupportedNameProjectionFallsBackButPermissionDenialsPropagate() {
        val fallback = "document.pdf"
        assertEquals("report.pdf", ClipboardAdmission.displayName(fallback) { "report.pdf" })
        assertEquals(fallback, ClipboardAdmission.displayName(fallback) { null })
        assertEquals(fallback, ClipboardAdmission.displayName(fallback) { throw UnsupportedOperationException() })
        assertEquals(fallback, ClipboardAdmission.displayName(fallback) {
            throw java.lang.reflect.InvocationTargetException(IllegalArgumentException())
        })
        assertThrows(SecurityException::class.java) {
            ClipboardAdmission.displayName(fallback) { throw SecurityException() }
        }
        assertThrows(SecurityException::class.java) {
            ClipboardAdmission.displayName(fallback) {
                throw java.lang.reflect.InvocationTargetException(SecurityException())
            }
        }
    }

    @Test fun screenOffAloneAllowsClipboardMedia() {
        for (reason in listOf("manual", "battery_saver", "metered"))
            assertTrue(ClipboardAdmission.paused(reason))
        assertFalse(ClipboardAdmission.paused("screen_off"))
        assertFalse(ClipboardAdmission.paused(null))
    }
}
