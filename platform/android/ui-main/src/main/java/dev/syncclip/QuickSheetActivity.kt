package dev.syncclip

import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.HapticFeedbackConstants
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.first
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.theme.MiuixTheme

// Lease, revision waiter and transfers are siblings. A blocking JNI wait
// must not hold up lease release when the sheet leaves the foreground.
internal class QuickSheetSession(dispatcher: CoroutineDispatcher = Dispatchers.Main.immediate) {
    val scope = CoroutineScope(SupervisorJob() + dispatcher)
    var choosingDocument by mutableStateOf(false)

    fun stop(): Boolean {
        if (choosingDocument) return false
        close()
        return true
    }

    fun close() = scope.cancel()

    suspend fun holdLease(acquire: () -> EngineLifecycle.Lease?, ready: suspend (EngineLifecycle.Lease?) -> Unit) {
        var owner: EngineLifecycle.Lease? = null
        try {
            // Assign before dispatching back so cancellation cannot lose an acquired lease.
            withContext(Dispatchers.IO) { owner = acquire() }
            ready(owner)
            if (owner != null) awaitCancellation()
        } finally {
            withContext(NonCancellable + Dispatchers.IO) { owner?.close() }
        }
    }
}

class QuickSheetActivity : ComponentActivity() {
    private val session = QuickSheetSession()

    override fun attachBaseContext(base: Context) = super.attachBaseContext(base.localized())

    @Suppress("DEPRECATION")
    private fun disableTransitions() {
        if (Build.VERSION.SDK_INT >= 34) {
            overrideActivityTransition(OVERRIDE_TRANSITION_OPEN, 0, 0)
            overrideActivityTransition(OVERRIDE_TRANSITION_CLOSE, 0, 0)
        } else overridePendingTransition(0, 0)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        prepareWindow(transparent = true)
        disableTransitions()
        setContent { AppTheme(remember { ThemeStore(this) }) { Sheet() } }
    }

    override fun onStop() {
        super.onStop()
        if (session.stop() && !isFinishing) finish()
    }

    override fun onDestroy() {
        session.close()
        super.onDestroy()
    }

    override fun finish() {
        session.close()
        super.finish()
        disableTransitions()
    }

    private fun openMain() {
        startActivity(Intent(this, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP))
        finish()
    }

    // Unlike composition disposal, cancellation on finish/onStop is immediate.
    @Composable private fun SessionEffect(vararg keys: Any?, work: suspend CoroutineScope.() -> Unit) {
        DisposableEffect(*keys) {
            val job = session.scope.launch(block = work)
            onDispose { job.cancel() }
        }
    }

    @Composable private fun Sheet() {
        val scope = session.scope
        var lease by remember { mutableStateOf<EngineLifecycle.Lease?>(null) }
        var status by remember { mutableStateOf(JSONObject()) }
        var profile by remember { mutableStateOf("") }
        var recent by remember { mutableStateOf(emptyList<Item>()) }
        var selected by remember { mutableStateOf<String?>(null) }
        var loading by remember { mutableStateOf(true) }
        var refresh by remember { mutableIntStateOf(0) }
        var closing by remember { mutableStateOf(false) }
        var drag by remember { mutableFloatStateOf(0f) }
        val fraction = remember { Animatable(0f) }
        val threshold = with(LocalDensity.current) { 72.dp.toPx() }
        val snackbar = remember { SnackbarHostState() }
        fun notify(id: Int) { scope.launch { snackbar.showSnackbar(getString(id)) } }
        fun dismiss() { closing = true }
        BackHandler { dismiss() }
        LaunchedEffect(closing) {
            fraction.animateTo(if (closing) 0f else 1f, tween(190))
            if (closing) finish()
        }

        SessionEffect(Unit) {
            try {
                session.holdLease({ Engine.acquireQuickSheet(applicationContext) }) { owner ->
                    val initial = withContext(Dispatchers.IO) {
                        ProfileStore(applicationContext).active() to (Native.status()?.let(::JSONObject) ?: JSONObject())
                    }
                    profile = initial.first.displayName(this@QuickSheetActivity)
                    status = initial.second
                    lease = owner
                    if (owner == null) loading = false
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                loading = false
                notify(S.failed)
            }
        }
        val owner = lease
        // Limit manual refreshes to one blocking revision waiter. Refresh requests
        // read a snapshot immediately while the subscribed wait remains in place.
        var revision by remember { mutableLongStateOf(-1) }
        SessionEffect(owner, refresh) {
            if (owner == null) return@SessionEffect
            if (owner.isActive()) {
                val (snapshot, state) = withContext(Dispatchers.IO) {
                    Native.quickSnapshot(12) to Native.status()?.let(::JSONObject)
                }
                if (!owner.isActive()) { finish(); return@SessionEffect }
                loading = false
                if (state != null) status = state
                if (snapshot == null) { notify(S.failed); return@SessionEffect }
                recent = snapshot.recent()
                if (recent.none { it.id == selected }) selected = null
                revision = snapshot.getLong("revision")
            }
        }
        SessionEffect(owner) {
            if (owner == null) return@SessionEffect
            snapshotFlow { revision }.first { it >= 0 }
            while (isActive && owner.isActive()) {
                val after = revision
                val next = withContext(Dispatchers.IO) { Native.waitRevision(after, 15_000) }
                if (!owner.isActive()) break
                if (session.choosingDocument) snapshotFlow { session.choosingDocument }.first { !it }
                refresh++
                if (next > after) {
                    // Let the snapshot establish the next cursor before waiting again.
                    withTimeoutOrNull(5000) { snapshotFlow { revision }.first { it >= next } }
                }
            }
            if (!owner.isActive()) finish()
        }

        val locked = status.optJSONObject("vault")?.optBoolean("exists") == true && owner == null
        val paused = status.optString("pause_reason") == "manual"
        val actions = remember(owner) {
            ItemActions(this, scope, status.optBoolean("encrypted", true),
                { owner?.isActive() == true && !isFinishing }, ::notify, onExternalLaunch = ::finish) {
                window.decorView.performHapticFeedback(HapticFeedbackConstants.CONTEXT_CLICK)
                Toast.makeText(this, S.copied, Toast.LENGTH_SHORT).show()
                dismiss()
            }
        }
        if (paused) LaunchedEffect(paused) { actions.preview = null; actions.transfers.cancelAll() }

        Scaffold(containerColor = Color.Transparent, contentWindowInsets = WindowInsets(0),
            snackbarHost = { SnackbarHost(snackbar) }) { _ ->
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.BottomCenter) {
                Box(Modifier.fillMaxSize().graphicsLayer { alpha = fraction.value }
                    .background(Color.Black.copy(alpha = .42f)))
                Box(Modifier.align(Alignment.TopCenter).fillMaxWidth().fillMaxHeight(.38f)
                    .clickable(interactionSource = null, indication = null) { dismiss() })
                val c = MiuixTheme.colorScheme
                Column(Modifier.fillMaxWidth().fillMaxHeight(.62f).graphicsLayer {
                    translationY = size.height * (1f - fraction.value) + drag
                }.background(c.surface, RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp))
                    .navigationBarsPadding().padding(horizontal = 16.dp).padding(bottom = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Column(Modifier.fillMaxWidth().draggable(
                        rememberDraggableState { drag = (drag + it).coerceAtLeast(0f) }, Orientation.Vertical,
                        onDragStopped = {
                            if (drag >= threshold) dismiss()
                            else Animatable(drag).animateTo(0f) { drag = value }
                        }), horizontalAlignment = Alignment.CenterHorizontally) {
                        Box(Modifier.padding(top = 10.dp).size(36.dp, 4.dp).background(c.dividerLine, CircleShape))
                        Row(Modifier.height(44.dp), verticalAlignment = Alignment.CenterVertically) {
                            Box(Modifier.size(9.dp).background(if (status.optBoolean("online")) Color(0xff249b70)
                                else Color.Gray, CircleShape))
                            Text(profile, Modifier.weight(1f).padding(start = 8.dp), maxLines = 1, overflow = TextOverflow.Ellipsis)
                            Tool(MiuixIcons.Refresh, S.refresh, owner != null) { refresh++ }
                            Tool(MiuixIcons.Home, S.open_app) { openMain() }
                            Tool(MiuixIcons.Close, S.close) { dismiss() }
                        }
                    }
                    val item = recent.firstOrNull { it.id == selected } ?: recent.firstOrNull()
                    if (item == null || paused || owner == null) {
                        Column(Modifier.weight(1f).fillMaxWidth().verticalScroll(rememberScrollState()),
                            horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.Center) {
                            if (loading) CircularProgressIndicator()
                            else {
                                Icon(if (locked) MiuixIcons.Lock else MiuixIcons.Notes, null, Modifier.size(42.dp))
                                Text(s(when {
                                    locked -> S.locked
                                    paused -> S.manual_pause
                                    owner == null -> S.not_paired
                                    else -> S.empty
                                }), Modifier.padding(12.dp))
                                if (locked) Hint(s(S.unlock_hint))
                                Action(if (locked) S.unlock else S.open_app, primary = true) { openMain() }
                            }
                        }
                    } else key(item.id) {
                        val ready = actions.transfers.ready(item)
                        Card(Modifier.weight(1f).fillMaxWidth(), insideMargin = PaddingValues(12.dp)) {
                            when {
                                item.text -> {
                                    val text by produceState<String?>(null, item.id, refresh) {
                                        value = withContext(Dispatchers.IO) { Native.readItemText(item.id) }
                                        if (value == null && owner.isActive()) notify(S.media_error)
                                    }
                                    Hint(s(S.chars, text?.length ?: item.preview.length))
                                    Text(text ?: item.preview, Modifier.verticalScroll(rememberScrollState()))
                                }
                                item.image && ready -> Preview(item, Modifier.fillMaxWidth().heightIn(max = 220.dp),
                                    zoomable = true) { actions.preview = item }
                                else -> Column(Modifier.verticalScroll(rememberScrollState())) {
                                    Row(verticalAlignment = Alignment.CenterVertically) {
                                        Icon(item.icon, null)
                                        Text(item.name.ifBlank { s(item.title) }, Modifier.weight(1f).padding(8.dp),
                                            maxLines = 2, overflow = TextOverflow.Ellipsis)
                                        Hint(sizeLabel(item.size))
                                    }
                                    if (!ready && !item.tree) Download(item, actions.transfers)
                                    if (item.tree) Action(S.open_app) { openMain() }
                                }
                            }
                        }
                        ItemBar(item, actions, enabled = ready)
                    }
                    if (recent.isNotEmpty() && !paused) LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        items(recent, key = { it.id }) { row ->
                            val shape = RoundedCornerShape(16.dp)
                            Row(Modifier.size(98.dp, 54.dp).background(c.surfaceContainer, shape)
                                .border(2.dp, if (item?.id == row.id) c.primary else Color.Transparent, shape)
                                .clickable { selected = row.id }.padding(6.dp), verticalAlignment = Alignment.CenterVertically) {
                                if (row.image && actions.transfers.ready(row))
                                    Preview(row, Modifier.fillMaxSize())
                                else {
                                    Icon(row.icon, null, Modifier.size(17.dp))
                                    Text(if (row.text) row.preview else row.name.ifBlank { s(row.title) },
                                        Modifier.padding(start = 4.dp), maxLines = 2, overflow = TextOverflow.Ellipsis,
                                        style = MiuixTheme.textStyles.footnote2)
                                }
                            }
                        }
                    }
                }
            }
            if (!paused) ItemOverlays(actions) { session.choosingDocument = it }
        }
    }
}
