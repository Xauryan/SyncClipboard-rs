package dev.syncclip

/** Implemented by the host Application. No messaging SDK is loaded by the
 * history panel or quick entries. Configure only from authenticated results. */
interface PushProvider {
    fun configurePush(server: String, options: PushOptions?, report: (String) -> Unit)
}

data class PushOptions(val projectId: String, val applicationId: String, val apiKey: String, val gcmSenderId: String) {
    fun complete() = listOf(projectId, applicationId, apiKey, gcmSenderId).all { it.isNotBlank() }
}
