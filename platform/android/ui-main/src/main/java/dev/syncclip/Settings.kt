package dev.syncclip

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import kotlinx.coroutines.*
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.preference.ArrowPreference

private const val MB = 1024L * 1024

@Composable internal fun MobileSettings(p: Panel) {
    val policy = p.policy
    Toggle(S.battery, policy.pauseOnBatterySaver) { p.savePolicy(policy.copy(pauseOnBatterySaver = it)) }
    Toggle(S.metered, policy.pauseOnMetered) { p.savePolicy(policy.copy(pauseOnMetered = it)) }
    val seconds = listOf(0L, 15L, 30L, 60L, Int.MAX_VALUE.toLong())
    Choice(S.screen_timeout, seconds.map { when (it) {
        0L -> s(S.immediate)
        seconds.last() -> s(S.keep)
        else -> s(S.seconds, it)
    } }, seconds.indexOf(policy.screenOffDisconnectSecs).coerceAtLeast(0)) {
        p.savePolicy(policy.copy(screenOffDisconnectSecs = seconds[it]))
    }
    val limits = listOf(0L, 2 * MB, 5 * MB, 20 * MB, Long.MAX_VALUE)
    val labels = limits.map { when (it) {
        0L -> s(S.manual_download)
        Long.MAX_VALUE -> s(S.unlimited)
        else -> sizeLabel(it)
    } }
    val index = limits.indexOf(policy.autoDownloadMaxBytes).coerceAtLeast(0)
    Choice(S.wifi_limit, labels, index) { p.savePolicy(policy.copy(autoDownloadMaxBytes = limits[it])) }
    // The mobile gate exposes one cap and a metered opt-in. Keep the UI
    // truthful about the value used when the app and service are stopped.
    Choice(S.metered_limit, listOf(s(S.manual_download), s(S.same_as_wifi, labels[index])),
        if (policy.autoDownloadOnMetered) 1 else 0) { p.savePolicy(policy.copy(autoDownloadOnMetered = it == 1)) }
}

@Composable internal fun Settings(panel: Panel) {
    var cache by remember { mutableStateOf<JSONObject?>(null) }
    LaunchedEffect(panel.refresh, panel.state.optLong("revision")) {
        cache = withContext(Dispatchers.IO) { Native.cacheStats() }
    }
    Form {
        BackgroundSync(panel)
        if (panel.encrypted) Group(S.vault) {
            val epoch = panel.vault.optInt("key_epoch")
            ArrowPreference(s(S.security), summary = if (epoch == 0) s(S.waiting) else s(S.key_version, epoch),
                onClick = { panel.page = Page.Vault })
        }
        if (panel.caps?.optBoolean("policy") == true) Card(Modifier.fillMaxWidth()) {
            ArrowPreference(s(S.policy), onClick = { panel.page = Page.Policy })
        }
        Group(S.storage) {
            val stats = cache
            val caps = listOf(128 * MB, 256 * MB, 512 * MB, 1024 * MB)
            val used = stats?.optLong("bytes") ?: 0
            val cap = stats?.optLong("cas_max_bytes") ?: panel.policy.casMaxBytes
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(s(S.cache))
                if (stats != null) {
                    Hint(sizeLabel(used) + " / " + sizeLabel(cap))
                    LinearProgressIndicator(Modifier.fillMaxWidth(), progress = (used.toFloat() / cap.coerceAtLeast(1)).coerceAtMost(1f))
                    Hint(s(S.cache_hint))
                }
                Action(S.trim, enabled = !panel.busy && stats != null) {
                    panel.run(work = { Native.trimCache(0) }) {
                        panel.mirror.invalidateCache()
                        cache = it
                        panel.notify(S.trimmed, sizeLabel((used - it.optLong("bytes")).coerceAtLeast(0)))
                    }
                }
            }
            Choice(S.cache_cap, caps.map(::sizeLabel), caps.indexOf(cap).coerceAtLeast(0)) {
                panel.savePolicy(panel.policy.copy(casMaxBytes = caps[it]))
            }
            ArrowPreference(s(S.appearance), summary = panel.theme.summary(), onClick = { panel.page = Page.Appearance })
            ArrowPreference(s(S.diagnostics), onClick = { panel.page = Page.Diagnostics })
        }
    }
}

@Composable internal fun Policy(panel: Panel) {
    var policy by remember { mutableStateOf<JSONObject?>(null) }
    fun load() {
        panel.run(S.policy_error, { control("GetPolicy")?.getJSONObject("Policy") }) { policy = it }
    }
    LaunchedEffect(Unit) { load() }
    val source = policy
    if (source == null) {
        if (!panel.busy) Action(S.retry, click = ::load)
        return
    }
    var enabled by remember { mutableStateOf(source.getBoolean("enabled")) }
    var star by remember { mutableStateOf(source.getBoolean("protect_starred")) }
    var pin by remember { mutableStateOf(source.getBoolean("protect_pinned")) }
    val fields = listOf("max_items" to S.max_items, "retention_days" to S.retention_days, "trash_days" to S.trash_days)
    val values = remember { fields.map { TextFieldState(source.getLong(it.first).toString()) } }
    val numbers = values.map { it.text.toString().trim().toUIntOrNull()?.toLong() }
    val dirty = enabled != source.getBoolean("enabled") || star != source.getBoolean("protect_starred") ||
        pin != source.getBoolean("protect_pinned") || fields.indices.any { numbers[it] != source.getLong(fields[it].first) }
    guardBack(dirty) { panel.page = Page.Settings }
    var confirm by remember { mutableStateOf(false) }
    Form {
        Card(Modifier.fillMaxWidth()) {
            Toggle(S.retention_enable, enabled, s(S.retention_info)) { enabled = it }
            Toggle(S.protect_star, star) { star = it }
            Toggle(S.protect_pin, pin) { pin = it }
        }
        fields.forEachIndexed { i, (_, label) ->
            Hint(s(label))
            Input(values[i], label, number = true)
        }
        Action(S.save, Modifier.fillMaxWidth(), primary = true,
            enabled = dirty && !panel.busy && numbers.withIndex().all { (i, n) -> n != null && (i == 2 || n > 0) }) {
            confirm = true
        }
    }
    if (confirm) Confirm(s(S.policy), s(S.retention_info), { confirm = false }) {
        confirm = false
        val body = JSONObject(source.toString()).put("enabled", enabled)
            .put("protect_pinned", pin).put("protect_starred", star)
        fields.forEachIndexed { i, (key, _) -> body.put(key, numbers[i]) }
        panel.run(S.policy_error, { control("SetPolicy", body) }) {
            panel.notify(S.saved)
            if (panel.page == Page.Policy) panel.page = Page.Settings
        }
    }
}
