plugins { id("com.android.library") }
android {
    namespace = "dev.syncclip.push"
    compileSdk = 36
    defaultConfig { minSdk = 28 }
}
dependencies {
    implementation(project(":rust-bridge"))
    implementation("com.google.firebase:firebase-messaging:24.1.2") {
        exclude(group = "com.google.firebase", module = "firebase-analytics")
        for (suffix in listOf("", "-api", "-base", "-impl", "-sdk", "-sdk-api")) {
            exclude(group = "com.google.android.gms", module = "play-services-measurement$suffix")
        }
    }
    testImplementation("junit:junit:4.13.2")
}

tasks.register("verifyIsolation") {
    doLast {
        val runtime = configurations.getByName("releaseRuntimeClasspath")
        check(runtime.incoming.resolutionResult.allComponents.none {
            val id = it.moduleVersion ?: return@none false
            id.group.startsWith("androidx.compose") || id.name.endsWith("-compose") ||
                id.name.startsWith("firebase-analytics") || id.name.startsWith("play-services-measurement")
        }) { "Unexpected UI or analytics dependency in push-fcm" }
    }
}
