plugins {
    id("org.jetbrains.kotlin.plugin.compose")
    id("com.android.library")
}
android {
    buildFeatures { compose = true }
    namespace = "dev.syncclip.uimain"
    // MIUIX 0.9.3 AAR metadata requires API 37. Runtime behavior stays on target 36.
    compileSdk = 37
    defaultConfig { minSdk = 28 }
}
dependencies {
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20250517")
    implementation(project(":rust-bridge"))
    implementation("com.google.zxing:core:3.5.3")
    implementation(platform("androidx.compose:compose-bom:2026.05.00"))
    // The host binds the public ComponentActivity class without Compose on its compile classpath.
    api("androidx.activity:activity:1.13.0")
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.ui:ui")
    implementation("top.yukonga.miuix.kmp:miuix-ui-android:0.9.3")
    implementation("top.yukonga.miuix.kmp:miuix-preference-android:0.9.3")
    implementation("top.yukonga.miuix.kmp:miuix-icons-android:0.9.3")
}
