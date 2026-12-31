package dev.syncclip

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import org.junit.Assert.*
import org.junit.Test
import java.net.InetAddress
import java.nio.ByteBuffer

class ScannerTest {
    @Test fun offlineQrRoundTripFromPaddedCameraPlane() {
        val sid = "ab".repeat(16)
        val pin = "cd".repeat(32)
        val token = "f1".repeat(32)
        val invites = listOf(
            "syncclip://pair?v=1&sid=$sid&ep=host.local:8765&pin=$pin&tok=$token",
            "syncclip://pair?v=2&sid=$sid&ep=[2001:db8::1]:8765&pin=${"A".repeat(43)}&tok=${"B".repeat(43)}&mode=encrypted&admin=$pin"
        )
        for (uri in invites) {
            val qr = QRCodeWriter().encode(uri, BarcodeFormat.QR_CODE, 512, 512)
            val stride = qr.width + 32
            val data = ByteBuffer.allocate(7 + (qr.height-1)*stride + qr.width)
            for (row in 0 until qr.height) {
                data.position(7 + row*stride)
                for (x in 0 until qr.width) data.put(if (qr[x,row]) 0 else -1)
            }
            data.position(7)
            assertEquals(uri, readQr(luminance(data, qr.width, qr.height, stride), qr.width, qr.height))
        }
        assertNull(readQr(ByteArray(256*256),256,256))
    }

    @Test fun discoveryOffersAddressesOnly() {
        assertEquals("192.168.1.2:8765", authority(InetAddress.getByName("192.168.1.2"),8765))
        val v6 = InetAddress.getByName("2001:db8::1")
        assertEquals("[${v6.hostAddress}]:8765", authority(v6,8765))
        assertNull(authority(InetAddress.getLoopbackAddress(),8765))
        assertNull(authority(v6,0))
        assertNull(authority(InetAddress.getByName("fe80::1"),8765))
    }

    @Test fun subsamplingBoundsLongThinAndHighResolutionImages() {
        assertEquals(1, sampleSize(80,128,256))
        assertEquals(8, sampleSize(4096,2048,512))
        assertEquals(256, sampleSize(1,65535,256))
    }
}
