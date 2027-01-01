plugins {
    id("com.android.library")
}
android {
    buildFeatures { aidl = true }
    namespace = "dev.syncclip.systemintegration"
    compileSdk = 36
    defaultConfig {
        minSdk = 28
        consumerProguardFiles("consumer-rules.pro")
    }
}
dependencies {
    implementation(project(":rust-bridge"))
    testImplementation("junit:junit:4.13.2")
    implementation("dev.rikka.shizuku:api:13.1.5")
    implementation("dev.rikka.shizuku:provider:13.1.5")
}
