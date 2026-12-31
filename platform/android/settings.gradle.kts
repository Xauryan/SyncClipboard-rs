pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories { google(); mavenCentral() }
}
rootProject.name = "SyncClipboard"
include(":app", ":ui-main", ":quick-entry", ":system-integration", ":rust-bridge", ":push-fcm")
