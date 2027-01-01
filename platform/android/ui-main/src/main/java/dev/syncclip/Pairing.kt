package dev.syncclip

import android.Manifest
import android.content.ClipboardManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import dev.syncclip.uimain.R.string as S
import kotlinx.coroutines.*
import org.json.JSONObject
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.*
import top.yukonga.miuix.kmp.preference.ArrowPreference
import top.yukonga.miuix.kmp.theme.MiuixTheme

@Composable internal fun Pairing(panel: Panel, visible: Boolean, connect: (OpenProfile) -> Unit) {
    val activity = panel.activity
    // Invitations are single-use credentials. Avoid saveable state for them.
    val input = remember { TextFieldState() }
    var endpoint by remember { mutableStateOf("") }
    var scanning by remember { mutableStateOf(false) }
    var picker by remember { mutableStateOf(false) }
    var invitation by remember { mutableStateOf<JSONObject?>(null) }

    fun review(raw: String) {
        val uri = raw.cleanAddress()
        val ep = endpoint
        panel.run(S.bad_invite, { Native.parseInvitation(uri, ep)?.let(::JSONObject) }) {
            invitation = it
            input.setTextAndPlaceCursorAtEnd("")
        }
    }
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        scanning = granted
        if (!granted) panel.notify(S.camera_error)
    }
    if (scanning) {
        BackHandler { scanning = false }
        Box(Modifier.fillMaxSize().background(Color.Black), contentAlignment = Alignment.Center) {
            if (visible) AndroidView(factory = { ctx -> Scanner(ctx) {
                scanning = false
                if (it == null) panel.notify(S.camera_error) else review(it)
            } }, modifier = Modifier.fillMaxSize(), onRelease = Scanner::close)
            Box(Modifier.fillMaxWidth(.8f).aspectRatio(1f).border(2.dp, Color.White, RoundedCornerShape(26.dp)))
            Column(Modifier.align(Alignment.BottomCenter).padding(20.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                Text(s(S.scan_info), color = Color.White)
                Action(S.cancel) { scanning = false }
            }
        }
        return
    }
    val invite = invitation
    val locked = panel.vault.optBoolean("exists")
    val back = guardBack(input.text.isNotEmpty() || endpoint.isNotEmpty() || invite != null) {
        if (invite != null) invitation = null
        else panel.profiles.find { it.id == panel.previous }?.let { activity.switchTo(it) } ?: activity.finish()
    }
    Form {
        Spacer(Modifier.height(18.dp))
        when {
            locked -> Unlock(panel, connect)
            invite != null -> {
                Tool(MiuixIcons.Back, S.back, click = back)
                ConfirmInvitation(invite, panel, connect)
            }
            else -> {
                Text(s(S.connect_title), style = MiuixTheme.textStyles.title1)
                Hint(s(S.connect_info))
                Button({ camera.launch(Manifest.permission.CAMERA) }, Modifier.fillMaxWidth().heightIn(min = 88.dp),
                    colors = ButtonDefaults.buttonColorsPrimary()) {
                    Icon(MiuixIcons.Scan, null, Modifier.size(32.dp))
                    Spacer(Modifier.width(12.dp))
                    Text(s(S.scan), fontWeight = FontWeight.Bold)
                }
                Card(Modifier.fillMaxWidth()) {
                    Nearby(panel) { endpoint = it; panel.notify(S.address_chosen) }
                    if (endpoint.isNotEmpty()) Chip("$endpoint ×", Modifier.padding(12.dp), selected = true) { endpoint = "" }
                }
                Card(Modifier.fillMaxWidth(), insideMargin = PaddingValues(14.dp)) {
                    Input(input, S.paste_invite, secret = true, trailing = {
                        Tool(MiuixIcons.Paste, S.paste) {
                            val text = runCatching {
                                activity.getSystemService(ClipboardManager::class.java).primaryClip
                                    ?.getItemAt(0)?.text?.toString()?.cleanAddress()
                            }.getOrNull()
                            if (text.isNullOrEmpty()) panel.notify(S.bad_invite)
                            else input.setTextAndPlaceCursorAtEnd(text)
                        }
                    })
                    Action(S.next, Modifier.padding(top = 8.dp), enabled = input.text.isNotBlank() && !panel.busy) {
                        review(input.text.toString())
                    }
                }
            }
        }
        if (panel.profiles.size > 1) Action(S.change_profile) { picker = true }
    }
    if (picker) ProfilePicker(panel) { picker = false }
}

@Composable private fun Unlock(panel: Panel, connect: (OpenProfile) -> Unit) {
    val pass = remember { SecretInput() }
    Icon(MiuixIcons.Lock, null, Modifier.size(40.dp))
    Text(s(S.locked), style = MiuixTheme.textStyles.title2)
    panel.current?.let { Hint(it.displayName(panel.activity)) }
    if (panel.vault.optBoolean("has_os_slot"))
        Action(S.unlock_key, Modifier.fillMaxWidth(), true) { connect { Engine.unlock(it) { Native.unlockVault(byteArrayOf()) } } }
    if (panel.vault.optBoolean("has_passphrase_slot")) {
        SecretField(pass, S.pass)
        Action(S.unlock_pass, Modifier.fillMaxWidth()) {
            val bytes = pass.take()
            if (bytes.isEmpty()) panel.notify(S.unlock_error)
            else connect { app -> try { Engine.unlock(app) { Native.unlockVault(bytes) } } finally { bytes.fill(0) } }
        }
    } else Hint(s(S.key_only))
}

@Composable private fun ConfirmInvitation(invite: JSONObject, panel: Panel, connect: (OpenProfile) -> Unit) {
    val mode = invite.optString("mode")
    val embedded = if (invite.isNull("admin")) "" else invite.getString("admin")
    val uri = invite.getString("uri")
    val expires = invite.optLong("expires")
    var remaining by remember { mutableLongStateOf(expires - System.currentTimeMillis() / 1000) }
    val expired = expires > 0 && remaining <= 0
    LaunchedEffect(expires) {
        while (expires > 0 && remaining > 0) {
            delay(1000)
            remaining = expires - System.currentTimeMillis() / 1000
        }
    }
    var advanced by remember { mutableStateOf(false) }
    var encrypted by remember { mutableStateOf(mode == "encrypted" || embedded.isNotEmpty()) }
    var create by remember { mutableStateOf(mode == "encrypted" && embedded.isEmpty()) }
    val admin = remember { TextFieldState(embedded) }
    var rememberKey by remember { mutableStateOf(false) }
    var available by remember { mutableStateOf<Boolean?>(null) }
    val pass = remember { SecretInput() }
    val again = remember { SecretInput() }
    LaunchedEffect(encrypted) {
        if (encrypted) {
            available = withContext(Dispatchers.IO) { DeviceKey.available() }
            rememberKey = available == true
        }
    }
    Text(s(S.confirm_pair), style = MiuixTheme.textStyles.title2)
    Card(Modifier.fillMaxWidth(), insideMargin = PaddingValues(16.dp)) {
        Text(invite.getString("endpoint"), style = MiuixTheme.textStyles.title2)
        Chip(s(if (encrypted) S.encrypted else S.standard), selected = true)
        Hint(s(S.fingerprint))
        Text(invite.getString("pin").groups(), style = MiuixTheme.textStyles.body2)
        if (expires > 0) Hint(if (expired) s(S.expired) else s(S.expires, remaining), error = expired)
    }
    if (invite.isNull("mode") && embedded.isEmpty()) Card(Modifier.fillMaxWidth()) {
        ArrowPreference(s(S.legacy), onClick = { advanced = !advanced })
        if (advanced) Toggle(S.legacy_encrypted, encrypted) { encrypted = it }
    }
    if (encrypted) {
        if (embedded.isEmpty()) Toggle(S.first_admin, create) { create = it }
        if (!create) {
            if (embedded.isEmpty()) Input(admin, S.public_key)
            else Hint(s(S.check_key) + "\n" + embedded.groups())
        }
        Hint(s(if (create) S.admin_pass else S.join_info))
        if (available == true) Toggle(S.auto_unlock, rememberKey, s(S.auto_info)) { rememberKey = it }
        if (available == false) Hint(s(S.no_hardware))
        SecretField(pass, if (create || !rememberKey) S.pass else S.backup_pass, again)
        SecretField(again, S.confirm_pass)
    } else Hint(s(S.trust))
    Action(S.join, Modifier.fillMaxWidth(), primary = true, enabled = !expired && (!encrypted || available != null)) {
        if (!encrypted) connect { Engine.acquire(it, uri) }
        else {
            val a = pass.take()
            val b = again.take()
            val signing = if (create) "" else admin.text.toString().cleanAddress()
            val error = when {
                !create && !signing.matches(Regex("[a-fA-F0-9]{64}")) -> S.invalid_key
                a.isEmpty() && (create || !rememberKey) || !a.contentEquals(b) -> S.pass_bad
                else -> null
            }
            b.fill(0)
            if (error != null) {
                a.fill(0)
                panel.notify(error)
            } else {
                val owner = create
                val hardware = rememberKey
                connect { app ->
                    try { Engine.unlock(app) { Native.pairVault(uri, owner, signing, a, hardware) } }
                    finally { a.fill(0) }
                }
            }
        }
    }
}
