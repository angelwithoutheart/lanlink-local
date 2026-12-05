package com.lanlink.app

import android.util.Log
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket

data class RemoteTask(val taskId: String, val kind: String, val payload: JSONObject)

data class MonitorInfo(
    val id: String,
    val label: String,
    val width: Int,
    val height: Int,
    val primary: Boolean
)

data class PairResult(val pcId: String, val pcName: String, val token: String)

class LinkClient(
    private val prefs: Prefs,
    private val deviceId: String,
    private val deviceName: String,
    private val listener: Listener
) {
    interface Listener {
        fun onStatus(text: String)
        fun onConnected(pcName: String)
        fun onDisconnected()
        fun onMonitors(monitors: List<MonitorInfo>, selectedId: String?)
        fun onTask(task: RemoteTask): Boolean
        fun onFatal(message: String)
    }

    private class Session(
        val input: DataInputStream,
        val output: DataOutputStream,
        val pcName: String
    )

    @Volatile
    private var running = true

    @Volatile
    private var socket: Socket? = null

    fun stop() {
        running = false
        try {
            socket?.close()
        } catch (_: IOException) {
        }
    }

    fun runBlocking() {
        if (!prefs.isPaired) {
            listener.onFatal("Сначала сопрягите телефон с компьютером.")
            return
        }
        var backoff = 2_000L
        while (running) {
            try {
                listener.onStatus("Поиск компьютера…")
                val session = connect()
                backoff = 2_000L
                listener.onConnected(session.pcName)
                readLoop(session)
                if (running) {
                    listener.onDisconnected()
                }
            } catch (error: LinkException) {
                Log.w(TAG, "link fatal: ${error.code}", error)
                if (running) {
                    listener.onFatal(fatalMessage(error))
                }
                running = false
            } catch (error: InterruptedException) {
                break
            } catch (error: Exception) {
                Log.w(TAG, "link disconnected", error)
                if (running) {
                    prefs.host = null
                    listener.onDisconnected()
                }
            } finally {
                try {
                    socket?.close()
                } catch (_: IOException) {
                }
                socket = null
            }
            if (!running) {
                break
            }
            try {
                Thread.sleep(backoff)
            } catch (_: InterruptedException) {
                break
            }
            backoff = (backoff * 2).coerceAtMost(15_000L)
        }
    }

    private fun connect(): Session {
        val endpoint = resolveEndpoint() ?: throw IOException("Компьютер не найден")
        listener.onStatus("Подключение к ${prefs.pcName ?: endpoint.first}…")
        val raw = Socket()
        socket = raw
        raw.connect(InetSocketAddress(endpoint.first, endpoint.second), 5_000)
        raw.tcpNoDelay = true
        raw.soTimeout = 90_000
        val input = DataInputStream(BufferedInputStream(raw.getInputStream()))
        val output = DataOutputStream(BufferedOutputStream(raw.getOutputStream()))

        val hello = LanLinkProtocol.readFrame(input)
        LanLinkProtocol.errorFrom(hello)?.let { throw it }
        if (hello.optString("t") != "hello") {
            throw LinkException("bad_message", "Некорректный ответ компьютера")
        }
        val pcId = hello.optString("pc_id")
        val serverNonce = hello.optString("server_nonce")
        if (pcId.isEmpty() || serverNonce.isEmpty()) {
            throw LinkException("bad_message", "В hello нет данных компьютера")
        }
        val savedPcId = prefs.pcId
        if (!savedPcId.isNullOrEmpty() && savedPcId != pcId) {
            throw LinkException("not_paired", "На этом адресе другой компьютер")
        }
        val token = prefs.token ?: throw LinkException("not_paired", "Нет токена сопряжения")
        val tokenBytes = try {
            LanLinkProtocol.b64Decode(token)
        } catch (error: Exception) {
            throw LinkException("not_paired", "Повреждён токен сопряжения")
        }
        val clientNonce = LanLinkProtocol.randomB64(32)
        val clientMessage =
            "lanlink.auth.client.v1|$pcId|$serverNonce|$clientNonce|$deviceId"
        val auth = JSONObject()
            .put("v", 1)
            .put("t", "auth")
            .put("device_id", deviceId)
            .put("client_nonce", clientNonce)
            .put("proof", LanLinkProtocol.b64(LanLinkProtocol.hmac(tokenBytes, clientMessage)))
            .put("app_version", APP_VERSION)
        LanLinkProtocol.writeFrame(output, auth)
        val response = LanLinkProtocol.readFrame(input)
        LanLinkProtocol.errorFrom(response)?.let { throw it }
        if (response.optString("t") != "auth_ok") {
            throw LinkException("bad_message", "Компьютер не подтвердил вход")
        }
        val sessionId = response.optString("session_id")
        val serverProof = response.optString("server_proof")
        val serverMessage =
            "lanlink.auth.server.v1|$pcId|$serverNonce|$clientNonce|$sessionId"
        if (sessionId.isEmpty() || !LanLinkProtocol.verify(tokenBytes, serverMessage, serverProof)) {
            throw LinkException("bad_server_proof", "Компьютер не подтвердил подлинность")
        }

        val pcName = hello.optString("pc_name").ifEmpty { prefs.pcName ?: "Компьютер" }
        prefs.pcId = pcId
        prefs.pcName = pcName
        prefs.host = endpoint.first
        prefs.port = endpoint.second

        LanLinkProtocol.writeFrame(
            output,
            JSONObject()
                .put("v", 1)
                .put("t", "list_monitors")
                .put("request_id", LanLinkProtocol.randomB64(8))
        )
        return Session(input, output, pcName)
    }

    private fun resolveEndpoint(): Pair<String, Int>? {
        val savedHost = prefs.host
        if (!savedHost.isNullOrEmpty()) {
            return savedHost to prefs.port
        }
        listener.onStatus("Поиск компьютера в локальной сети…")
        val found = Discovery.scan(deviceId, deviceName, 2_200)
        val match = found.firstOrNull { it.pcId == prefs.pcId } ?: return null
        prefs.host = match.host
        prefs.port = match.port
        return match.host to match.port
    }

    private fun readLoop(session: Session) {
        while (running) {
            val message = LanLinkProtocol.readFrame(session.input)
            when (message.optString("t")) {
                "ping" -> {
                    LanLinkProtocol.writeFrame(
                        session.output,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "pong")
                            .put("id", message.optString("id"))
                    )
                }
                "task" -> {
                    val task = RemoteTask(
                        taskId = message.optString("task_id"),
                        kind = message.optString("kind"),
                        payload = message.optJSONObject("payload") ?: JSONObject()
                    )
                    val accepted = listener.onTask(task)
                    LanLinkProtocol.writeFrame(
                        session.output,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "task_ack")
                            .put("task_id", task.taskId)
                            .put("accepted", accepted)
                    )
                }
                "monitors_list" -> {
                    val monitors = mutableListOf<MonitorInfo>()
                    val array = message.optJSONArray("monitors")
                    if (array != null) {
                        for (index in 0 until array.length()) {
                            val item = array.optJSONObject(index) ?: continue
                            val id = item.optString("id")
                            if (id.isEmpty()) {
                                continue
                            }
                            monitors.add(
                                MonitorInfo(
                                    id = id,
                                    label = item.optString("label").ifEmpty { id },
                                    width = item.optInt("width"),
                                    height = item.optInt("height"),
                                    primary = item.optBoolean("primary", false)
                                )
                            )
                        }
                    }
                    val selected = if (message.isNull("selected_monitor_id")) {
                        null
                    } else {
                        message.optString("selected_monitor_id").ifEmpty { null }
                    }
                    listener.onMonitors(monitors, selected)
                }
                "error" -> {
                    val code = message.optString("code")
                    val text = message.optString("message")
                    Log.w(TAG, "server error $code: $text")
                    if (code == "unauthorized" || code == "not_paired") {
                        throw LinkException(code, text)
                    }
                }
                "pong" -> Unit
                else -> Unit
            }
        }
    }

    private fun fatalMessage(error: LinkException): String {
        return when (error.code) {
            "not_paired" -> "Компьютер не узнал телефон. Сопрягите его заново."
            "unauthorized" -> "Сессия больше не действует. Сопрягите телефон заново."
            "bad_server_proof" -> "Не удалось проверить подлинность компьютера."
            else -> "Ошибка связи: ${error.message}"
        }
    }

    companion object {
        private const val TAG = "LanLink"
        const val APP_VERSION = "0.1.0"

        fun pair(
            host: String,
            port: Int,
            code: String,
            deviceId: String,
            deviceName: String
        ): PairResult {
            Socket().use { socket ->
                socket.connect(InetSocketAddress(host, port), 5_000)
                socket.soTimeout = 6_000
                socket.tcpNoDelay = true
                val input = DataInputStream(BufferedInputStream(socket.getInputStream()))
                val output = DataOutputStream(BufferedOutputStream(socket.getOutputStream()))
                val hello = LanLinkProtocol.readFrame(input)
                LanLinkProtocol.errorFrom(hello)?.let { throw it }
                if (hello.optString("t") != "hello") {
                    throw LinkException("bad_message", "Некорректный hello")
                }
                val request = JSONObject()
                    .put("v", 1)
                    .put("t", "pair_request")
                    .put("device_id", deviceId)
                    .put("device_name", deviceName)
                    .put("client_nonce", LanLinkProtocol.randomB64(32))
                    .put("code", code)
                    .put("app_version", APP_VERSION)
                LanLinkProtocol.writeFrame(output, request)
                val response = LanLinkProtocol.readFrame(input)
                LanLinkProtocol.errorFrom(response)?.let { throw it }
                if (response.optString("t") != "pair_ok") {
                    throw LinkException("bad_message", "Компьютер не подтвердил сопряжение")
                }
                val pcId = response.optString("pc_id")
                val token = response.optString("token")
                if (pcId.isEmpty() || token.isEmpty()) {
                    throw LinkException("bad_message", "Пустой ответ сопряжения")
                }
                val pcName = response.optString("pc_name").ifEmpty { "Компьютер" }
                return PairResult(pcId, pcName, token)
            }
        }
    }
}
