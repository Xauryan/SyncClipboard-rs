plugins {
    id("org.jetbrains.kotlin.plugin.compose")
    id("com.android.library")
}
android {
    buildFeatures { compose = true }
    namespace = "dev.syncclip.uimain"
    compileSdk = 36
    defaultConfig { minSdk = 28 }
}
dependencies {
    testImplementation("junit:junit:4.13.2")
    implementation(project(":rust-bridge"))
    implementation("com.google.zxing:core:3.5.3")
    implementation(project(":system-integration"))
    implementation(platform("androidx.compose:compose-bom:2025.10.01"))
    implementation("androidx.activity:activity-compose:1.11.0")
    implementation("androidx.compose.material3:material3")
}
