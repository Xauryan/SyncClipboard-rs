package dev.syncclip

import android.Manifest
import android.app.NotificationManager
import android.content.Intent
import android.content.pm.PackageManager
import androidx.core.net.toUri
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.*
import androidx.compose.foundation.layout.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.syncclip.uimain.R.string as S
import top.yukonga.miuix.kmp.preference.ArrowPreference

internal fun Panel.permissions() {
    runCatching {
        activity.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:${activity.packageName}".toUri()))
    }.onFailure { notify(S.unavailable) }
}

internal fun Panel.notifications() = activity.getSystemService(NotificationManager::class.java).areNotificationsEnabled()

private fun Panel.saveFeatures(next: FeaturePrefs, complete: () -> Unit = {}) {
    val system = SystemControl.get() ?: return notify(S.unavailable)
    val old = feature
    run(work = {
        val sms = next.otpEnabled && next.otpSmsFallback
        val previous = old.otpEnabled && old.otpSmsFallback
        if (previous != sms && !system.setSmsReceiverEnabled(activity, sms)) return@run false
        if (!next.save(activity)) {
            if (previous != sms) system.setSmsReceiverEnabled(activity, previous)
            return@run false
        }
        true
    }) {
        feature = next
        system.refreshConfig(activity)
        complete()
    }
}

@Composable internal fun BackgroundSync(p: Panel) {
    val activity = p.activity
    val system = SystemControl.get()
    val f = p.feature
    val caps = p.capability
    val photos = remember(p.refresh, caps, f) { system?.photoAccess(activity) ?: PhotoAccess.DENIED }
    val listener = remember(p.refresh, caps) { system?.isNotificationListenerEnabled(activity) == true }
    var warn by remember { mutableStateOf(false) }
    fun start() {
        if (system == null) return p.notify(S.unavailable)
        runCatching { system.startBackgroundSync(activity, p.feature.allowRoot) }
            .onFailure { p.notify(S.service_error) }
    }
    val notification = rememberLauncherForActivityResult(RequestPermission()) { allowed ->
        if (!allowed) p.notify(S.notification_denied)
        start()
    }
    fun enable() {
        if (Build.VERSION.SDK_INT >= 33 && activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
            != PackageManager.PERMISSION_GRANTED) notification.launch(Manifest.permission.POST_NOTIFICATIONS)
        else start()
    }
    val gallery = rememberLauncherForActivityResult(RequestMultiplePermissions()) {
        p.refresh++
        when (system?.photoAccess(activity)) {
            PhotoAccess.FULL, PhotoAccess.ROOT_DIRECT -> p.saveFeatures(p.feature.copy(screenshotUpload = true))
            PhotoAccess.PARTIAL -> p.notify(S.photos_partial)
            else -> p.notify(S.photos_denied)
        }
    }
    val sms = rememberLauncherForActivityResult(RequestPermission()) { granted ->
        if (granted && p.feature.otpEnabled) p.saveFeatures(p.feature.copy(otpSmsFallback = true))
        else p.notify(S.sms_info)
    }
    fun access() {
        runCatching { checkNotNull(system).openNotificationListenerSettings(activity) }
            .onFailure { p.notify(S.unavailable) }
    }
    val enabled = system != null && !p.busy
    Group(S.background) {
        if (system == null) Hint(s(S.unavailable), Modifier.padding(14.dp), error = true)
        Toggle(S.auto_sync, caps.running, p.backend, enabled) {
            if (it) enable() else system?.stopBackgroundSync(activity)
        }
        Toggle(S.root, f.allowRoot, s(S.root_hint), enabled) { p.saveFeatures(f.copy(allowRoot = it)) }
        ArrowPreference(s(S.shizuku), summary = s(if (p.backend == "Shizuku") S.shizuku_ready else S.shizuku_hint),
            enabled = enabled, onClick = {
                p.notify(if (system?.requestShizukuPermission() == true) S.shizuku_requested else S.shizuku_hint)
            })
        Toggle(S.bg_images, f.backgroundImages, enabled = enabled) { p.saveFeatures(f.copy(backgroundImages = it)) }
        Toggle(S.bg_files, f.backgroundFiles, sizeLabel(f.backgroundFileMaxBytes), enabled) {
            p.saveFeatures(f.copy(backgroundFiles = it))
        }
        if (p.encrypted) Toggle(S.write_images, p.policy.e2eeAutoWriteImages, enabled = enabled) {
            if (it) warn = true else p.savePolicy(p.policy.copy(e2eeAutoWriteImages = false))
        }
    }
    if (warn) Confirm(s(S.write_images), s(S.write_warning), { warn = false }) {
        warn = false
        p.savePolicy(p.policy.copy(e2eeAutoWriteImages = true))
    }
    Group(S.screenshots) {
        Toggle(S.screenshot_upload, f.screenshotUpload, s(S.screenshot_hint), enabled) { checked ->
            if (!checked || photos == PhotoAccess.FULL || photos == PhotoAccess.ROOT_DIRECT)
                p.saveFeatures(f.copy(screenshotUpload = checked))
            else gallery.launch(when {
                Build.VERSION.SDK_INT >= 34 -> arrayOf(Manifest.permission.READ_MEDIA_IMAGES,
                    Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED)
                Build.VERSION.SDK_INT >= 33 -> arrayOf(Manifest.permission.READ_MEDIA_IMAGES)
                else -> arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
            })
        }
        if (photos == PhotoAccess.PARTIAL || (f.screenshotUpload && photos == PhotoAccess.DENIED))
            ArrowPreference(s(S.permissions), summary = s(if (photos == PhotoAccess.PARTIAL) S.photos_partial else S.photos_denied),
                onClick = p::permissions)
        if (f.screenshotUpload && photos == PhotoAccess.ROOT_DIRECT && caps.screenshotActive)
            Hint(s(S.photos_root), Modifier.padding(12.dp))
        if (f.screenshotUpload && !caps.running)
            ArrowPreference(s(S.auto_sync), summary = s(S.need_background), onClick = ::enable)
    }
    Group(S.otp) {
        Toggle(S.otp_enabled, f.otpEnabled, s(S.otp_info), enabled) { checked ->
            p.saveFeatures(f.copy(otpEnabled = checked, otpSmsFallback = false)) {
                if (checked && !listener) access()
            }
        }
        if (f.otpEnabled) {
            ArrowPreference(s(S.listener), summary = s(if (listener) S.ready else S.off), onClick = ::access)
            if ((f.allowRoot || p.backend == "Root") && !listener)
                ArrowPreference(s(S.root_listener), enabled = enabled, onClick = {
                    p.run(work = { system?.grantNotificationListenerViaRoot(activity) }) { p.notify(S.saved) }
                })
            Toggle(S.sms, f.otpSmsFallback, s(S.sms_info), enabled) {
                if (it) sms.launch(Manifest.permission.RECEIVE_SMS)
                else p.saveFeatures(f.copy(otpSmsFallback = false))
            }
            Toggle(S.otp_local, f.otpCopyLocal, s(S.sensitive), enabled) { p.saveFeatures(f.copy(otpCopyLocal = it)) }
            if (!p.encrypted) Toggle(S.otp_purge, f.otpAutoPurgeSecs == 60, enabled = enabled) {
                p.saveFeatures(f.copy(otpAutoPurgeSecs = if (it) 60 else 0))
            }
        }
    }
    Group(S.power) {
        MobileSettings(p)
        Toggle(S.gallery, !p.encrypted && f.autoSaveMedia, when {
            p.encrypted -> s(S.no_gallery)
            Build.VERSION.SDK_INT < 29 -> s(S.android_10)
            else -> null
        }, enabled && !p.encrypted && Build.VERSION.SDK_INT >= 29) { p.saveFeatures(f.copy(autoSaveMedia = it)) }
    }
}
