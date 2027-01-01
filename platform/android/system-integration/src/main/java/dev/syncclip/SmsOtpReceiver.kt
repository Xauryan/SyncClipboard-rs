package dev.syncclip

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.provider.Telephony
import android.os.Handler
import android.os.Looper
import java.util.concurrent.atomic.AtomicBoolean

class SmsOtpReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Telephony.Sms.Intents.SMS_RECEIVED_ACTION || !allowed(context)) return
        try {
            val body = Telephony.Sms.Intents.getMessagesFromIntent(intent)
                .joinToString("") { it.messageBody.orEmpty() }
            val code = OtpExtractor.extract(body) ?: return
            val result = goAsync()
            // A slow server ACK must not hold a broadcast past its delivery window.
            val done = AtomicBoolean()
            val handler = Handler(Looper.getMainLooper())
            val finish = Runnable { if (done.compareAndSet(false, true)) result.finish() }
            handler.postDelayed(finish, 8000)
            OtpSync.receive(context.applicationContext, code) {
                handler.removeCallbacks(finish)
                finish.run()
            }
        } catch (_: Exception) {
            DiagLog.record(DiagLog.Module.OTP, DiagLog.Level.WARN, DiagLog.Event.INVALID_CONTENT)
        }
    }

    companion object {
        fun allowed(context: Context): Boolean {
            val prefs = FeaturePrefs.load(context)
            return prefs.otpEnabled && prefs.otpSmsFallback &&
                context.checkSelfPermission(Manifest.permission.RECEIVE_SMS) == PackageManager.PERMISSION_GRANTED
        }
    }
}
