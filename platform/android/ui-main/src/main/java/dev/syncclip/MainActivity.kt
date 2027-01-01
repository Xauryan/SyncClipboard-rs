package dev.syncclip

import android.content.Context
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import kotlinx.coroutines.*
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*

// Includes engine transitions. A suspend point while retiring push must not
// let a later acquisition, teardown or history action overtake the switch.
internal class UiActions(private val dispatch: (String) -> Unit) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO.limitedParallelism(1))
    private val mutex = Mutex()
    fun enqueue(operation: suspend () -> Unit) = scope.launch { mutex.withLock { operation() } }
    fun post(json: String) = enqueue { dispatch(json) }
}
internal val actions = UiActions { Native.uiSendAction(it) }

internal fun control(name: String, payload: Any? = null): JSONObject? {
    val request = if (payload == null) JSONObject.quote(name) else JSONObject().put(name, payload).toString()
    return Native.control(request)?.let(::JSONObject)
}

internal enum class Page(val title: Int) {
    History(S.clipboard), Devices(S.profiles), Settings(S.settings),
    Vault(S.vault), Policy(S.policy), Appearance(S.appearance), Diagnostics(S.diagnostics)
}

internal class Panel(val activity: MainActivity, val scope: CoroutineScope) {
    val snackbar = SnackbarHostState()
    val theme = ThemeStore(activity)
    var page by mutableStateOf(Page.History)
    var state by mutableStateOf(JSONObject())
    var caps by mutableStateOf<JSONObject?>(null)
    var pending by mutableStateOf(emptyList<String>())
    var push by mutableStateOf(false)
    var busy by mutableStateOf(false)
    var refresh by mutableIntStateOf(0)
    var mirror by mutableStateOf(Mirror())
    var profiles by mutableStateOf(emptyList<ProfileStore.Profile>())
    var current by mutableStateOf<ProfileStore.Profile?>(null)
    var capability by mutableStateOf(SyncCapabilitySnapshot())
    var feature by mutableStateOf(FeaturePrefs())
    var policy by mutableStateOf(MobilePolicy())
    var session by mutableIntStateOf(0)
    var previous by mutableStateOf<String?>(null)
    var switching by mutableStateOf<String?>(null)
    val vault get() = state.optJSONObject("vault") ?: JSONObject()
    val encrypted get() = state.optBoolean("encrypted") || vault.optBoolean("exists")
    val admin get() = vault.optBoolean("admin")
    val paused get() = state.optLong("pause_until_ms") > System.currentTimeMillis()
    val reason get() = if (state.isNull("pause_reason")) "" else state.getString("pause_reason")
    val endpoint get() = state.optString("endpoint")
    val backend get() = when {
        !capability.running || !capability.canReadText -> activity.getString(S.manual)
        capability.backendName.contains("root", true) -> "Root"
        capability.backendName.contains("shizuku", true) -> "Shizuku"
        else -> activity.getString(S.manual)
    }

    fun notify(id: Int, vararg args: Any) {
        val message = activity.getString(id, *args)
        scope.launch { snackbar.showSnackbar(message, withDismissAction = true, duration = SnackbarDuration.Custom(4000)) }
    }

    fun <T : Any> run(failure: Int = S.failed, work: () -> T?, done: (T) -> Unit = {}): Job? {
        if (busy || switching != null) return null
        busy = true
        return scope.launch {
            try {
                val result = withContext(Dispatchers.IO) { work() }
                if (result == null || result == false) notify(failure) else done(result)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                notify(failure)
            } finally {
                busy = false
                refresh++
            }
        }
    }

    fun savePolicy(next: MobilePolicy) {
        run(work = { Engine.updateMobilePolicy(activity, next) }) {
            policy = next
            SystemControl.get()?.refreshConfig(activity)
        }
    }
}

// Carry the service across an unpaired or locked switch target, but a manual
// lock explicitly stops background sync and must discard any pending restart.
internal fun restoreAfterStop(lock: Boolean, pending: Boolean, running: () -> Boolean): Boolean =
    !lock && (pending || running())

internal typealias OpenProfile = (Context) -> EngineLifecycle.Lease?

class MainActivity : ComponentActivity() {
    private var panelVisible by mutableStateOf(false)
    private var paired by mutableStateOf(false)
    private var ready by mutableStateOf(false)
    @Volatile private var lease: EngineLifecycle.Lease? = null
    private var restoreService = false
    private val panel by lazy { Panel(this, CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)) }

    override fun attachBaseContext(base: Context) = super.attachBaseContext(base.localized())
    override fun onStart() {
        super.onStart()
        panelVisible = true
        if (ready && paired && lease?.isActive() != true) transition()
    }
    override fun onResume() {
        super.onResume()
        panel.refresh++
    }
    override fun onStop() {
        panelVisible = false
        if (paired) actions.post("\"WindowHidden\"")
        super.onStop()
    }
    override fun onDestroy() {
        panel.scope.cancel()
        actions.enqueue { lease?.close(); lease = null }
        super.onDestroy()
    }

    private suspend fun retirePush() {
        val host = application as? PushProvider ?: return
        val completed = CompletableDeferred<Unit>()
        host.configurePush(Engine.serverId().orEmpty(), null) { completed.complete(Unit) }
        withTimeout(60_000) { completed.await() }
    }

    internal fun switchTo(target: ProfileStore.Profile, added: Boolean = false) {
        if (!ready || (panel.busy && !added) || target.id == panel.current?.id) return
        panel.previous = if (added) panel.current?.id else null
        panel.switching = target.displayName(this)
        transition(target = target)
    }

    private fun transition(target: ProfileStore.Profile? = null, lock: Boolean = false, open: OpenProfile? = null) {
        ready = false
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        val app = applicationContext
        val wasLocked = panel.encrypted
        actions.enqueue {
            val store = ProfileStore(app)
            val system = SystemControl.get()
            var failure: Int? = null
            try {
                if (open == null) ExportProvider.cleanup(app)
                if (target != null || lock) {
                    Native.uiSendAction("\"WindowHidden\"")
                    restoreService = restoreAfterStop(lock, restoreService) { system?.snapshot(app)?.running == true }
                    system?.stopBackgroundSync(app)
                }
                when {
                    target != null -> {
                        retirePush()
                        lease = Engine.switchProfile(app, target.id)
                        DiagLog.record(DiagLog.Module.PROFILE, DiagLog.Level.INFO, DiagLog.Event.SWITCHED)
                    }
                    lock -> {
                        if (Engine.lock()) {
                            lease = null
                            if (!ExportProvider.purgeAll(app)) failure = S.lock_error
                        } else failure = S.lock_error
                    }
                    open != null -> {
                        lease = open(app)
                        if (lease == null) failure = if (wasLocked) S.unlock_error else S.pair_error
                    }
                    lease?.isActive() != true -> lease = Engine.acquire(app)
                }
            } catch (_: Exception) {
                failure = when {
                    target != null -> S.switch_error
                    lock -> S.lock_error
                    else -> S.storage_error
                }
                if (lease?.isActive() != true) lease = runCatching { Engine.acquire(app) }.getOrNull()
            }
            val state = runCatching { Native.status()?.let(::JSONObject) }.getOrNull()
            val connected = lease?.isActive() == true && state?.optBoolean("running") == true
            val current = runCatching { store.active() }.getOrNull()
            val profiles = runCatching { store.list() }.getOrDefault(emptyList())
            if (state == null || current == null) failure = S.storage_error
            val feature = FeaturePrefs.load(app)
            val policy = MobilePolicy.load(app)
            if (connected && restoreService && system != null) {
                restoreService = false
                runCatching { system.startBackgroundSync(app, feature.allowRoot) }.onFailure { failure = S.service_error }
            }
            withContext(Dispatchers.Main) {
                if (isDestroyed) return@withContext
                panel.apply {
                    this.state = state ?: JSONObject()
                    this.current = current
                    this.profiles = profiles
                    this.feature = feature
                    this.policy = policy
                    switching = null
                    if (connected) previous = null
                    mirror = Mirror()
                    caps = null
                    pending = emptyList()
                    push = false
                    page = Page.History
                    session++
                    refresh++
                }
                paired = connected
                ready = true
                failure?.let { panel.notify(it) }
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        prepareWindow()
        super.onCreate(savedInstanceState)
        transition()
        setContent {
            val p = panel
            val sensitive = !ready || !paired || p.encrypted || p.page == Page.Devices
            SideEffect {
                if (sensitive) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
            AppTheme(p.theme) {
                if (panelVisible && ready && paired) Observe(p)
                key(p.session) { Screen(p) }
            }
        }
    }

    @Composable private fun Screen(p: Panel) {
        val tabs = Page.entries.take(3)
        val primary = p.page in tabs
        val scroll = key(p.page) { MiuixScrollBehavior() }
        val session = lease
        val scope = rememberCoroutineScope()
        val media = remember(session) {
            ItemActions(this, scope, p.encrypted, { session?.isActive() == true && !isDestroyed },
                { p.notify(it) }, copied = { p.notify(S.copied) })
        }
        LaunchedEffect(p.mirror, p.mirror.cacheEpoch, media) { media.transfers.downloaded.clear() }
        val history = p.page == Page.History && paired && ready
        BackHandler(!ready || (paired && p.page != Page.History)) {
            if (ready) p.page = if (primary) Page.History else Page.Settings
        }
        Scaffold(Modifier.nestedScroll(scroll.nestedScrollConnection),
            topBar = {
                if (ready && paired) {
                    if (primary) TopAppBar(s(p.page.title), scrollBehavior = scroll)
                    else SmallTopAppBar(s(p.page.title), navigationIcon = {
                        Tool(MiuixIcons.Back, S.back) { onBackPressedDispatcher.onBackPressed() }
                    })
                }
            },
            bottomBar = {
                if (ready && paired && primary) NavigationBar {
                    tabs.forEach { tab ->
                        val icon = when (tab) {
                            Page.History -> MiuixIcons.Notes
                            Page.Devices -> MiuixIcons.Phone
                            else -> MiuixIcons.Settings
                        }
                        NavigationBarItem(p.page == tab, { p.page = tab }, icon, s(tab.title),
                            badge = if (tab != Page.Devices || p.pending.isEmpty()) null else {
                                { Box(Modifier.size(8.dp).background(Color(0xffdf4545), CircleShape)) }
                            })
                    }
                }
            },
            floatingToolbar = { if (history && p.mirror.checked.isNotEmpty()) BatchBar(p) },
            snackbarHost = { SnackbarHost(p.snackbar, Modifier.imePadding()) }
        ) { padding ->
            Column(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).padding(horizontal = 16.dp)) {
                if (p.busy || !ready) LinearProgressIndicator(Modifier.fillMaxWidth())
                if (!ready) {
                    p.switching?.let { Text(s(S.switching, it), Modifier.padding(24.dp)) }
                } else if (!paired) Pairing(p, panelVisible) { transition(open = it) }
                else when (p.page) {
                    Page.History -> History(p, media)
                    Page.Devices -> Devices(p)
                    Page.Settings -> Settings(p)
                    Page.Vault -> VaultSettings(p) { transition(lock = true) }
                    Page.Policy -> Policy(p)
                    Page.Appearance -> Appearance(p.theme)
                    Page.Diagnostics -> Diagnostics(p)
                }
            }
            if (ready && paired && !p.paused) ItemOverlays(media)
        }
    }

    @Composable private fun Observe(p: Panel) {
        val mirror = p.mirror
        val owner = lease ?: return
        val system = SystemControl.get()
        DisposableEffect(system) {
            val unsubscribe = system?.observeSnapshot { next -> runOnUiThread { p.capability = next } }
            onDispose { unsubscribe?.invoke() }
        }
        LaunchedEffect(mirror) { mirror.observeMetadata(Native::quickSnapshot) }
        LaunchedEffect(mirror) {
            actions.post("\"WindowShown\"").join()
            mirror.search()
            mirror.filter()
            while (isActive && owner.isActive()) {
                val json = withContext(Dispatchers.IO) { Native.uiPollPatch(30_000) }
                if (json == null) { delay(150); continue }
                if (json == "\"ShouldExit\"") break
                mirror.apply(JSONObject(json))
            }
        }
        LaunchedEffect(p.refresh, owner) {
            system?.let { p.capability = it.snapshot(this@MainActivity) }
            while (isActive && owner.isActive()) {
                withContext(Dispatchers.IO) { Native.status()?.let(::JSONObject) }?.let { p.state = it }
                if (p.admin && !p.paused) {
                    val list = withContext(Dispatchers.IO) { control("VaultInfo") }
                        ?.optJSONObject("Vault")?.optJSONArray("pending_devices")
                    p.pending = if (list == null) emptyList()
                        else List(list.length()) { list.getJSONObject(it).getString("device_id") }
                } else p.pending = emptyList()
                delay(5000)
            }
        }
        LaunchedEffect(mirror.online, p.paused, p.endpoint, owner) {
            if (p.paused) return@LaunchedEffect
            val (caps, server) = withContext(Dispatchers.IO) {
                control("Capabilities")?.optJSONObject("Capabilities") to Engine.serverId()
            }
            if (caps == null || server == null || !owner.isActive() || !ready) return@LaunchedEffect
            p.caps = caps
            val options = caps.optJSONObject("fcm")?.let {
                PushOptions(it.optString("project_id"), it.optString("application_id"),
                    it.optString("api_key"), it.optString("gcm_sender_id"))
            }
            (application as? PushProvider)?.configurePush(server, options) { mode ->
                runOnUiThread {
                    if (!isDestroyed && owner.isActive()) p.push = options != null && mode == "ready"
                }
            }
        }
    }
}
