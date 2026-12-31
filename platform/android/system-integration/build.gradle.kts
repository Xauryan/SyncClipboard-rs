plugins {
    id("com.android.library")
}
android {
    buildFeatures { aidl = true }
    namespace = "dev.syncclip.systemintegration"
    compileSdk = 36
    defaultConfig { minSdk = 28 }
}
dependencies {
    implementation(project(":rust-bridge"))
    implementation("dev.rikka.shizuku:api:13.1.5")
    implementation("dev.rikka.shizuku:provider:13.1.5")
}
