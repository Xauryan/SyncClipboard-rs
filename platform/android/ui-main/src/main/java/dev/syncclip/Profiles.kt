package dev.syncclip

import android.content.Context
import android.graphics.Bitmap
import android.net.nsd.NsdManager
import android.os.SystemClock
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import java.io.File
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.*
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.overlay.*
import top.yukonga.miuix.kmp.preference.ArrowPreference

internal fun ProfileStore.Profile.displayName(context: Context) =
    if (id == ProfileStore.DEFAULT && name == "Default") context.getString(S.default_profile) else name

@Composable internal fun ProfilePicker(panel: Panel, dismiss: () -> Unit) {
    OverlayBottomSheet(true, title = s(S.change_profile), onDismissRequest = dismiss) {
        Column(Modifier.verticalScroll(rememberScrollState())) {
            panel.profiles.forEach { profile ->
                ArrowPreference(profile.displayName(panel.activity), summary = if (profile == panel.current) s(S.current) else null,
                    onClick = { dismiss(); panel.activity.switchTo(profile) })
            }
            if (panel.state.optBoolean("running"))
                ArrowPreference(s(S.manage_profiles), onClick = { dismiss(); panel.page = Page.Devices })
        }
    }
}

@Composable internal fun Nearby(panel: Panel, select: (String) -> Unit) {
    var searching by remember { mutableStateOf(false) }
    var found by remember { mutableStateOf(emptyList<String>()) }
    var waiting by remember { mutableStateOf(true) }
    ArrowPreference(s(S.nearby), summary = s(S.nearby_info), startAction = {
        Icon(MiuixIcons.SearchDevice, null)
    }, onClick = { searching = !searching })
    if (!searching) return
    DisposableEffect(Unit) {
        found = emptyList()
        val manager = panel.activity.getSystemService(NsdManager::class.java)
        val discovery = manager?.let {
            Discovery(it, { hosts -> found = hosts }, { searching = false; panel.notify(S.unreachable) })
        }
        if (discovery == null) { searching = false; panel.notify(S.unavailable) } else discovery.start()
        onDispose { discovery?.close() }
    }
    LaunchedEffect(Unit) { waiting = true; delay(4500); waiting = false }
    if (found.isEmpty()) Hint(s(if (waiting) S.searching else S.none_nearby), Modifier.padding(16.dp))
    found.forEach { host ->
        Chip(host, modifier = Modifier.padding(8.dp)) { select(host); searching = false }
    }
}

internal fun validEndpoint(address: String): Boolean {
    val host = address.substringBeforeLast(':', "")
    val port = address.substringAfterLast(':')
    if (host.length !in 1..253 || port.any { it !in '0'..'9' } || (port.toIntOrNull() ?: 0) !in 1..65535) return false
    if (host.startsWith('[') && host.endsWith(']') && ':' in host && '%' !in host)
        return runCatching { java.net.URI("tcp://$address").host != null }.getOrDefault(false)
    return host.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it in ".-_" }
}

// A connectivity probe only. Do not send an invitation, credentials or
// clipboard data to an edited address. Rust still verifies the pinned peer.
internal fun testEndpoint(address: String): Pair<Int, Long> {
    if (!validEndpoint(address)) return S.address_bad to 0L
    val host = address.substringBeforeLast(':').removeSurrounding("[", "]")
    val port = address.substringAfterLast(':').toInt()
    val start = SystemClock.elapsedRealtime()
    return try {
        Socket().use { it.connect(InetSocketAddress(host, port), 3500) }
        S.reachable to (SystemClock.elapsedRealtime() - start)
    } catch (_: SocketTimeoutException) {
        S.timeout to 0L
    } catch (_: UnknownHostException) {
        S.unknown_host to 0L
    } catch (_: Exception) {
        S.unreachable to 0L
    }
}

@Composable private fun AddressEditor(panel: Panel, close: () -> Unit) {
    val original = remember { panel.endpoint }
    val input = remember { TextFieldState(original) }
    val address = input.text.toString().cleanAddress()
    var reply by remember(address) { mutableStateOf<Pair<Int, Long>?>(null) }
    var testing by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val dismiss = guardBack(address != original, close)
    OverlayDialog(true, title = s(S.edit_address), onDismissRequest = dismiss) {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Hint(s(S.address_hint))
            Input(input, S.address)
            Nearby(panel) { input.setTextAndPlaceCursorAtEnd(it) }
            reply?.let { (id, ms) -> Hint(s(id, ms), error = id != S.reachable) }
            Action(if (testing) S.loading else S.test_connection, Modifier.fillMaxWidth(), enabled = !testing) {
                testing = true
                scope.launch {
                    reply = withContext(Dispatchers.IO) { testEndpoint(address) }
                    testing = false
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Action(S.cancel, Modifier.weight(1f), click = dismiss)
                Action(S.save, Modifier.weight(1f), primary = true, enabled = !panel.busy && address != original) {
                    if (!validEndpoint(address)) reply = S.address_bad to 0L
                    else panel.run(S.address_failed, { Native.setEndpoint(address) }) {
                        close()
                        panel.notify(S.saved)
                    }
                }
            }
        }
    }
}

@Composable private fun ProfileEditor(panel: Panel, profile: ProfileStore.Profile?, close: () -> Unit) {
    val original = profile?.displayName(panel.activity).orEmpty()
    val input = remember { TextFieldState(original) }
    val name = input.text.toString().trim()
    val dismiss = guardBack(name != original, close)
    OverlayDialog(true, title = s(if (profile == null) S.add_profile else S.rename), onDismissRequest = dismiss) {
        Input(input, S.profile_name)
        Row(Modifier.padding(top = 12.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Action(S.cancel, Modifier.weight(1f), click = dismiss)
            Action(if (profile == null) S.next else S.save, Modifier.weight(1f), primary = true,
                enabled = name.length in 1..80 && !panel.busy && name != original) {
                panel.run(work = {
                    val store = ProfileStore(panel.activity)
                    val changed = if (profile == null) store.create(name) else store.rename(profile.id, name)
                    changed to store.list()
                }) { (changed, profiles) ->
                    panel.profiles = profiles
                    if (changed.id == panel.current?.id) panel.current = changed
                    close()
                    if (profile == null) panel.activity.switchTo(changed, added = true)
                }
            }
        }
    }
}

@Composable internal fun Devices(panel: Panel) {
    var editing by remember { mutableStateOf(false) }
    var rename by remember { mutableStateOf<ProfileStore.Profile?>(null) }
    var remove by remember { mutableStateOf<ProfileStore.Profile?>(null) }
    var address by remember { mutableStateOf(false) }
    val types by produceState(emptyMap<String, Int>(), panel.profiles) {
        value = withContext(Dispatchers.IO) {
            panel.profiles.associate { it.id to when {
                File(it.home, "vault").isFile -> S.encrypted
                File(it.home, "device").isFile -> S.standard
                else -> S.not_paired
            } }
        }
    }
    Form {
        Hint(s(S.switch_hint))
        panel.profiles.sortedByDescending { it == panel.current }.forEach { profile ->
            val active = profile == panel.current
            Card(Modifier.fillMaxWidth(), insideMargin = PaddingValues(14.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(profile.displayName(panel.activity), Modifier.weight(1f), fontWeight = FontWeight.Bold)
                    if (active) Chip(s(S.current), selected = true)
                }
                Hint(s(types[profile.id] ?: S.loading) + if (active) " · ${panel.endpoint}" else "")
                CompactRow(Modifier.padding(top = 8.dp)) {
                    if (active) Action(S.edit_address) { address = true }
                    else Action(S.change_profile, primary = true) { panel.activity.switchTo(profile) }
                    Action(S.rename) { rename = profile; editing = true }
                    Tool(MiuixIcons.Delete, S.delete, enabled = !active) { remove = profile }
                }
                if (active) Hint(s(S.switch_first))
            }
        }
        Action(S.add_profile, Modifier.fillMaxWidth(), primary = true) { rename = null; editing = true }
        if (panel.encrypted) Card(Modifier.fillMaxWidth()) {
            ArrowPreference(s(S.vault), onClick = { panel.page = Page.Vault })
        }
        Approvals(panel)
        if (panel.caps?.optBoolean("can_manage") == true || panel.admin) DeviceRoster(panel)
    }
    if (editing) ProfileEditor(panel, rename) { editing = false }
    if (address) AddressEditor(panel) { address = false }
    remove?.let { profile ->
        Confirm(s(S.delete_profile), s(S.delete_profile_hint, profile.displayName(panel.activity)), { remove = null }) {
            remove = null
            panel.run(work = { ProfileStore(panel.activity).delete(profile.id) }) { panel.profiles -= profile }
        }
    }
}

@Composable internal fun Approvals(panel: Panel) {
    if (panel.pending.isEmpty() || panel.paused) return
    Card(Modifier.fillMaxWidth(), insideMargin = PaddingValues(12.dp)) {
        Text(s(S.pending_devices, panel.pending.size), fontWeight = FontWeight.Bold)
        panel.pending.take(if (panel.page == Page.History) 1 else panel.pending.size).forEach { id ->
            Hint(id.groups())
            Approval(panel, id)
        }
        if (panel.page == Page.History) Action(S.devices) { panel.page = Page.Devices }
    }
}

@Composable private fun Approval(panel: Panel, id: String) {
    var confirm by remember(id) { mutableStateOf(false) }
    Action(S.approve) { confirm = true }
    if (confirm) Confirm(s(S.approve_title), s(S.approve_detail) + "\n" + id.groups(), { confirm = false }) {
        confirm = false
        panel.run(work = { control("VaultApprove", id) }) { panel.pending -= id }
    }
}

@Composable private fun DeviceRoster(panel: Panel) {
    var devices by remember { mutableStateOf<List<JSONObject>?>(null) }
    var revoke by remember { mutableStateOf<String?>(null) }
    val endpoint = remember(panel.endpoint) { TextFieldState(panel.endpoint) }
    var invitation by remember { mutableStateOf<JSONObject?>(null) }
    var failed by remember { mutableStateOf(false) }
    LaunchedEffect(panel.refresh, panel.pending) {
        val list = withContext(Dispatchers.IO) { control("Devices")?.getJSONArray("Devices") }
        failed = list == null
        if (list != null) devices = List(list.length()) { list.getJSONObject(it) }
    }
    Group(S.new_device) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Input(endpoint, S.address)
            Action(S.invite, enabled = !panel.busy && invitation == null) {
                val ep = endpoint.text.toString().cleanAddress()
                if (!validEndpoint(ep)) panel.notify(S.address_bad)
                else panel.run(work = {
                    control("IssueInvitation", JSONObject().put("endpoint", ep).put("ttl_secs", 300))
                        ?.getJSONObject("Invitation")
                }) { invitation = it }
            }
            invitation?.let { Invitation(panel, it) { invitation = null } }
        }
    }
    Group(S.devices) {
        Tool(MiuixIcons.Refresh, S.refresh) { panel.refresh++ }
        if (failed) Hint(s(S.connection_error), Modifier.padding(12.dp), error = true)
        else if (devices == null) LinearProgressIndicator(Modifier.fillMaxWidth())
        devices?.forEach { device ->
            val id = device.getString("device_id")
            val current = device.getBoolean("current")
            val approved = device.getBoolean("approved")
            val revoked = !device.isNull("revoked_at_ms")
            Column(Modifier.padding(14.dp)) {
                val status = when {
                    revoked -> S.revoked
                    !approved -> S.pending
                    device.optBoolean("admin") -> S.admin
                    else -> S.member
                }
                Text(device.getString("name") + " · " + s(status) + if (current) " · " + s(S.device_here) else "")
                Hint(id.groups())
                if (!current && !revoked) CompactRow {
                    if (!approved && panel.admin) Approval(panel, id)
                    Action(S.revoke) { revoke = id }
                }
            }
        }
    }
    revoke?.let { id ->
        val warning = s(S.revoke_info) + if (panel.encrypted) " " + s(S.revoke_key) else ""
        Confirm(s(S.revoke_title), warning + "\n" + id.groups(), { revoke = null }) {
            revoke = null
            panel.run(work = { control("RevokeDevice", id) })
        }
    }
}

@Composable private fun Invitation(panel: Panel, invite: JSONObject, close: () -> Unit) {
    val id = invite.getString("invitation_id")
    val expiry = invite.getLong("expires_at_ms")
    val bitmap by produceState<Bitmap?>(null, id) {
        value = withContext(Dispatchers.Default) { runCatching { qrBitmap(invite.getString("uri")) }.getOrNull() }
        if (value == null) { panel.notify(S.failed); close() }
    }
    LaunchedEffect(id) {
        while (isActive) {
            if (System.currentTimeMillis() >= expiry) { close(); break }
            delay(3000)
            val status = withContext(Dispatchers.IO) { control("InvitationStatus", id) }?.optJSONObject("InvitationStatus")
            if (status != null && (!status.isNull("consumed_at_ms") || !status.isNull("revoked_at_ms"))) {
                panel.refresh++
                close()
                break
            }
        }
    }
    bitmap?.let { Image(it.asImageBitmap(), s(S.invite), Modifier.fillMaxWidth().aspectRatio(1f)) }
    Hint(s(S.invite_hint, DateFormat.getTimeInstance().format(Date(expiry))))
    Action(S.revoke_invite) { panel.run(work = { control("RevokeInvitation", id) }) { close() } }
}
