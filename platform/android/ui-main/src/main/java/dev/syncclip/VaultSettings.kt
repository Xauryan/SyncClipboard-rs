package dev.syncclip

import androidx.compose.foundation.layout.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import kotlinx.coroutines.*
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.preference.ArrowPreference

// The input remains ours even if the operation is rejected or cancelled
// before the worker runs.
internal fun Job?.wipeOnCompletion(vararg inputs: ByteArray) {
    fun wipe() = inputs.forEach { it.fill(0) }
    if (this == null) wipe() else invokeOnCompletion { wipe() }
}

@Composable internal fun VaultSettings(panel: Panel, lock: () -> Unit) {
    val info = panel.vault
    val hasPass = info.optBoolean("has_passphrase_slot")
    val hardware = info.optBoolean("has_os_slot")
    val epoch = info.optInt("key_epoch")
    var available by remember { mutableStateOf(false) }
    var rotate by remember { mutableStateOf(false) }
    var showCode by remember { mutableStateOf(false) }
    val current = remember { SecretInput() }
    val next = remember { SecretInput() }
    val confirm = remember { SecretInput() }
    val recovery = remember { SecretInput() }
    LaunchedEffect(Unit) { available = withContext(Dispatchers.IO) { DeviceKey.available() } }
    if (current.hasInput || next.hasInput || confirm.hasInput || recovery.hasInput) {
        guardBack(true) { panel.page = Page.Settings }
    }
    Form {
        Card(Modifier.fillMaxWidth(), insideMargin = PaddingValues(14.dp)) {
            Text(s(if (panel.admin) S.admin else S.member) + " · " +
                if (epoch == 0) s(S.waiting) else s(S.key_version, epoch))
            Hint(s(S.device_here) + "\n" + panel.state.optString("device").groups())
            if (epoch == 0 && !panel.admin) Hint(s(S.ask_admin))
            Action(S.lock_now, Modifier.padding(top = 10.dp), enabled = !panel.busy, click = lock)
        }
        Group(S.security) {
            if (panel.admin) Hint(s(S.admin_pass), Modifier.padding(14.dp))
            if (hasPass) SecretField(current, S.current_pass, next)
            if (hardware || available) {
                Toggle(S.auto_unlock, hardware, s(if (hasPass) S.auto_info else S.need_pass),
                    enabled = hasPass && !panel.busy) { enabled ->
                    val pass = current.take()
                    panel.run(S.unlock_error, { DeviceKey.setEnabled(enabled, pass) }) {
                        panel.notify(S.saved)
                    }.wipeOnCompletion(pass)
                }
            } else Hint(s(S.no_hardware), Modifier.padding(14.dp))
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                SecretField(next, S.new_pass, confirm)
                SecretField(confirm, S.confirm_pass)
                Action(if (hasPass) S.change_pass else S.add_pass, enabled = !panel.busy) {
                    val a = next.take()
                    val b = confirm.take()
                    val valid = a.isNotEmpty() && a.contentEquals(b)
                    b.fill(0)
                    if (!valid) {
                        a.fill(0)
                        panel.notify(S.pass_bad)
                    } else {
                        val old = current.take()
                        panel.run(S.unlock_error, { Native.changePassphrase(old, a) }) {
                            panel.notify(S.saved)
                        }.wipeOnCompletion(old, a)
                    }
                }
            }
        }
        Group(S.recovery) {
            Hint(s(S.recovery_hint), Modifier.padding(14.dp))
            if (panel.admin) {
                ArrowPreference(s(S.recovery), enabled = epoch > 0, onClick = { showCode = true })
                ArrowPreference(s(if (epoch == 0) S.init_key else S.rotate), onClick = { rotate = true })
            } else {
                SecretField(recovery, S.recovery)
                Action(S.recover, Modifier.padding(14.dp), enabled = !panel.busy) {
                    val code = recovery.take()
                    panel.run(work = { Native.recoverVault(code) }) {
                        val before = panel.mirror
                        panel.mirror = Mirror().apply {
                            query = before.query
                            category = before.category
                            grid = before.grid
                        }
                        panel.notify(S.saved)
                    }.wipeOnCompletion(code)
                }
            }
        }
    }
    if (rotate) Confirm(s(S.rotate_confirm), s(S.rotate_info), { rotate = false }) {
        rotate = false
        panel.run(work = { control("VaultRotate") }) { panel.notify(S.saved) }
    }
    if (showCode) {
        var code by remember { mutableStateOf<ByteArray?>(null) }
        LaunchedEffect(Unit) {
            var loaded: ByteArray? = null
            try {
                withContext(Dispatchers.IO) { loaded = Native.recoveryCode() }
                if (loaded == null) {
                    panel.notify(S.failed)
                    showCode = false
                } else {
                    code = loaded
                    awaitCancellation()
                }
            } finally { loaded?.fill(0) }
        }
        code?.let { RecoveryDisplay(it) { showCode = false } }
    }
}
