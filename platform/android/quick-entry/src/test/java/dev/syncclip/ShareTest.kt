package dev.syncclip

import org.junit.Assert.assertEquals
import org.junit.Test

class ShareTest {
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
