package dev.syncclip

import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Handler
import android.os.Looper
import java.net.Inet6Address
import java.net.InetAddress

internal fun authority(address: InetAddress, port: Int): String? {
    if (port !in 1..65535 || address.isAnyLocalAddress || address.isLoopbackAddress || address.isMulticastAddress) return null
    val host = address.hostAddress ?: return null
    if (address !is Inet6Address) return "$host:$port"
    return if (address.isLinkLocalAddress) null else "[${host.substringBefore('%')}]:$port"
}

// Resolve one instance at a time for API 28. Only addresses are presented.
// No TXT record or advertised name is trusted as a credential.
@Suppress("DEPRECATION")
internal class Discovery(
    private val nsd: NsdManager,
    private val update: (List<String>) -> Unit,
    private val failed: () -> Unit
) : NsdManager.DiscoveryListener {
    private val main = Handler(Looper.getMainLooper())
    private val found = linkedMapOf<String, NsdServiceInfo>()
    private val resolved = mutableMapOf<String, String>()
    private val queue = ArrayDeque<NsdServiceInfo>()
    private var resolving = false
    private var closed = false
    fun start() {
        runCatching { nsd.discoverServices("_syncclip._tcp.", NsdManager.PROTOCOL_DNS_SD, this) }
            .onFailure { failed() }
    }
    fun close() {
        closed = true
        runCatching { nsd.stopServiceDiscovery(this) }
    }
    override fun onServiceFound(service: NsdServiceInfo) {
        main.post {
            if (closed || found.containsKey(service.serviceName)) return@post
            found[service.serviceName] = service
            queue.addLast(service)
            next()
        }
    }
    override fun onServiceLost(service: NsdServiceInfo) {
        main.post {
            if (!closed) {
                found.remove(service.serviceName)
                resolved.remove(service.serviceName)
                update(resolved.values.distinct())
            }
        }
    }
    private fun next() {
        if (closed || resolving || queue.isEmpty()) return
        val item = queue.removeFirst()
        resolving = true
        val listener = object : NsdManager.ResolveListener {
            private fun finish(address: String?) {
                main.post {
                    if (closed) return@post
                    if (address != null && found[item.serviceName] === item) {
                        resolved[item.serviceName] = address
                        update(resolved.values.distinct())
                    }
                    resolving = false
                    next()
                }
            }
            override fun onResolveFailed(info: NsdServiceInfo, error: Int) = finish(null)
            override fun onServiceResolved(info: NsdServiceInfo) = finish(info.host?.let { authority(it, info.port) })
        }
        runCatching { nsd.resolveService(item, listener) }.onFailure { listener.onResolveFailed(item, -1) }
    }
    override fun onStartDiscoveryFailed(type: String, error: Int) { main.post { if (!closed) failed() } }
    override fun onDiscoveryStarted(type: String) = Unit
    override fun onDiscoveryStopped(type: String) = Unit
    override fun onStopDiscoveryFailed(type: String, error: Int) = Unit
}
