package dev.syncclip

import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailabilityLight
import com.google.android.gms.tasks.Task
import com.google.android.gms.tasks.Tasks
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.installations.FirebaseInstallations
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit

internal data class Project(val server: String, val options: PushOptions)

internal fun syncSignal(data: Map<String, String>) =
    data.size == 2 && data["v"] == "1" && data["type"] == "sync"

// Deleting either remote credential can fail independently (revoked key,
// deleted project or offline Google services). Local retirement must finish.
internal inline fun retireProject(
    deleteToken: () -> Unit,
    deleteInstallation: () -> Unit,
    deleteApp: () -> Unit,
    clearPreferences: () -> Unit
) {
    try {
        runCatching(deleteToken)
        runCatching(deleteInstallation)
    } finally {
        runCatching(deleteApp)
        clearPreferences()
    }
}

internal inline fun reconcileProject(
    saved: Project?, next: Project?, retiring: Boolean, available: Boolean,
    retire: (Project) -> Unit, activate: (Project) -> Boolean
): Boolean {
    if (saved != null && (saved != next || retiring)) retire(saved)
    return available && next != null && activate(next)
}

private const val REGULAR = "仅前台或常规连接同步"
private fun <T> Task<T>.await(): T = Tasks.await(this, 8, TimeUnit.SECONDS)

/** Only public client configuration is persisted here. SDK token state belongs
 * to Firebase. All changes and token callbacks are serialized on one worker. */
object Fcm {
    private val worker = ThreadPoolExecutor(0, 1, 15, TimeUnit.SECONDS, LinkedBlockingQueue())
    @Volatile private var current: Project? = null

    private fun preferences(context: Context) = context.getSharedPreferences("push", Context.MODE_PRIVATE)
    private fun SharedPreferences.project(): Project? {
        fun read(key: String) = getString(key, null).orEmpty()
        val options = PushOptions(read("projectId"), read("applicationId"), read("apiKey"), read("gcmSenderId"))
        val server = read("server")
        return if (server.isNotBlank() && options.complete()) Project(server, options) else null
    }

    private fun SharedPreferences.replace(project: Project?) {
        val edit = edit().clear()
        if (project != null) {
            val options = project.options
            edit.putString("server", project.server)
                .putString("projectId", options.projectId)
                .putString("applicationId", options.applicationId)
                .putString("apiKey", options.apiKey)
                .putString("gcmSenderId", options.gcmSenderId)
        }
        check(edit.commit())
    }

    private fun supported(context: Context) = GoogleApiAvailabilityLight.getInstance()
        .isGooglePlayServicesAvailable(context) == ConnectionResult.SUCCESS

    private fun initialize(context: Context, project: Project) {
        val options = project.options
        val config = FirebaseOptions.Builder()
            .setProjectId(options.projectId)
            .setApplicationId(options.applicationId)
            .setApiKey(options.apiKey)
            .setGcmSenderId(options.gcmSenderId).build()
        val app = FirebaseApp.getApps(context).firstOrNull { it.name == FirebaseApp.DEFAULT_APP_NAME }
        if (app?.options == config) return
        app?.delete()
        FirebaseApp.initializeApp(context, config)
    }

    // Called in Application.onCreate, before a service can receive a token.
    // No JNI, credential access or token requests on this path.
    fun restore(context: Context) {
        val prefs = preferences(context)
        val project = prefs.project() ?: return
        if (!prefs.getBoolean("retiring", false) && supported(context)) {
            initialize(context, project)
            current = project
        }
    }

    private fun retire(context: Context, old: Project, prefs: SharedPreferences, available: Boolean) {
        current = null
        prefs.edit().putBoolean("retiring", true).commit()
        val ready = available && runCatching { initialize(context, old) }.isSuccess
        retireProject(
            deleteToken = { if (ready) FirebaseMessaging.getInstance().deleteToken().await() },
            deleteInstallation = { if (ready) FirebaseInstallations.getInstance().delete().await() },
            deleteApp = { FirebaseApp.getInstance().delete() },
            clearPreferences = { prefs.replace(null) }
        )
    }

    fun configure(context: Context, server: String, options: PushOptions?, report: (String) -> Unit) {
        worker.execute {
            val status = runCatching {
                val prefs = preferences(context)
                val old = prefs.project()
                val next = options?.takeIf { it.complete() }?.let { Project(server, it) }
                if (old == null && next == null) return@runCatching REGULAR
                val available = runCatching { supported(context) }.getOrDefault(false)
                if (!available) current = null
                val registered = reconcileProject(
                    old, next, prefs.getBoolean("retiring", false), available,
                    retire = { previous ->
                        if (previous.server == server) runCatching {
                            withEngine(context, server) { Native.unregisterPushToken() }
                        }
                        retire(context, previous, prefs, available)
                    },
                    activate = { project ->
                        if (current != project) {
                            prefs.replace(project)
                            initialize(context, project)
                            current = project
                        }
                        register(context, project, null)
                    }
                )
                if (registered) "已启用无正文推送唤醒" else REGULAR
            }.getOrElse { REGULAR }
            report(status)
        }
    }

    private fun withEngine(context: Context, server: String, submit: () -> Boolean): Boolean {
        val owner = Engine.acquire(context) ?: return false
        return owner.use { Engine.serverId() == server && submit() }
    }

    private fun register(context: Context, project: Project, callback: String?): Boolean {
        // A delayed callback from the old project must never reach a new server.
        val token = FirebaseMessaging.getInstance().token.await()
        if (callback != null && token != callback) return false
        val fid = FirebaseInstallations.getInstance().id.await()
        return withEngine(context, project.server) { Native.registerPushToken(token, fid) }
    }

    fun token(context: Context, token: String) {
        val project = current ?: return
        worker.execute {
            if (project == current) runCatching { register(context, project, token) }
        }
    }

    fun receive(context: Context, data: Map<String, String>, from: String?) {
        val project = current ?: return
        if (!syncSignal(data) || from != project.options.gcmSenderId) return
        // FirebaseMessagingService already runs this callback on its worker.
        // Finish within the wake window. Never launch a service or read a clip.
        Engine.syncOnce(context, 8_000)
    }
}

class ClipMessagingService : FirebaseMessagingService() {
    // The SDK otherwise auto-displays notification messages before it
    // invokes onMessageReceived. This client accepts data-only wakeups.
    override fun handleIntent(intent: Intent) {
        runCatching {
            if (intent.extras?.keySet()?.none { it.startsWith("gcm.n.") || it.startsWith("gcm.notification.") } != false)
                super.handleIntent(intent)
        }
    }

    override fun onNewToken(token: String) {
        runCatching { Fcm.token(applicationContext, token) }
    }

    override fun onMessageReceived(message: RemoteMessage) {
        runCatching {
            if (message.notification == null) Fcm.receive(applicationContext, message.data, message.from)
        }
    }
}
