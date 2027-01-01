package dev.syncclip

import android.app.Application

class ClipApplication : Application(), PushProvider {
    override fun onCreate() {
        super.onCreate()
        QuickSheetEntry.register { QuickSheetActivity::class.java }
        SystemIntegration.install(this)
        // A missing or disabled services package must not affect quick entry.
        runCatching { Fcm.restore(this) }
    }

    override fun configurePush(server: String, options: PushOptions?, report: (String) -> Unit) {
        // Keep the messaging module's human-readable status out of the bilingual UI.
        runCatching {
            Fcm.configure(this, server, options) { status ->
                report(if (status.contains("已启用")) "ready" else "regular")
            }
        }.onFailure { report("regular") }
    }
}
