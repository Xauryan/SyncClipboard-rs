package dev.syncclip

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.*

// A busy panel returns no job. A cancelled scope can skip the IO block
// altogether. In both cases the caller still owns the input buffers.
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
    var note by remember { mutableStateOf("") }
    val current = remember { SecretInput() }
    val next = remember { SecretInput() }
    val confirm = remember { SecretInput() }
    val recovery = remember { SecretInput() }
    LaunchedEffect(Unit) { available = withContext(Dispatchers.IO) { DeviceKey.available() } }
    Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text((if (panel.admin) "唯一管理员" else "成员") + " · 第 $epoch 代内容密钥",
            style = MaterialTheme.typography.titleLarge)
        Text("本机设备指纹\n" + panel.state.optString("device"))
        if (epoch == 0 && !panel.admin) Text("请让管理员核对上方指纹并批准此设备。")
        OutlinedButton(onClick = lock, enabled = !panel.busy) { Text("锁定空间并停止后台同步") }
        HorizontalDivider()
        Text("本机解锁", style = MaterialTheme.typography.titleMedium)
        Text(if (hardware) "已启用硬件自动解锁" else if (available) "当前仅用口令解锁" else "设备无可用硬件密钥，请保留口令。")
        if (panel.admin) Text("唯一管理员须保留口令。修改口令不会重新加密历史记录。")
        if (hasPass) SecretField(current, "当前口令（修改口令或硬件设置时需要）")
        if (hardware || available) {
            if (!hasPass) Text("关闭硬件解锁前，请先添加备用口令。")
            OutlinedButton(enabled = hasPass && !panel.busy, onClick = {
                val pass = current.take()
                panel.run("硬件设置失败，请检查当前口令和硬件密钥。", {
                    DeviceKey.setEnabled(!hardware, pass)
                }) { note = "已更新硬件解锁设置" }.wipeOnCompletion(pass)
            }) { Text(if (hardware) "关闭硬件自动解锁" else "启用硬件自动解锁") }
        }
        SecretField(next, "新口令")
        SecretField(confirm, "确认新口令")
        Button(enabled = !panel.busy, onClick = {
            val a = next.take()
            val b = confirm.take()
            val valid = a.isNotEmpty() && a.contentEquals(b)
            b.fill(0)
            if (!valid) {
                a.fill(0)
                panel.error = "新口令不能为空，两次输入须一致。"
            } else {
                val old = current.take()
                panel.run("更新失败，请检查当前口令。", {
                    Native.changePassphrase(old, a)
                }) { note = "已更新本机口令" }.wipeOnCompletion(old, a)
            }
        }) { Text(if (hasPass) "修改口令" else "添加备用口令") }
        if (note.isNotEmpty()) Text(note)
        HorizontalDivider()
        Text("内容密钥", style = MaterialTheme.typography.titleMedium)
        Text("Bech32m 恢复码可恢复缺失的内容密钥，不能重建管理员签名身份，也不会代替新设备审批。")
        if (panel.admin) {
            OutlinedButton(onClick = { showCode = true }) { Text("显示内容恢复码") }
            Button(enabled = !panel.busy, onClick = { rotate = true }) {
                Text(if (epoch == 0) "初始化密钥" else "轮换密钥")
            }
        } else {
            SecretField(recovery, "输入内容恢复码")
            Button(enabled = !panel.busy, onClick = {
                val code = recovery.take()
                panel.run("恢复失败，请核对恢复码、网络和是否有缺失的密钥。", {
                    Native.recoverVault(code)
                }) {
                    // Observe restarts WindowShown and the query on the new actor.
                    val before = panel.mirror
                    panel.mirror = Mirror().apply {
                        query = before.query
                        category = before.category
                        grid = before.grid
                    }
                    note = "已恢复缺失的内容密钥"
                }.wipeOnCompletion(code)
            }) { Text("恢复内容密钥") }
        }
        Spacer(Modifier.height(16.dp))
    }
    if (rotate) Confirm("生成新一代密钥？", "已批准的设备将收到新密钥。历史内容仍使用原有密钥。",
        { rotate = false }) {
        rotate = false
        panel.run("轮换失败，请等待同步完成后重试。", { control("VaultRotate") })
    }
    if (showCode) {
        var code by remember { mutableStateOf<ByteArray?>(null) }
        LaunchedEffect(Unit) {
            var loaded: ByteArray? = null
            try {
                withContext(Dispatchers.IO) { loaded = Native.recoveryCode() }
                if (loaded == null) {
                    panel.error = "无法读取内容恢复码"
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
