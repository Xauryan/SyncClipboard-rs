package dev.syncclip

import android.content.Context
import org.json.JSONObject

/** Feature toggles shared between :ui-main, :system-integration and :quick-entry.
 * Kept separate from MobilePolicy (which maps 1:1 to Rust Gate/MediaPolicy JSON). */
data class FeaturePrefs(
    val allowRoot: Boolean = false,
    val backgroundImages: Boolean = true,
    val backgroundFiles: Boolean = false,
    val backgroundFileMaxBytes: Long = 16L * 1024 * 1024,
    val screenshotUpload: Boolean = false,
    val otpEnabled: Boolean = false,
    val otpSmsFallback: Boolean = false,
    val otpCopyLocal: Boolean = false,
    val otpAutoPurgeSecs: Int = 0,
    val autoSaveMedia: Boolean = false,
) {
    init {
        require(backgroundFileMaxBytes >= 0 && otpAutoPurgeSecs >= 0)
    }

    fun toJson(): JSONObject = JSONObject()
        .put("allow_root", allowRoot)
        .put("background_images", backgroundImages)
        .put("background_files", backgroundFiles)
        .put("background_file_max_bytes", backgroundFileMaxBytes)
        .put("screenshot_upload", screenshotUpload)
        .put("otp_enabled", otpEnabled)
        .put("otp_sms_fallback", otpSmsFallback)
        .put("otp_copy_local", otpCopyLocal)
        .put("otp_auto_purge_secs", otpAutoPurgeSecs)
        .put("auto_save_media", autoSaveMedia)

    fun save(context: Context): Boolean =
        prefs(context).edit().putString("features", toJson().toString()).commit()

    companion object {
        private fun prefs(context: Context) =
            context.getSharedPreferences("android-features", Context.MODE_PRIVATE)

        fun load(context: Context): FeaturePrefs =
            prefs(context).getString("features", null)?.let { fromJson(JSONObject(it)) } ?: FeaturePrefs()

        fun fromJson(json: JSONObject): FeaturePrefs {
            val d = FeaturePrefs()
            return FeaturePrefs(
                allowRoot = json.optBoolean("allow_root", d.allowRoot),
                backgroundImages = json.optBoolean("background_images", d.backgroundImages),
                backgroundFiles = json.optBoolean("background_files", d.backgroundFiles),
                backgroundFileMaxBytes = json.optLong("background_file_max_bytes", d.backgroundFileMaxBytes),
                screenshotUpload = json.optBoolean("screenshot_upload", d.screenshotUpload),
                otpEnabled = json.optBoolean("otp_enabled", d.otpEnabled),
                otpSmsFallback = json.optBoolean("otp_sms_fallback", d.otpSmsFallback),
                otpCopyLocal = json.optBoolean("otp_copy_local", d.otpCopyLocal),
                otpAutoPurgeSecs = json.optInt("otp_auto_purge_secs", d.otpAutoPurgeSecs),
                autoSaveMedia = json.optBoolean("auto_save_media", d.autoSaveMedia),
            )
        }
    }
}

enum class PhotoAccess { FULL, PARTIAL, DENIED, ROOT_DIRECT }

data class SyncCapabilitySnapshot(
    val running: Boolean = false,
    val backendName: String = "未启动",
    val summary: String = "后台监听未启动",
    val canReadText: Boolean = false,
    val canReadImages: Boolean = false,
    val canWriteClipboard: Boolean = false,
    val screenshotActive: Boolean = false,
    val screenshotSource: String = "未开启",
    val otpListenerEnabled: Boolean = false,
    val smsFallbackEnabled: Boolean = false,
    val lastErrorCode: String? = null,
)

data class SelfTestResult(
    val ok: Boolean,
    val backendName: String,
    val writeOk: Boolean,
    val readBackOk: Boolean,
    val detail: String,
)

/** Cross-module bridge implemented by :system-integration and consumed by :ui-main. */
interface SystemActions {
    fun snapshot(context: Context): SyncCapabilitySnapshot
    fun observeSnapshot(listener: (SyncCapabilitySnapshot) -> Unit): () -> Unit
    fun startBackgroundSync(context: Context, allowRoot: Boolean)
    fun stopBackgroundSync(context: Context)
    fun refreshConfig(context: Context)
    fun runClipboardSelfTest(context: Context): SelfTestResult
    fun photoAccess(context: Context): PhotoAccess
    fun isNotificationListenerEnabled(context: Context): Boolean
    fun openNotificationListenerSettings(context: Context)
    fun grantNotificationListenerViaRoot(context: Context): Boolean
    fun setSmsReceiverEnabled(context: Context, enabled: Boolean): Boolean
    fun requestShizukuPermission(): Boolean
}

object SystemControl {
    @Volatile private var impl: SystemActions? = null

    fun register(actions: SystemActions) {
        impl = actions
    }

    fun get(): SystemActions? = impl
}
