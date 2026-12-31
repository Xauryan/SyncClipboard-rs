package dev.syncclip

import android.app.Application

class ClipApplication : Application(), PushProvider {
    override fun onCreate() {
        super.onCreate()
        // A missing or disabled services package must not affect quick entry.
        runCatching { Fcm.restore(this) }
    }

    override fun configurePush(server: String, options: PushOptions?, report: (String) -> Unit) {
        runCatching { Fcm.configure(this, server, options, report) }
            .onFailure { report("仅前台或常规连接同步") }
    }
}
