package dev.syncclip

import android.app.Notification
import android.content.Context
import android.os.Process
import android.os.SystemClock
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

class OtpNotificationListenerService : NotificationListenerService() {
    override fun onListenerConnected() {
        super.onListenerConnected()
        SystemIntegration.snapshot(this)
    }

    override fun onListenerDisconnected() {
        SystemIntegration.snapshot(this)
        super.onListenerDisconnected()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        if (sbn.user != Process.myUserHandle() || sbn.packageName == packageName ||
            !FeaturePrefs.load(this).otpEnabled) return
        try {
            val notification = sbn.notification
            val flags = notification.flags
            if (flags and (Notification.FLAG_ONGOING_EVENT or Notification.FLAG_GROUP_SUMMARY) != 0) return
            val extras = notification.extras
            val body = OtpExtractor.notificationBody(extras.getCharSequence(Notification.EXTRA_BIG_TEXT),
                extras.getCharSequence(Notification.EXTRA_TEXT))
                ?: extras.getCharSequenceArray(Notification.EXTRA_TEXT_LINES)?.lastOrNull()
            val text = listOfNotNull(extras.getCharSequence(Notification.EXTRA_TITLE), body).joinToString(" ")
            OtpExtractor.extract(text)?.let { OtpSync.receive(applicationContext, it) }
        } catch (_: Exception) {
            DiagLog.record(DiagLog.Module.OTP, DiagLog.Level.WARN, DiagLog.Event.INVALID_CONTENT)
        }
    }
}

/** Kotlin-side gate for work which outlives a callback or an engine owner. */
internal object OtpDelivery {
    enum class Decision { DROP, CONNECT_ONCE, SUBMIT }

    // Every JNI reference, including status(), stays behind the persisted policy check.
    fun withEngine(allowed: Boolean, running: () -> Boolean, use: (cold: Boolean) -> Boolean): Boolean {
        if (!allowed) return false
        return use(!running())
    }

    fun decide(active: Boolean, paused: Boolean, online: Boolean, cold: Boolean, available: Boolean): Decision =
        when {
            !active || paused || !available -> Decision.DROP
            online -> Decision.SUBMIT
            cold -> Decision.CONNECT_ONCE
            else -> Decision.DROP
        }

    fun canPurge(expectedHome: String, expectedServer: String, home: String, server: String?,
                 encrypted: Boolean, active: Boolean) =
        active && !encrypted && expectedHome == home && expectedServer == server
}

internal object OtpSync {
    private val worker = Executors.newSingleThreadScheduledExecutor()
    private val deduper = OtpDeduper()

    /** Ordinary clipboard text retains the clipboard submission contract. */
    fun clipboard(text: String, enabled: Boolean, submit: (String) -> Boolean = { Native.submitText(it) }): Boolean {
        val code = if (enabled) OtpExtractor.clipboardCode(text) else null
        if (code == null) return submit(text)
        val ticket = deduper.reserve(code, OtpDeduper.Source.CLIPBOARD) ?: return true
        var sent = false
        try {
            sent = submit(text)
            return sent
        } finally { deduper.finish(ticket, sent) }
    }

    fun receive(context: Context, code: String, finish: () -> Unit = {}) {
        val received = SystemClock.elapsedRealtime()
        worker.execute {
            try {
                if (SystemClock.elapsedRealtime() - received > 8000) return@execute
                val prefs = FeaturePrefs.load(context)
                if (!prefs.otpEnabled) return@execute
                val ticket = deduper.reserve(code, OtpDeduper.Source.AUTOMATIC) ?: return@execute
                var sent = false
                var copied = false
                try {
                    if (prefs.otpCopyLocal) {
                        try {
                            StandardBackend(context).write(code, sensitive = true)
                            copied = true
                        } catch (_: Exception) { Capabilities.error(ClipError.WRITE_FAILED) }
                    }
                    withConnection(context) { lease, state ->
                        val before = if (prefs.otpAutoPurgeSecs > 0 && !state.getBoolean("encrypted"))
                            Native.quickSnapshot(32) else null
                        sent = lease.isActive() && FeaturePrefs.load(context).otpEnabled && Native.submitOtp(code)
                        if (sent) deduper.finish(ticket, true)
                        if (sent && before != null && !before.getBoolean("encrypted") && lease.isActive()) {
                            schedulePurge(context, lease, code, before, prefs.otpAutoPurgeSecs)
                        }
                        if (!sent) failed()
                    }
                } finally {
                    if (!sent) deduper.finish(ticket, false, copied)
                }
            } catch (_: Exception) {
                failed()
            } finally { finish() }
        }
    }

    private fun withConnection(context: Context, block: (EngineLifecycle.Lease, JSONObject) -> Unit) {
        val ready = OtpDelivery.withEngine(MobilePolicy.canSyncOnce(context),
            { Native.status()?.let(::JSONObject)?.optBoolean("running") == true }) { cold ->
            Engine.acquire(context)?.use { lease ->
                val state = connected(context, lease, cold) ?: return@use false
                block(lease, state)
                true
            } ?: false
        }
        if (!ready) DiagLog.record(DiagLog.Module.OTP, DiagLog.Level.INFO, DiagLog.Event.SKIPPED)
    }

    // A cold notification can be the first owner. Give its new connection one
    // bounded handshake. An existing offline session must never queue an OTP.
    private fun connected(context: Context, lease: EngineLifecycle.Lease, cold: Boolean): JSONObject? {
        val state = Native.status()?.let(::JSONObject) ?: return null
        val decision = OtpDelivery.decide(lease.isActive(), !state.isNull("pause_reason"),
            state.optBoolean("online"), cold, EnvState.current(context).netAvailable)
        return when (decision) {
            OtpDelivery.Decision.DROP -> null
            OtpDelivery.Decision.SUBMIT -> state
            OtpDelivery.Decision.CONNECT_ONCE -> {
                if (!Native.syncOnce(3000) || !lease.isActive()) return null
                Native.status()?.let(::JSONObject)?.takeIf { it.optBoolean("online") && it.isNull("pause_reason") }
            }
        }
    }

    private fun failed() = DiagLog.record(DiagLog.Module.OTP, DiagLog.Level.WARN, DiagLog.Event.FAILED)

    // submitOtp returns an ACK, not an id. Replay may arrive just after the ACK.
    // Bind only a fresh, exact text match and retain no plaintext in the timer.
    private fun schedulePurge(
        context: Context, lease: EngineLifecycle.Lease, code: String, before: JSONObject, seconds: Int
    ) {
        val previous = before.getJSONArray("RecentItems")
        val server = Engine.serverId() ?: return
        var revision = before.getLong("revision")
        repeat(3) {
            if (!lease.isActive()) return
            val page = Native.quickSnapshot(32) ?: return
            if (page.getBoolean("encrypted")) return
            val items = page.getJSONArray("RecentItems")
            for (i in 0 until items.length()) {
                val row = items.getJSONObject(i)
                if (row.getString("kind") != "text" || row.optString("preview") != code ||
                    row.optBoolean("pinned")) continue
                val id = row.getString("item_id")
                val rev = row.getLong("record_rev")
                if ((0 until previous.length()).any { previous.getJSONObject(it).getString("item_id") == id &&
                        previous.getJSONObject(it).getLong("record_rev") == rev }) continue
                if (Native.readItemText(id) != code || !lease.isActive()) continue
                val home = lease.home
                worker.schedule({ purge(context, home, server, id, rev) }, seconds.toLong(), TimeUnit.SECONDS)
                return
            }
            if (it < 2) {
                revision = maxOf(revision, page.getLong("revision"))
                Native.waitRevision(revision, 800)
            }
        }
        failed()
    }

    private fun purge(context: Context, home: String, server: String, id: String, rev: Long) {
        try {
            if (ProfileStore(context).active().home.absolutePath != home) return
            withConnection(context) { lease, state ->
                if (!OtpDelivery.canPurge(home, server, lease.home, Engine.serverId(),
                        state.getBoolean("encrypted"), lease.isActive())) return@withConnection
                val ids = JSONArray().put(JSONArray(id.chunked(2).map { it.toInt(16) }))
                val patch = JSONObject().put("item_ids", ids).put("record_revs", JSONArray().put(rev))
                    .put("patch", JSONObject().put("deleted", true))
                if (!lease.isActive()) return@withConnection
                val result = Native.control(JSONObject().put("BatchPatch", patch).toString())
                if (result == null || JSONObject(result).optInt("BatchUpdated") != 1) return@withConnection failed()
                // Non-admins may move to trash but lack permission to purge.
                if (lease.isActive() && Native.control(JSONObject().put("PurgeItems", ids).toString()) == null) failed()
            }
        } catch (_: Exception) { failed() }
    }
}
