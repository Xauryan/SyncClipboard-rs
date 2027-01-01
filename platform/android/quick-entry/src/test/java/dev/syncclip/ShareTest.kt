package dev.syncclip

import org.junit.Assert.assertEquals
import org.junit.Test

class ShareTest {
    @Test fun mixedSharesKeepTheirOrderAndDrainTheAcceptedItems() {
        val progress = mutableListOf<String>()
        val submitted = mutableListOf<Int>()
        val result = submitBatch((1..5).toList(), { index, total -> progress.add("$index/$total") }) {
            submitted.add(it)
            if (it == 2) throw SecurityException("revoked")
            it != 4
        }
        assertEquals(listOf(1, 2, 3, 4, 5), submitted)
        assertEquals(listOf("1/5", "2/5", "3/5", "4/5", "5/5"), progress)
        assertEquals(EntryResult(3, 5), result)
        assertEquals("已加入同步队列 3/5，失败 2 项", result.message)
    }

    @Test fun singleShareStaysQuietAndWholeBatchFailureIsReported() {
        val single = submitBatch(listOf("one"), { _, _ -> error("no counter") }) { true }
        assertEquals(EntryResult(true), single)
        assertEquals(null, single.message)
        val rejected = submitBatch(listOf("one", "two"), { _, _ -> }) { false }
        assertEquals(0, rejected.accepted)
        assertEquals("全部 2 项上传失败，请检查内容和权限", rejected.message)
        val complete = submitBatch(listOf("one", "two"), { _, _ -> }) { true }
        assertEquals("已将 2 项加入同步队列", complete.message)
    }

    @Test fun providerNamesArePortable() {
        assertEquals("课表_周五.png", sharedName("课表:周五.png. "))
        assertEquals("safe_name_.jpg", sharedName("safe/name?.jpg"))
        assertEquals("a_b", sharedName("a\u0000b"))
        assertEquals("a_b", sharedName("a\\b"))
        for (name in listOf(null, "", "  ", "..", "CON.txt", "com1", "LPT9.log", "界".repeat(86))) {
            assertEquals("shared.bin", sharedName(name))
        }
    }
}
