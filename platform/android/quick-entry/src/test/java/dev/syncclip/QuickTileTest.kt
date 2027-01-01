package dev.syncclip

import java.io.File
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class QuickTileTest {
    @get:Rule val temp = TemporaryFolder()

    @Test fun lockScreenAlwaysTakesPrecedenceAndVaultMarkersHideDetails() {
        val home = temp.root
        for (encrypted in listOf(false, true))
            assertEquals("解锁后查看", quickSheetSubtitle(locked = true, encrypted))
        assertEquals("点击查看最近记录", quickSheetSubtitle(false, privateSpace(home)))
        for (marker in listOf("vault", "locked")) {
            val file = File(home, marker)
            file.writeText("private contents")
            assertEquals("加密空间", quickSheetSubtitle(false, privateSpace(home)))
            assertTrue(file.delete())
        }
    }

    @Test fun pauseIsProfileLocalAndExpiresAtItsDeadline() {
        val one = temp.newFolder()
        val two = temp.newFolder()
        val pause = File(one, "pause")
        assertFalse(manuallyPaused(one, 10))
        pause.writeText("11")
        assertTrue(manuallyPaused(one, 10))
        assertFalse(manuallyPaused(one, 11))
        pause.writeText(Long.MAX_VALUE.toString())
        assertTrue(manuallyPaused(one, 12))
        assertFalse(manuallyPaused(two, 12))
        assertEquals("\"Resume\"", toggleCommand(manuallyPaused(one, 12)))
        assertEquals("""{"Pause":9223372036854775807}""", toggleCommand(manuallyPaused(two, 12)))
        pause.writeText("0")
        assertFalse(manuallyPaused(one, 12))
    }

    @Test fun sensitiveAndRemoteClipboardItemsNeverReachEitherSubmitter() {
        for (uri in listOf(null, "image")) {
            fun send(sensitive: Boolean, label: CharSequence?) =
                dispatchClipboard(sensitive, label, uri, "text", { error("text") }, { error("image") })
            assertFalse(send(true, null))
            assertFalse(send(false, StringBuilder("dev.syncclip.remote")))
        }
    }

    @Test fun uriTakesPriorityAndRejectedImagesDoNotUploadTheirCaption() {
        val sent = mutableListOf<String>()
        fun send(uri: String?, text: String?) = dispatchClipboard(false, null, uri, text,
            submitText = { sent.add(it) },
            submitImage = { readableContent("content", it, "dev.syncclip", 0) && sent.add(it) })
        assertTrue(send(null, "plain text"))
        assertFalse(send(null, ""))
        assertFalse(send("dev.syncclip.exports", "ignored caption"))
        assertTrue(send("media", "ignored caption"))
        assertEquals(listOf("plain text", "media"), sent)
    }

    @Test fun onlyLocalExternalContentProvidersAreReadable() {
        fun allowed(authority: String?, scheme: String = "content") =
            readableContent(scheme, authority, "dev.syncclip", userId = 10)
        assertTrue(allowed("media"))
        assertTrue(allowed("10@media"))
        for (authority in listOf(null, "", "dev.syncclip.exports", "10@dev.syncclip.exports",
            "10@DEV.SYNCCLIP.EXPORTS", "0@media", "10@0@media", "user@media", "10@"))
            assertFalse(authority, allowed(authority))
        assertFalse(allowed("media", "file"))
        assertFalse(allowed("media", "https"))
    }

    @Test fun eachSupportedImageIsSubmittedOnceWithAnExplicitTypeAndSafeName() {
        val types = mapOf("image/png" to "png", "image/jpeg" to "jpeg", "IMAGE/JPG" to "jpeg",
            "image/gif" to "gif", "image/webp; charset=binary" to "webp")
        for ((input, ext) in types) {
            val calls = mutableListOf<Pair<String, String>>()
            assertTrue(submitClipboardImage(input) { mime, name -> calls.add(mime to name) })
            assertEquals(listOf("image/$ext" to "clipboard.$ext"), calls)
        }
        for (mime in listOf(null, "", "image/*", "image/heic", "image/svg+xml", "text/plain")) {
            assertFalse(submitClipboardImage(mime) { _, _ -> error("must not open") })
        }
        assertFalse(submitClipboardImage("image/png") { _, _ -> false })
    }
}
