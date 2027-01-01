plugins { id("com.android.application") }

android {
    namespace = "dev.syncclip"
    // MIUIX 0.9.3 AAR metadata requires API 37. Runtime behavior stays on target 36.
    compileSdk = 37
    defaultConfig {
        applicationId = "dev.syncclip"
        minSdk = 28
        targetSdk = 36
        versionCode = 3
        versionName = "1.2.0"
        ndk { abiFilters += "arm64-v8a" }
    }
    packaging { jniLibs.useLegacyPackaging = false }
    bundle.language.enableSplit = false

    val signingEnv = mapOf(
        "ANDROID_KEYSTORE_PATH" to providers.environmentVariable("ANDROID_KEYSTORE_PATH").orNull,
        "ANDROID_KEYSTORE_PASSWORD" to providers.environmentVariable("ANDROID_KEYSTORE_PASSWORD").orNull,
        "ANDROID_KEY_ALIAS" to providers.environmentVariable("ANDROID_KEY_ALIAS").orNull,
        "ANDROID_KEY_PASSWORD" to providers.environmentVariable("ANDROID_KEY_PASSWORD").orNull,
    )
    val present = signingEnv.mapNotNull { (k, v) -> v?.takeIf { it.isNotBlank() }?.let { k to it } }.toMap()
    val releaseSigning = when (present.size) {
        0 -> null
        signingEnv.size -> {
            val store = file(present.getValue("ANDROID_KEYSTORE_PATH"))
            check(store.isFile) { "ANDROID_KEYSTORE_PATH does not point to a file" }
            signingConfigs.create("release") {
                storeFile = store
                storePassword = present.getValue("ANDROID_KEYSTORE_PASSWORD")
                keyAlias = present.getValue("ANDROID_KEY_ALIAS")
                keyPassword = present.getValue("ANDROID_KEY_PASSWORD")
                enableV1Signing = true
                enableV2Signing = true
                enableV3Signing = true
            }
        }
        else -> error(
            "Incomplete Android signing configuration; missing: " +
                (signingEnv.keys - present.keys).sorted().joinToString(", ")
        )
    }

    buildTypes {
        release {
            signingConfig = releaseSigning
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
}
dependencies {
    implementation(project(":ui-main"))
    implementation(project(":quick-entry"))
    implementation(project(":system-integration"))
    implementation(project(":rust-bridge"))
    implementation(project(":push-fcm"))
}
