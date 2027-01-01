package dev.syncclip

import java.text.Normalizer

/** Only short, isolated ASCII codes. Never log the input, candidates or matched code. */
internal object OtpExtractor {
    private val noise = Regex(
        """(?i)\b(?:zip|postal|error|status|area|promo(?:tional)?|coupon|discount|exit|http|build)[\s-]*code\b|快递|运单|订单号|尾号|余额|消费"""
    )
    private val google = Regex("""(?<![a-zA-Z0-9])G-(\d{6})(?![a-zA-Z0-9])""")
    private val keyword = Regex(
        """(?i)验证码|校验码|动态(?:密码|口令|码)|登录码|确认码|安全码|验证代码|一次性(?:密码|口令|代码)|""" +
            """\b(?:otp|2fa|passcode|one[- ]time(?: password| passcode| code| pin)?|""" +
            """(?:verification|security|authentication|confirmation|login|sign[- ]?in|access|auth|verify) code|code)\b"""
    )
    private val token = Regex("""(?<![A-Za-z0-9])(?:\d{3}-\d{3}|[A-Za-z0-9]{4,8})(?![A-Za-z0-9])""")
    private val bridge = Regex("""(?i)[\s:：,，.。!！【】\[\]()'"\-]*(?:(?:is|for|为|是|为您|如下|您的|is your|是您的|为您的)[\s:：,，.。!！【】\[\]()'"\-]*)?""")
    private val unrelated = Regex(
        """(?i)(?:\b(?:call|tel|phone|support|hotline|service|order|ref|expires? in)|客服|电话|热线|订单|联系|工号)[\s:#-]*$"""
    )
    private val unit = Regex("""(?i)^\s*(?:年|月|日|时|点|分|秒|元|分钟|minutes?\b|seconds?\b|hours?\b|days?\b)""")
    private val year = Regex("""(?:19|20)\d\d""")
    private val numberPrefix = Regex("""[#$¥]\s*$""")
    private val service = Regex("""(?:100(?:00|10|86)|95\d{3,6}|123(?:06|45))""")

    fun extract(
        input: String, ongoing: Boolean = false, groupSummary: Boolean = false,
        packageName: String? = null, ownPackage: String? = null
    ): String? {
        if (ongoing || groupSummary || (packageName != null && packageName == ownPackage) ||
            input.length !in 4..8192) return null
        val text = Normalizer.normalize(input, Normalizer.Form.NFKC)
        if (text.count { it in '0'..'9' } == 0 || noise.containsMatchIn(text)) return null
        google.find(text)?.let { return it.groupValues[1] }
        val keys = keyword.findAll(text).toList()
        if (keys.isEmpty()) return null

        // Prefer direct keyword/code pairs in either order over looser proximity.
        var fallback: String? = null
        var distance = 25
        for (match in token.findAll(text)) {
            val code = match.value.replace("-", "")
            if (code.none { it.isDigit() } || year.matches(code) || service.matches(code)) continue
            val left = text.substring(maxOf(0, match.range.first - 32), match.range.first)
            val right = text.substring(match.range.last + 1, minOf(text.length, match.range.last + 33))
            if (numberPrefix.containsMatchIn(left) || unrelated.containsMatchIn(left) || unit.containsMatchIn(right) ||
                left.takeLast(2).matches(Regex("""\d[-/:.]""")) ||
                right.take(2).matches(Regex("""[-/:.]\d"""))) continue
            for (key in keys) {
                val gap = when {
                    key.range.last < match.range.first -> (key.range.last + 1) until match.range.first
                    key.range.first > match.range.last -> (match.range.last + 1) until key.range.first
                    else -> continue
                }
                val length = gap.last + 1 - gap.first
                if (length > 24) continue
                val middle = text.substring(gap)
                if (bridge.matches(middle)) return code
                if (length < distance && middle.none { it in "\n。!?！？" }) {
                    distance = length
                    fallback = code
                }
            }
        }
        return fallback
    }

    fun clipboardCode(text: String): String? {
        if (text.length > 8192) return null
        val raw = Normalizer.normalize(text, Normalizer.Form.NFKC).trim()
        if (token.matches(raw) && raw.any(Char::isDigit)) return raw.replace("-", "")
        return extract(raw)
    }

    fun notificationBody(big: CharSequence?, plain: CharSequence?): CharSequence? =
        big?.takeIf { it.isNotBlank() } ?: plain?.takeIf { it.isNotBlank() }
}
