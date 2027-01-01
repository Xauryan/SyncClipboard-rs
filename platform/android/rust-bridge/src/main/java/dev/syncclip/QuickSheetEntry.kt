package dev.syncclip

import android.app.Activity
import android.content.Context
import android.content.Intent

fun interface QuickSheetHost {
    fun activity(): Class<out Activity>
}

/** Bound by the host Application. The tile retains ownership of unlock and
 * startActivityAndCollapse, including the API 34 immutable PendingIntent. */
object QuickSheetEntry {
    @Volatile private var host: QuickSheetHost? = null
    fun register(value: QuickSheetHost) { host = value }
    fun bind(activity: Class<out Activity>) = register { activity }
    fun intent(context: Context): Intent? = host?.activity()?.let {
        Intent(context, it).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
    }
}
