package dev.syncclip

import org.junit.Assert.*
import org.junit.Test
import dev.syncclip.OtpDeduper.Source.AUTOMATIC
import dev.syncclip.OtpDeduper.Source.CLIPBOARD

class OtpExtractorTest {
    private fun OtpDeduper.submit(code: String, source: OtpDeduper.Source = AUTOMATIC): Boolean {
        val ticket = reserve(code, source) ?: return false
        finish(ticket, true)
        return true
    }

    @Test fun bilingualAndBidirectional() {
        for ((text, code) in listOf(
            "【服务】您的验证码是：012345，5分钟内有效。" to "012345",
            "4321 是您的登录码，请勿泄露" to "4321",
            "安全码【A1b2C3】" to "A1b2C3",
            "１２３４５６为您的短信验证码" to "123456",
            "动态口令为 123-456" to "123456",
            "G-123456 is your Google verification code." to "123456",
            "G-012345" to "012345",
            "Your verification code is 082910" to "082910",
            "123-456 is your one-time password" to "123456",
            "Z2w5 is your login code" to "Z2w5",
            "Your OTP: 98123456. Valid for 30 seconds." to "98123456",
            "Use 446688 to complete verification code entry" to "446688",
            "验证码（用于登录客户端） 654321" to "654321",
            "2025 年更新，客服 10086，您的验证码为 3567" to "3567",
        )) assertEquals(text, code, OtpExtractor.extract(text))
    }

    @Test fun rejectsUnrelatedCodesAndMessages() {
        for (noise in listOf("zip", "postal", "error", "status", "area", "promo", "coupon",
                "discount", "exit", "HTTP", "build"))
            assertNull(noise, OtpExtractor.extract("Your $noise code is 123456"))
        for (prefix in listOf("#", "$", "¥", "＃", "＄", "￥")) {
            assertNull(OtpExtractor.extract("Code: ${prefix}123456"))
            assertNull(OtpExtractor.extract("$prefix 123456 is your code"))
        }
        for (noise in listOf("快递", "运单", "订单号", "尾号", "余额", "消费"))
            assertNull(noise, OtpExtractor.extract("$noise 验证码 123456"))
        for (text in listOf("456123", "Call 123456", "G-12345", "G-1234567", "verification code ABCDEF",
                "OTP is 123", "OTP 123456789", "code is 123456789ABC", "OTP: 2024", "验证码 10:30",
                "验证码 2024-10-12", "验证码过期请咨询客服 10086", "验证码咨询电话 400-800-1234",
                "Your code expires in 1000 seconds", "验证码 1234年", "OTP " + "x".repeat(26) + " 453672",
                "Code: 2024-12-31 13:48:01", "验证码 95555", "验证码 13800138000"))
            assertNull(text, OtpExtractor.extract(text))
    }

    @Test fun ignoresSelfOngoingAndSummary() {
        val input = "otp 987654"
        assertNull(OtpExtractor.extract(input, ongoing = true))
        assertNull(OtpExtractor.extract(input, groupSummary = true))
        assertNull(OtpExtractor.extract(input, packageName = "mine", ownPackage = "mine"))
        assertEquals("987654", OtpExtractor.extract(input, packageName = "other", ownPackage = "mine"))
    }

    @Test fun allSourcesUseSameWindowFromFirstAdmission() {
        var now = 0L
        val seen = OtpDeduper { now }
        assertTrue(seen.submit(OtpExtractor.extract("验证码 123-456")!!))
        now = 1000
        assertFalse(seen.submit(OtpExtractor.extract("G-123456")!!))
        now = 119999
        assertFalse(seen.submit(OtpExtractor.clipboardCode("１２３４５６")!!, CLIPBOARD))
        now = 120000
        assertTrue(seen.submit("123456", CLIPBOARD))
        assertFalse(seen.submit("123456", AUTOMATIC))
    }

    @Test fun onlyLastSixteenDigestsAreKept() {
        val seen = OtpDeduper { 0 }
        repeat(17) { assertTrue(seen.submit((230000 + it).toString())) }
        assertFalse(seen.submit("230001"))
        assertTrue(seen.submit("230000"))
    }

    @Test fun explicitShortCopiesRepeatButSuppressLateAutomaticDeliveries() {
        var now = 0L
        val seen = OtpDeduper { now }
        val first = OtpExtractor.clipboardCode("８０８０")!!
        assertEquals("8080", first)
        assertEquals("123456", OtpExtractor.clipboardCode("１２３－４５６"))
        assertTrue(seen.submit(first, CLIPBOARD))
        assertTrue(seen.submit("9000", CLIPBOARD))
        now = 20_000
        assertTrue(seen.submit("8080", CLIPBOARD))
        now = 120_000
        assertFalse(seen.submit("8080", AUTOMATIC))
        now = 140_000
        assertTrue(seen.submit("8080", AUTOMATIC))
        assertFalse(seen.submit("8080", CLIPBOARD))
    }

    @Test fun clipboardPathActuallySubmitsBothCopiesAroundOtherText() {
        val submitted = mutableListOf<String>()
        val copies = listOf("8080", "其他", "8080")
        for (text in copies) assertTrue(OtpSync.clipboard(text, enabled = true, submit = submitted::add))
        assertEquals(copies, submitted)
    }

    @Test fun anOfflineLocalCopyPreventsRewritingOnRefreshButAllowsExplicitCopies() {
        val seen = OtpDeduper { 0 }
        val ticket = seen.reserve("882244", AUTOMATIC)!!
        assertNull(seen.reserve("882244", AUTOMATIC))
        seen.finish(ticket, submitted = false, copiedLocally = true)
        assertNull(seen.reserve("882244", AUTOMATIC))
        assertTrue(seen.submit("882244", CLIPBOARD))
        val failed = seen.reserve("990011", AUTOMATIC)!!
        seen.finish(failed, submitted = false)
        assertTrue(seen.submit("990011", AUTOMATIC))
    }

    @Test fun policyBlocksBothStatusAndAcquisitionBeforeAnyNativeCall() {
        assertFalse(OtpDelivery.withEngine(false, { error("status called") }) { error("engine acquired") })
        assertTrue(OtpDelivery.withEngine(true, { false }) { cold -> cold })
        assertTrue(OtpDelivery.withEngine(true, { true }) { cold -> !cold })
    }

    @Test fun blankExpandedBodyFallsBackToNormalNotificationText() {
        assertEquals("OTP 123456", OtpExtractor.notificationBody("   \n", "OTP 123456"))
        assertEquals("OTP 123456", OtpExtractor.notificationBody("OTP 123456", "truncated"))
        assertNull(OtpExtractor.notificationBody(null, "  "))
    }

    @Test fun aColdStartMayConnectOnceButOfflineEventsNeverQueue() {
        assertEquals(OtpDelivery.Decision.CONNECT_ONCE, OtpDelivery.decide(true, false, false, true, true))
        assertEquals(OtpDelivery.Decision.SUBMIT, OtpDelivery.decide(true, false, true, true, true))
        assertEquals(OtpDelivery.Decision.DROP, OtpDelivery.decide(true, false, false, false, true))
        assertEquals(OtpDelivery.Decision.DROP, OtpDelivery.decide(true, false, false, true, false))
        assertEquals(OtpDelivery.Decision.DROP, OtpDelivery.decide(true, true, true, true, true))
        assertEquals(OtpDelivery.Decision.DROP, OtpDelivery.decide(false, false, true, false, true))
    }

    @Test fun purgeIsBoundToAnActivePlainProfileAndServer() {
        assertTrue(OtpDelivery.canPurge("a", "server", "a", "server", false, true))
        assertFalse(OtpDelivery.canPurge("a", "server", "b", "server", false, true))
        assertFalse(OtpDelivery.canPurge("a", "server", "a", "other", false, true))
        assertFalse(OtpDelivery.canPurge("a", "server", "a", "server", true, true))
        assertFalse(OtpDelivery.canPurge("a", "server", "a", "server", false, false))
    }
}
