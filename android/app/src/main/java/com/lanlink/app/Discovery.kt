package com.lanlink.app

import android.content.Context
import android.util.Log
import org.json.JSONObject
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.SocketTimeoutException

private const val TAG = "LanLink"

data class PcAnnounce(
    val pcId: String,
    val name: String,
    val host: String,
    val port: Int,
    val pairingOpen: Boolean
)

object Discovery {
    private const val DISCOVERY_PORT = 47820

    /**
     * Шлёт discover только через активный Wi-Fi (LinkProperties).
     * Без Wi-Fi возвращает пустой список, не пытаясь ходить через cellular/VPN.
     */
    fun scan(
        context: Context,
        deviceId: String,
        deviceName: String,
        timeoutMs: Long = 2000
    ): List<PcAnnounce> {
        val wifi = WifiNetworks(context)
        val network = wifi.active()
        if (network == null) {
            Log.w(TAG, "discovery: active Wi-Fi network not found")
            return emptyList()
        }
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

        // null = не биндиться в конструкторе: Network.bindSocket и fallback
        // должны сами выбрать локальный адрес/порт.
        val socket = try {
            DatagramSocket(null as java.net.SocketAddress?)
        } catch (error: Exception) {
            Log.w(TAG, "discovery: cannot create UDP socket: ${error.message}")
            return emptyList()
        }
        socket.use { socket ->
            if (!wifi.bind(socket, network)) {
                Log.w(TAG, "discovery: could not bind UDP socket to Wi-Fi")
                return emptyList()
            }
            socket.broadcast = true
            val targets = wifi.broadcastTargets(network)
            for (target in targets) {
                try {
                    socket.send(DatagramPacket(request, request.size, target, DISCOVERY_PORT))
                } catch (error: IOException) {
                    Log.w(TAG, "discovery: send to $target failed: ${error.message}")
                }
            }
            Log.i(TAG, "discovery: sent to $targets")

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
        Log.i(TAG, "discovery: ${results.size} computer(s) answered")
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
}
