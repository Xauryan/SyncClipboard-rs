package dev.syncclip

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

@Composable internal fun MainActivity.BackgroundSync() {
    var root by remember { mutableStateOf(false) }
    var message by remember { mutableStateOf("") }
    fun startSync(notifications: Boolean) {
        startForegroundService(Intent(this@BackgroundSync, SyncForegroundService::class.java).putExtra("root", root))
        message = if (notifications) "" else "通知权限未开启，可在此查看同步状态"
    }
    val notificationPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        granted -> startSync(granted)
    }
    Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
        Text("后台同步", style = MaterialTheme.typography.titleLarge)
        Text("启用后会向已配对设备同步本用户的剪贴板。锁定的敏感内容会跳过。仅在你信任的设备上授权。")
        Row(verticalAlignment = Alignment.CenterVertically) {
            Switch(root, { root = it })
            Text("允许本次启动申请 Root", Modifier.padding(start = 12.dp))
        }
        OutlinedButton(onClick = {
            message = if (ShizukuBackend.requestPermission()) "授权完成后请启动同步" else "请先启动 Shizuku"
        }) { Text("申请 Shizuku 权限") }
        Text("优先使用已允许的 Root，其次使用已授权的 Shizuku。没有特权时，可使用磁贴、桌面小组件、系统分享或选中文本。")
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Button(onClick = {
                if (Build.VERSION.SDK_INT >= 33 &&
                    checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                    notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
                } else startSync(true)
            }) { Text("启动同步") }
            OutlinedButton(onClick = {
                stopService(Intent(this@BackgroundSync, SyncForegroundService::class.java))
                message = ""
            }) { Text("停止同步") }
        }
        if (message.isNotBlank()) Text(message)
    }
}
