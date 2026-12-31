plugins {
    id("com.android.library")
}
android {
    namespace = "dev.syncclip.quickentry"
    compileSdk = 36
    defaultConfig { minSdk = 28 }
}
dependencies {
    testImplementation("junit:junit:4.13.2")
    implementation(project(":rust-bridge"))
    implementation(project(":system-integration"))
}
tasks.register("verifyNoCompose") {
    doLast {
        val runtime = configurations.getByName("releaseRuntimeClasspath")
        check(runtime.incoming.resolutionResult.allComponents.none {
            it.moduleVersion?.group?.startsWith("androidx.compose") == true ||
                it.moduleVersion?.name?.endsWith("-compose") == true ||
                it.moduleVersion?.name in setOf("push-fcm", "firebase-messaging")
        }) { "UI or messaging dependency leaked into quick-entry" }
    }
}
