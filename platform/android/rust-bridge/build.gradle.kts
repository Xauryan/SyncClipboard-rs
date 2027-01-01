plugins {
    id("com.android.library")
}
android {
    namespace = "dev.syncclip.rustbridge"
    compileSdk = 36
    defaultConfig { minSdk = 28 }
}
dependencies {
    implementation("androidx.core:core-ktx:1.17.0")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20250517")
}
