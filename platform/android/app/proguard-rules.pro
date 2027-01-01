-keep class dev.syncclip.Native { *; }
# app_process starts the helper by name. Match its entry point across helper renames.
-keepclasseswithmembers class dev.syncclip.*Helper { public static void main(java.lang.String[]); }
-keep class dev.syncclip.ShizukuListener { *; }
-keep class dev.syncclip.IClip** { *; }
