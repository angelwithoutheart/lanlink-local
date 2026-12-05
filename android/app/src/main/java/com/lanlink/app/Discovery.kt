package com.lanlink.app

import org.json.JSONObject
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InterfaceAddress
import java.net.NetworkInterface
import java.net.SocketTimeoutException
import java.util.Collections

data class PcAnnounce(
    val pcId: String,
    val name: String,
    val host: String,
    val port: Int,
    val pairingOpen: Boolean
)

object Discovery {
    private const val DISCOVERY_PORT = 47820

    fun scan(deviceId: String, deviceName: String, timeoutMs: Long = 2000): List<PcAnnounce> {
        val nonce = LanLinkProtocol.randomB64(16)
        val request = JSONObject()
            .put("v", 1)
            .put("t", "discover")
            .put("device_id", deviceId)
            .put("name", deviceName)
            .put("nonce", nonce)
            .put("proto", 1)
            .toString()
            .toByteArray(Charsets.UTF_8)
        val results = LinkedHashMap<String, PcAnnounce>()
        val deadline = System.nanoTime() + timeoutMs * 1_000_000L

        DatagramSocket().use { socket ->
            socket.broadcast = true
            for (target in broadcastTargets()) {
                try {
                    socket.send(DatagramPacket(request, request.size, target, DISCOVERY_PORT))
                } catch (_: IOException) {
                }
            }

            val buffer = ByteArray(2048)
            while (System.nanoTime() < deadline) {
                val remainingMs = ((deadline - System.nanoTime()) / 1_000_000L).coerceAtLeast(1L)
                socket.soTimeout = remainingMs.coerceAtMost(300L).toInt()
                val packet = DatagramPacket(buffer, buffer.size)
                try {
                    socket.receive(packet)
                } catch (_: SocketTimeoutException) {
                    continue
                }
                val announce = parseAnnounce(packet, nonce) ?: continue
                val previous = results[announce.pcId]
                if (previous == null || (announce.pairingOpen && !previous.pairingOpen)) {
                    results[announce.pcId] = announce
                }
            }
        }
        return results.values.sortedBy { it.name.lowercase() }
    }

    private fun parseAnnounce(packet: DatagramPacket, nonce: String): PcAnnounce? {
        return try {
            val json = JSONObject(String(packet.data, 0, packet.length, Charsets.UTF_8))
            if (json.optInt("v") != 1 || json.optString("t") != "announce") {
                return null
            }
            if (json.optString("nonce") != nonce) {
                return null
            }
            val pcId = json.optString("pc_id")
            val host = packet.address?.hostAddress
            if (pcId.isEmpty() || host.isNullOrEmpty()) {
                return null
            }
            val name = json.optString("name").ifEmpty { json.optString("pc_name", "Компьютер") }
            val port = json.optInt("link_port", 47822)
            PcAnnounce(pcId, name, host, port, json.optBoolean("pairing_open", false))
        } catch (_: Exception) {
            null
        }
    }

    private fun broadcastTargets(): Set<InetAddress> {
        val targets = LinkedHashSet<InetAddress>()
        try {
            targets.add(InetAddress.getByName("255.255.255.255"))
        } catch (_: Exception) {
        }
        try {
            // Host loopback from the standard Android emulator.
            targets.add(InetAddress.getByName("10.0.2.2"))
        } catch (_: Exception) {
        }
        try {
            val interfaces = Collections.list(NetworkInterface.getNetworkInterfaces())
            for (networkInterface in interfaces) {
                if (!networkInterface.isUp || networkInterface.isLoopback) {
                    continue
                }
                val name = networkInterface.name.lowercase()
                if (VIRTUAL_PREFIXES.any { name.startsWith(it) }) {
                    continue
                }
                for (interfaceAddress in networkInterface.interfaceAddresses) {
                    addBroadcast(interfaceAddress, targets)
                }
            }
        } catch (_: Exception) {
        }
        return targets
    }

    private fun addBroadcast(interfaceAddress: InterfaceAddress, targets: MutableSet<InetAddress>) {
        val address = interfaceAddress.address
        if (address !is Inet4Address || address.isLoopbackAddress || address.isLinkLocalAddress) {
            return
        }
        val prefix = interfaceAddress.networkPrefixLength.toInt()
        if (prefix !in 1..30) {
            return
        }
        try {
            val bytes = address.address
            val ip = ((bytes[0].toInt() and 0xFF) shl 24) or
                ((bytes[1].toInt() and 0xFF) shl 16) or
                ((bytes[2].toInt() and 0xFF) shl 8) or
                (bytes[3].toInt() and 0xFF)
            val mask = -1 shl (32 - prefix)
            val broadcast = ip or mask.inv()
            val target = InetAddress.getByAddress(
                byteArrayOf(
                    ((broadcast ushr 24) and 0xFF).toByte(),
                    ((broadcast ushr 16) and 0xFF).toByte(),
                    ((broadcast ushr 8) and 0xFF).toByte(),
                    (broadcast and 0xFF).toByte()
                )
            )
            targets.add(target)
        } catch (_: Exception) {
        }
    }

    private val VIRTUAL_PREFIXES = listOf("tun", "rmnet", "ccmni", "p2p", "dummy", "v4-")
}
