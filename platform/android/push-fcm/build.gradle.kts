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
        for (variant in listOf("debug", "release")) for (scope in listOf("Compile", "Runtime")) {
            val path = configurations.getByName("${variant}${scope}Classpath")
            path.incoming.resolutionResult.allComponents.forEach {
                val id = it.moduleVersion ?: return@forEach
                check(!id.group.startsWith("androidx.compose") && !id.name.endsWith("-compose") &&
                    !id.group.startsWith("top.yukonga.miuix") && id.name != "ui-main" &&
                    !id.name.startsWith("firebase-analytics") && !id.name.startsWith("play-services-measurement")
                ) { "Unexpected dependency in push-fcm ${path.name}: $id" }
            }
        }
    }
}
