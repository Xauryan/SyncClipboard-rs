package dev.syncclip

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.PowerManager
import org.json.JSONObject
import java.io.File

data class EnvState(
    val netAvailable: Boolean, val metered: Boolean, val screenOn: Boolean, val batterySaver: Boolean
) {
    companion object {
        fun current(context: Context): EnvState {
            val net = context.getSystemService(ConnectivityManager::class.java)
            val power = context.getSystemService(PowerManager::class.java)
            val active = net.activeNetwork
            val caps = net.getNetworkCapabilities(active)
            return EnvState(active != null, caps?.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) != true,
                power.isInteractive, power.isPowerSaveMode)
        }
    }
}

/** Shared by the cold FCM path and the running engine. No native library
 * loading or device credentials are required to evaluate a wake-up. */
data class MobilePolicy(
    val screenOffDisconnectSecs: Long = 30,
    val pauseOnBatterySaver: Boolean = true,
    val pauseOnMetered: Boolean = false,
    val autoDownloadMaxBytes: Long = 5L * 1024 * 1024,
    val autoDownloadOnMetered: Boolean = false,
    val e2eeAutoWriteImages: Boolean = false,
    val casMaxBytes: Long = 256L * 1024 * 1024
) {
    init { require(screenOffDisconnectSecs >= 0 && autoDownloadMaxBytes >= 0 && casMaxBytes >= 0) }

    fun allowsSyncOnce(env: EnvState, pauseUntilMs: Long, nowMs: Long = System.currentTimeMillis()): Boolean =
        env.netAvailable && pauseUntilMs <= nowMs &&
            !(pauseOnBatterySaver && env.batterySaver) && !(pauseOnMetered && env.metered)

    fun toJson(): JSONObject = JSONObject()
        .put("screen_off_disconnect_secs", screenOffDisconnectSecs)
        .put("pause_on_battery_saver", pauseOnBatterySaver)
        .put("pause_on_metered", pauseOnMetered)
        .put("auto_download_max_bytes", autoDownloadMaxBytes)
        .put("auto_download_on_metered", autoDownloadOnMetered)
        .put("e2ee_auto_write_images", e2eeAutoWriteImages)
        .put("cas_max_bytes", casMaxBytes)

    fun save(context: Context): Boolean =
        prefs(context).edit().putString("policy", toJson().toString()).commit()

    companion object {
        private fun prefs(context: Context) = context.getSharedPreferences("mobile-policy", Context.MODE_PRIVATE)
        fun load(context: Context): MobilePolicy =
            prefs(context).getString("policy", null)?.let { fromJson(JSONObject(it)) } ?: MobilePolicy()

        fun fromJson(json: JSONObject): MobilePolicy {
            val d = MobilePolicy()
            return MobilePolicy(
                json.optLong("screen_off_disconnect_secs", d.screenOffDisconnectSecs),
                json.optBoolean("pause_on_battery_saver", d.pauseOnBatterySaver),
                json.optBoolean("pause_on_metered", d.pauseOnMetered),
                json.optLong("auto_download_max_bytes", d.autoDownloadMaxBytes),
                json.optBoolean("auto_download_on_metered", d.autoDownloadOnMetered),
                json.optBoolean("e2ee_auto_write_images", d.e2eeAutoWriteImages),
                json.optLong("cas_max_bytes", d.casMaxBytes)
            )
        }

        fun pauseUntilMs(home: File): Long {
            val file = File(home, "pause")
            return if (file.exists()) file.readText().trim().toLong() else 0
        }

        internal fun canSyncOnce(home: File, allowed: (Long) -> Boolean): Boolean {
            if (File(home, "locked").exists()) return false
            if (!File(home, "device").isFile && !File(home, "vault").isFile) return false
            return allowed(pauseUntilMs(home))
        }

        fun canSyncOnce(context: Context): Boolean = runCatching {
            canSyncOnce(ProfileStore(context).active().home) { until ->
                load(context).allowsSyncOnce(EnvState.current(context), until)
            }
        }.getOrDefault(false)
    }
}
