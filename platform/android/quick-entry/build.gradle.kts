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
}
tasks.register("verifyNoCompose") {
    doLast {
        for (variant in listOf("debug", "release")) for (scope in listOf("Compile", "Runtime")) {
            val path = configurations.getByName("${variant}${scope}Classpath")
            path.incoming.resolutionResult.allComponents.forEach {
                val id = it.moduleVersion ?: return@forEach
                check(!id.group.startsWith("androidx.compose") && !id.name.endsWith("-compose") &&
                    !id.group.startsWith("top.yukonga.miuix") &&
                    id.name !in setOf("ui-main", "push-fcm", "firebase-messaging")
                ) { "Unexpected dependency in quick-entry ${path.name}: $id" }
            }
        }
    }
}
