package dev.syncclip

import java.security.InvalidKeyException
import java.security.KeyStoreException
import java.security.UnrecoverableKeyException
import javax.crypto.BadPaddingException
import org.junit.Assert.*
import org.junit.Test

class DeviceKeyTest {
    @Test fun staleAliasIsReplacedOnlyOnce() {
        for (failure in listOf(KeyStoreException(), InvalidKeyException(), UnrecoverableKeyException())) {
            val events = mutableListOf<String>()
            val wrapped = DeviceKey.wrapWithRetry(true, { events.add("delete") }) {
                events.add("wrap")
                if (events.size == 1) throw failure
                byteArrayOf(42)
            }
            assertEquals(listOf("wrap", "delete", "wrap"), events)
            assertArrayEquals(byteArrayOf(42), wrapped)
        }
        var retries = 0
        assertThrows(InvalidKeyException::class.java) {
            DeviceKey.wrapWithRetry(true, { retries++ }) { throw InvalidKeyException() }
        }
        assertEquals(1, retries)
    }

    @Test fun freshKeyOrUnrelatedFailureIsNeverRetried() {
        assertThrows(InvalidKeyException::class.java) {
            DeviceKey.wrapWithRetry(false, { fail("fresh key") }) { throw InvalidKeyException() }
        }
        assertThrows(BadPaddingException::class.java) {
            DeviceKey.wrapWithRetry(true, { fail("unrelated failure") }) { throw BadPaddingException() }
        }
    }
}
