package dev.syncclip

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ConsumerUiTest {
    @Test fun inputNormalizationAndServerAddressValidation() {
        assertEquals("host.local:8765", "  host.local:\r\n8765 \u200b".cleanAddress())
        assertEquals("syncclip://pair?v=2", "\ufeffsyncclip://pair?\nv=2\n".cleanAddress())
        listOf("office:1", "192.168.1.8:65535", "[2001:db8::9]:8765").forEach {
            assertTrue(it, validEndpoint(it))
        }
        listOf("", "host", ":123", "a:+1", "host:0", "h:65536", "a@b:80", "h:3/", "host:NaN",
            "2001:db8::9:8765", "[bad]:12", "https://host:443").forEach { assertFalse(it, validEndpoint(it)) }
    }

    @Test fun providerSuppliedNamesNeverBecomePathsOrWindowsDevices() {
        listOf(null, ".", "..", "NUL.txt", "con ", "COM1.pdf", "长".repeat(100)).forEach {
            assertEquals("shared.bin", safeFilename(it))
        }
        assertEquals("photo.jpg", safeFilename("photo.jpg"))
        assertEquals("a_b_c_.txt", safeFilename("a/b\\c\n.txt"))
    }

    @Test fun snapshotUsesStableIdsAndDoesNotTreatPreviewAsFullText() {
        val image = JSONObject().put("kind", "image").put("item_id", "ab".repeat(32))
            .put("cached", false).put("size_bytes", 14000000).put("mime", "image/png").put("name", JSONObject.NULL)
        val text = JSONObject().put("kind", "text").put("item_id", "cd".repeat(32))
            .put("preview", "https://example.org").put("cached", true)
        val items = JSONObject().put("RecentItems", JSONArray(listOf(image, text, image))).recent()
        assertEquals(2, items.size)
        assertTrue(items.first().image)
        assertFalse(items.first().cached)
        assertEquals("", items.first().name)
        assertTrue(items.last().link)
        assertEquals(14_000_000L, items.first().size)
    }

    @Test fun historySelectionPreservesOriginalRevisionsAcrossAppendsAndRefresh() {
        fun row(id: Int, revision: Int) = JSONObject()
            .put("item_id", JSONArray(List(32) { id })).put("kind", "Text").put("record_rev", revision)
            .put("starred", false).put("pinned", false).put("deleted", false)
        fun snapshot(item: JSONObject) = JSONObject().put("ResetSnapshot", JSONObject()
            .put("revision", 4).put("rows", JSONArray().put(item)))
        val m = Mirror()
        m.apply(snapshot(row(255, 12)))
        m.toggle(m.rows.single())
        assertEquals("ff".repeat(32), m.checked.keys.single())
        m.apply(JSONObject().put("ApplyPatch", JSONObject().put("base_revision", 4).put("new_revision", 5)
            .put("ops", JSONArray().put(JSONObject().put("Append", JSONObject()
                .put("rows", JSONArray().put(row(1, 17))))))))
        m.toggle(m.rows.last())
        assertEquals(2, m.checked.size)
        m.apply(snapshot(row(255, 40)))
        assertEquals(12L, m.checked.getValue("ff".repeat(32)).revision)
        m.toggle(m.rows.single())
        m.toggle(m.checked.values.single())
        assertTrue(m.checked.isEmpty())
    }

    @Test fun progressIsBoundedEvenWhenEncryptedTransportSizesDiffer() {
        assertNull(Progress(2, 0).fraction)
        assertEquals(.5f, Progress(100, 200).fraction)
        assertEquals(1f, Progress(210, 200).fraction)
        assertEquals(0f, Progress(-1, 200).fraction)
    }

    @Test fun diagnosticsAreBoundedFilteredAndContainNoQuery() {
        val rows = List(501) {
            DiagLog.Entry(it.toLong(), DiagLog.Module.MEDIA, if (it == 500) DiagLog.Level.ERROR else DiagLog.Level.INFO,
                if (it == 500) DiagLog.Event.READ_FAILED else DiagLog.Event.COMPLETED)
        }
        assertEquals(500, diagnosticLines(rows, null, "").size)
        assertTrue(diagnosticLines(rows, null, "").first().endsWith("ERROR  MEDIA  READ_FAILED"))
        assertEquals(1, diagnosticLines(rows, DiagLog.Level.ERROR, "read_failed").size)
        assertTrue(diagnosticLines(rows, DiagLog.Level.INFO, "read_failed").isEmpty())
        assertTrue(diagnosticLines(rows, null, "never export this query").isEmpty())
    }

    @Test fun suspendedPushRetirementCannotBeOvertakenByNextAction() = runBlocking {
        val entered = CountDownLatch(1)
        val resume = CompletableDeferred<Unit>()
        val later = CountDownLatch(1)
        val actor = UiActions { later.countDown() }
        actor.enqueue { entered.countDown(); resume.await() }
        assertTrue(entered.await(3, TimeUnit.SECONDS))
        val next = actor.post("new profile")
        assertFalse(later.await(120, TimeUnit.MILLISECONDS))
        resume.complete(Unit)
        next.join()
        assertEquals(0L, later.count)
    }
}
