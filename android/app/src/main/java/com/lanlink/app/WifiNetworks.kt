package com.lanlink.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkAddress
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.util.Log
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket

private const val TAG = "LanLink"

/**
 * Только реальный Wi-Fi. VPN/tun/cellular намеренно не используются:
 * discovery и control-соединение должны идти в домашнюю LAN, а не в туннель.
 */
class WifiNetworks(context: Context) {
    private val manager =
        context.applicationContext.getSystemService(ConnectivityManager::class.java)

    fun active(): Network? {
        val default = try {
            manager.activeNetwork
        } catch (_: Exception) {
            null
        }
        if (default != null && isWifiNetwork(default)) {
            return default
        }
        val networks = try {
            manager.allNetworks
        } catch (_: Exception) {
            return null
        }
        return networks.firstOrNull(::isWifiNetwork)
    }

    fun isWifiNetwork(network: Network): Boolean {
        val capabilities = try {
            manager.getNetworkCapabilities(network)
        } catch (_: Exception) {
            null
        } ?: return false
        return capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) &&
            !capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN) &&
            capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
    }

    fun linkProperties(network: Network): LinkProperties? {
        return try {
            manager.getLinkProperties(network)
        } catch (_: Exception) {
            null
        }
    }

    fun bind(socket: DatagramSocket, network: Network? = active()): Boolean {
        network ?: return false
        return try {
            network.bindSocket(socket)
            true
        } catch (error: Exception) {
            // Non-bypassable VPN может запретить явный bind к Wi-Fi (EPERM).
            // Для LAN-адресов маршрут и так идёт через wlan0; фиксируем source IPv4.
            Log.w(TAG, "Network.bindSocket(UDP) failed: ${error.message}; using Wi-Fi source")
            bindLocal(socket, network)
        }
    }

    fun bind(socket: Socket, network: Network? = active()): Boolean {
        network ?: return false
        return try {
            network.bindSocket(socket)
            true
        } catch (error: Exception) {
            Log.w(TAG, "Network.bindSocket(TCP) failed: ${error.message}; using Wi-Fi source")
            bindLocal(socket, network)
        }
    }

    private fun bindLocal(socket: DatagramSocket, network: Network): Boolean {
        val local = localIpv4(network) ?: return false
        return try {
            socket.bind(InetSocketAddress(local, 0))
            Log.i(TAG, "socket bound to Wi-Fi source $local")
            true
        } catch (error: Exception) {
            Log.w(TAG, "Wi-Fi source bind (UDP) failed: ${error.message}")
            false
        }
    }

    private fun bindLocal(socket: Socket, network: Network): Boolean {
        val local = localIpv4(network) ?: return false
        return try {
            socket.bind(InetSocketAddress(local, 0))
            Log.i(TAG, "socket bound to Wi-Fi source $local")
            true
        } catch (error: Exception) {
            Log.w(TAG, "Wi-Fi source bind (TCP) failed: ${error.message}")
            false
        }
    }

    private fun localIpv4(network: Network): Inet4Address? {
        val properties = linkProperties(network) ?: return null
        return properties.linkAddresses
            .asSequence()
            .map { it.address }
            .filterIsInstance<Inet4Address>()
            .firstOrNull { !it.isLoopbackAddress && !it.isLinkLocalAddress }
    }

    fun isOnWifiSubnet(host: String): Boolean {
        val network = active() ?: return false
        val properties = linkProperties(network) ?: return false
        val address = try {
            InetAddress.getByName(host)
        } catch (_: Exception) {
            return false
        }
        if (address !is Inet4Address) {
            return false
        }
        return properties.linkAddresses.any { linkAddress ->
            sameSubnet(address, linkAddress)
        }
    }

    fun broadcastTargets(network: Network): Set<InetAddress> {
        val targets = LinkedHashSet<InetAddress>()
        try {
            targets.add(InetAddress.getByName("255.255.255.255"))
        } catch (_: Exception) {
        }
        val properties = linkProperties(network) ?: return targets
        for (linkAddress in properties.linkAddresses) {
            addBroadcast(linkAddress, targets)
        }
        return targets
    }

    /**
     * NetworkCallback нужен, чтобы не крутить TCP-реконнекты, когда Wi-Fi нет.
     * Возвращает null, если система не дала зарегистрировать callback.
     */
    fun register(onChanged: () -> Unit): ConnectivityManager.NetworkCallback? {
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = onChanged()

            override fun onLost(network: Network) = onChanged()

            override fun onCapabilitiesChanged(
                network: Network,
                networkCapabilities: NetworkCapabilities
            ) = onChanged()
        }
        return try {
            manager.registerNetworkCallback(request, callback)
            callback
        } catch (_: Exception) {
            null
        }
    }

    fun unregister(callback: ConnectivityManager.NetworkCallback) {
        try {
            manager.unregisterNetworkCallback(callback)
        } catch (_: Exception) {
        }
    }

    private fun sameSubnet(address: Inet4Address, linkAddress: LinkAddress): Boolean {
        val link = linkAddress.address
        if (link !is Inet4Address) {
            return false
        }
        val prefix = linkAddress.prefixLength
        if (prefix !in 1..30) {
            return false
        }
        val mask = -1 shl (32 - prefix)
        return (toInt(address) and mask) == (toInt(link) and mask)
    }

    private fun addBroadcast(linkAddress: LinkAddress, targets: MutableSet<InetAddress>) {
        val address = linkAddress.address
        if (address !is Inet4Address || address.isLoopbackAddress || address.isLinkLocalAddress) {
            return
        }
        val prefix = linkAddress.prefixLength
        if (prefix !in 1..30) {
            return
        }
        try {
            val mask = -1 shl (32 - prefix)
            val broadcast = toInt(address) or mask.inv()
            targets.add(
                InetAddress.getByAddress(
                    byteArrayOf(
                        ((broadcast ushr 24) and 0xFF).toByte(),
                        ((broadcast ushr 16) and 0xFF).toByte(),
                        ((broadcast ushr 8) and 0xFF).toByte(),
                        (broadcast and 0xFF).toByte()
                    )
                )
            )
        } catch (_: Exception) {
        }
    }

    private fun toInt(address: Inet4Address): Int {
        val bytes = address.address
        return ((bytes[0].toInt() and 0xFF) shl 24) or
            ((bytes[1].toInt() and 0xFF) shl 16) or
            ((bytes[2].toInt() and 0xFF) shl 8) or
            (bytes[3].toInt() and 0xFF)
    }
}
