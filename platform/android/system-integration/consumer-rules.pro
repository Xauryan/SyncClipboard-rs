# Invoked by name by app_process and the Shizuku manager.
-keep class dev.syncclip.ClipHelper { public static void main(java.lang.String[]); }
-keep class dev.syncclip.ShizukuListener { *; }
-keep class dev.syncclip.IClip** { *; }
# Stable component names for settings, notification access and PackageManager.
-keep class dev.syncclip.OtpNotificationListenerService { *; }
-keep class dev.syncclip.SmsOtpReceiver { *; }
-keep class dev.syncclip.SyncForegroundService { *; }
