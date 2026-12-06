package com.lanlink.app

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.Network
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

data class RemoteTask(val taskId: String, val kind: String, val payload: JSONObject)

data class FileUploadResult(val uploaded: Int, val failed: Int, val lastError: String?)

data class MonitorInfo(
    val id: String,
    val label: String,
    val width: Int,
    val height: Int,
    val primary: Boolean
)

data class PairResult(val pcId: String, val pcName: String, val token: String)

class LinkClient(
    context: Context,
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
        fun onBattery(battery: PhoneBattery)
        fun onTask(task: RemoteTask): Boolean
        fun onFatal(message: String)
        fun onStreamStart(start: StreamStart) {}
        fun onStreamStop(stop: StreamStop) {}
        fun onServerError(code: String, message: String) {}
        fun onClipboard(text: String) {}
        fun onFileOffer(offer: FileOffer) {}
    }

    private class Session(
        val input: DataInputStream,
        val output: DataOutputStream,
        val pcName: String,
        val pcAddress: String,
        val network: Network,
        val battery: PhoneBattery?
    )

    private val appContext = context.applicationContext
    private val wifi = WifiNetworks(appContext)

    @Volatile
    private var running = true

    @Volatile
    private var socket: Socket? = null

    @Volatile
    private var lastBattery: PhoneBattery? = null

    @Volatile
    private var sessionRef: Session? = null

    @Volatile
    private var currentStream: StreamStart? = null

    @Volatile
    private var monitorsCache: List<MonitorInfo> = emptyList()

    @Volatile
    private var selectedMonitorId: String? = null

    private val pendingFileReady = ConcurrentHashMap<String, CompletableFuture<JSONObject>>()
    private val uploadLock = Any()

    /** All commands are written off the UI thread; a single executor keeps
     *  message order stable (input events, stream commands). */
    private val outgoing = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "lanlink-writer").apply { isDaemon = true }
    }

    fun stop() {
        running = false
        closeSocket()
        outgoing.shutdownNow()
    }

    fun runBlocking() {
        active = this
        try {
            runLinkLoop()
        } finally {
            if (active === this) {
                active = null
            }
            closeSocket()
        }
    }

    private fun runLinkLoop() {
        if (!prefs.isPaired) {
            listener.onFatal("Сначала сопрягите телефон с компьютером.")
            return
        }
        var backoff = 2_000L
        while (running) {
            val network = awaitWifi() ?: break
            try {
                listener.onStatus("Поиск компьютера…")
                val session = connect(network)
                backoff = 2_000L
                listener.onConnected(session.pcName)
                lastBattery = session.battery
                session.battery?.let(listener::onBattery)
                readLoop(session)
                currentStream = null
                if (running) {
                    listener.onDisconnected()
                }
            } catch (error: LinkException) {
                Log.w(TAG, "link fatal: ${error.code}", error)
                currentStream = null
                if (running) {
                    listener.onFatal(fatalMessage(error))
                }
                running = false
            } catch (error: InterruptedException) {
                break
            } catch (error: Exception) {
                Log.w(TAG, "link disconnected", error)
                currentStream = null
                if (running) {
                    prefs.host = null
                    listener.onDisconnected()
                }
            } finally {
                closeSocket()
            }
            if (!running) {
                break
            }
            if (!sleepBackoff(backoff)) {
                break
            }
            backoff = (backoff * 2).coerceAtMost(15_000L)
        }
    }

    /**
     * Ожидание именно Wi-Fi. Пока сети нет, TCP-попыток нет вообще:
     * просыпаемся по NetworkCallback либо раз в 500 мс для проверки stop().
     */
    private fun awaitWifi(): Network? {
        wifi.active()?.let { return it }
        listener.onStatus("Нет Wi-Fi. Подключение приостановлено.")
        val events = LinkedBlockingQueue<Boolean>()
        val callback = wifi.register { events.offer(true) }
        try {
            while (running) {
                wifi.active()?.let { return it }
                events.poll(500, TimeUnit.MILLISECONDS)
            }
            return null
        } finally {
            callback?.let(wifi::unregister)
        }
    }

    private fun sleepBackoff(milliseconds: Long): Boolean {
        var remaining = milliseconds
        while (running && remaining > 0) {
            val slice = remaining.coerceAtMost(250L)
            try {
                Thread.sleep(slice)
            } catch (_: InterruptedException) {
                return false
            }
            remaining -= slice
        }
        return running
    }

    private fun connect(network: Network): Session {
        val endpoint = resolveEndpoint(network) ?: throw IOException("Компьютер не найден")
        listener.onStatus("Подключение к ${prefs.pcName ?: endpoint.first}…")
        return openSession(network, endpoint, requestMonitors = true)
    }

    private fun openSession(
        network: Network,
        endpoint: Pair<String, Int>,
        requestMonitors: Boolean
    ): Session {
        val raw = Socket()
        socket = raw
        if (!wifi.bind(raw, network)) {
            throw IOException("Не удалось использовать Wi-Fi")
        }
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

        val battery = PhoneBattery.read(appContext)
        if (battery != null) {
            LanLinkProtocol.writeFrame(output, batteryMessage(battery))
        }

        if (requestMonitors) {
            LanLinkProtocol.writeFrame(
                output,
                JSONObject()
                    .put("v", 1)
                    .put("t", "list_monitors")
                    .put("request_id", LanLinkProtocol.randomB64(8))
            )
        }
        val pcAddress = raw.inetAddress?.hostAddress ?: endpoint.first
        val session = Session(input, output, pcName, pcAddress, network, battery)
        sessionRef = session
        return session
    }

    private fun resolveEndpoint(network: Network): Pair<String, Int>? {
        val savedHost = prefs.host
        if (!savedHost.isNullOrEmpty() && wifi.isOnWifiSubnet(savedHost)) {
            return savedHost to prefs.port
        }
        if (!savedHost.isNullOrEmpty()) {
            prefs.host = null
        }
        listener.onStatus("Поиск компьютера в локальной сети…")
        val found = Discovery.scan(appContext, deviceId, deviceName, 2_200)
        val match = found.firstOrNull { it.pcId == prefs.pcId } ?: return null
        prefs.host = match.host
        prefs.port = match.port
        return match.host to match.port
    }

    /**
     * Разовый коннект для ShareActivity: auth → handoff_to_pc → handoff_result.
     * Не запускает сервис и не держит фоновое соединение.
     */
    fun sendHandoffOnce(url: String, timeoutMs: Long = 12_000L): Boolean {
        if (!prefs.isPaired) {
            throw LinkException("not_paired", "Сначала сопрягите телефон с компьютером")
        }
        val network = wifi.active()
            ?: throw LinkException("no_wifi", "Нет подключения к Wi-Fi")
        val endpoint = resolveEndpoint(network)
            ?: throw LinkException("not_found", "Компьютер не найден в локальной сети")
        val session = try {
            openSession(network, endpoint, requestMonitors = false)
        } catch (error: Exception) {
            closeSocket()
            throw error
        }
        val requestId = LanLinkProtocol.randomB64(8)
        try {
            send(
                session,
                JSONObject()
                    .put("v", 1)
                    .put("t", "handoff_to_pc")
                    .put("request_id", requestId)
                    .put("url", url)
            )
            val deadline = System.nanoTime() + timeoutMs * 1_000_000L
            socket?.soTimeout = 8_000
            while (System.nanoTime() < deadline) {
                val message = LanLinkProtocol.readFrame(session.input)
                when (message.optString("t")) {
                    "handoff_result" -> {
                        val id = message.optString("request_id")
                        if (id.isEmpty() || id == requestId) {
                            return message.optBoolean("ok", false)
                        }
                    }
                    "ping" -> send(
                        session,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "pong")
                            .put("id", message.optString("id"))
                    )
                    "task" -> send(
                        session,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "task_ack")
                            .put("task_id", message.optString("task_id"))
                            .put("accepted", false)
                    )
                    "error" -> LanLinkProtocol.errorFrom(message)?.let { throw it }
                }
            }
            throw LinkException("timeout", "Компьютер не подтвердил отправку")
        } finally {
            try {
                session.input.close()
            } catch (_: IOException) {
            }
            try {
                session.output.close()
            } catch (_: IOException) {
            }
            closeSocket()
        }
    }

    /**
     * Sends clipboard text over the active connection. Fire-and-forget: the PC
     * writes the Windows clipboard and replies with `clipboard_result`.
     */
    fun sendClipboard(text: String): Boolean {
        if (text.isEmpty() || text.toByteArray(Charsets.UTF_8).size > FileTransferProtocol.MAX_CLIPBOARD_BYTES) {
            return false
        }
        return sendCommand {
            put("t", "clipboard_text")
            put("request_id", LanLinkProtocol.randomB64(8))
            put("source", "android")
            put("text", text)
        }
    }

    fun sendFileResult(transferId: String, ok: Boolean): Boolean {
        if (transferId.isEmpty()) {
            return false
        }
        return sendCommand {
            put("t", "file_result")
            put("transfer_id", transferId)
            put("ok", ok)
        }
    }

    /**
     * One-shot clipboard send for the tile / process-text path when no
     * background connection is active.
     */
    fun sendClipboardOnce(text: String, timeoutMs: Long = 12_000L): Boolean {
        if (!prefs.isPaired) {
            throw LinkException("not_paired", "Сначала сопрягите телефон с компьютером")
        }
        if (text.isEmpty() || text.toByteArray(Charsets.UTF_8).size > FileTransferProtocol.MAX_CLIPBOARD_BYTES) {
            throw LinkException("clipboard_too_large", "Текст больше 64 КиБ")
        }
        val network = wifi.active()
            ?: throw LinkException("no_wifi", "Нет подключения к Wi-Fi")
        val endpoint = resolveEndpoint(network)
            ?: throw LinkException("not_found", "Компьютер не найден в локальной сети")
        val session = try {
            openSession(network, endpoint, requestMonitors = false)
        } catch (error: Exception) {
            closeSocket()
            throw error
        }
        val requestId = LanLinkProtocol.randomB64(8)
        try {
            send(
                session,
                JSONObject()
                    .put("v", 1)
                    .put("t", "clipboard_text")
                    .put("request_id", requestId)
                    .put("source", "android")
                    .put("text", text)
            )
            val deadline = System.nanoTime() + timeoutMs * 1_000_000L
            socket?.soTimeout = 5_000
            while (System.nanoTime() < deadline) {
                val message = LanLinkProtocol.readFrame(session.input)
                when (message.optString("t")) {
                    "clipboard_result" -> {
                        val id = message.optString("request_id")
                        if (id.isEmpty() || id == requestId) {
                            return message.optBoolean("ok", false)
                        }
                    }
                    "ping" -> send(
                        session,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "pong")
                            .put("id", message.optString("id"))
                    )
                    "task" -> send(
                        session,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "task_ack")
                            .put("task_id", message.optString("task_id"))
                            .put("accepted", false)
                    )
                    "error" -> LanLinkProtocol.errorFrom(message)?.let { throw it }
                }
            }
            throw LinkException("timeout", "Компьютер не ответил")
        } finally {
            try {
                session.input.close()
            } catch (_: IOException) {
            }
            try {
                session.output.close()
            } catch (_: IOException) {
            }
            closeSocket()
        }
    }

    /**
     * Uploads staged files over the already authenticated connection.
     * Must not be called from the reader thread. The control `file_ready`
     * messages are delivered by [readLoop] into [pendingFileReady].
     */
    fun uploadFiles(
        files: List<StagedUpload>,
        onProgress: (Int, String) -> Unit = { _, _ -> }
    ): FileUploadResult {
        val session = sessionRef
            ?: throw LinkException("not_connected", "Нет активного соединения с компьютером")
        synchronized(uploadLock) {
            var uploaded = 0
            var failed = 0
            var lastError: String? = null
            files.forEachIndexed { index, file ->
                if (file.size > FileTransferProtocol.MAX_FILE_BYTES) {
                    failed++
                    lastError = "Файл больше 4 ГиБ"
                    return@forEachIndexed
                }
                onProgress(index, file.name)
                try {
                    uploadOneWithSession(session, file)
                    uploaded++
                } catch (error: Exception) {
                    failed++
                    lastError = describeUploadError(error)
                    Log.w(TAG, "file upload failed: ${file.name}", error)
                }
            }
            return FileUploadResult(uploaded, failed, lastError)
        }
    }

    /**
     * One-shot multi-file upload for when no foreground/background link is
     * active. Opens its own control session so it also works with the
     * background service switched off.
     */
    fun uploadFilesOnce(
        files: List<StagedUpload>,
        onProgress: (Int, String) -> Unit = { _, _ -> }
    ): FileUploadResult {
        if (!prefs.isPaired) {
            throw LinkException("not_paired", "Сначала сопрягите телефон с компьютером")
        }
        if (files.isEmpty()) {
            return FileUploadResult(0, 0, null)
        }
        if (files.size > 20) {
            throw LinkException("too_many_files", "Можно отправить не более 20 файлов за раз")
        }
        val network = wifi.active()
            ?: throw LinkException("no_wifi", "Нет подключения к Wi-Fi")
        val endpoint = resolveEndpoint(network)
            ?: throw LinkException("not_found", "Компьютер не найден в локальной сети")
        val session = try {
            openSession(network, endpoint, requestMonitors = false)
        } catch (error: Exception) {
            closeSocket()
            throw error
        }
        var uploaded = 0
        var failed = 0
        var lastError: String? = null
        try {
            files.forEachIndexed { index, file ->
                if (file.size > FileTransferProtocol.MAX_FILE_BYTES) {
                    failed++
                    lastError = "Файл больше 4 ГиБ"
                    return@forEachIndexed
                }
                onProgress(index, file.name)
                try {
                    uploadOneOnce(session, network, file)
                    uploaded++
                } catch (error: Exception) {
                    failed++
                    lastError = describeUploadError(error)
                    Log.w(TAG, "file upload failed: ${file.name}", error)
                }
            }
        } finally {
            try {
                session.input.close()
            } catch (_: IOException) {
            }
            try {
                session.output.close()
            } catch (_: IOException) {
            }
            closeSocket()
        }
        return FileUploadResult(uploaded, failed, lastError)
    }

    private fun uploadOneWithSession(
        session: Session,
        file: StagedUpload
    ) {
        val deadline = System.nanoTime() + 120_000_000_000L
        while (true) {
            val requestId = LanLinkProtocol.randomB64(8)
            val offer = fileOffer(requestId, file)
            val future = CompletableFuture<JSONObject>()
            pendingFileReady[requestId] = future
            try {
                send(session, offer)
                val ready = future.get(12, TimeUnit.SECONDS)
                transferFileSocket(session, file, ready)
                return
            } catch (error: ExecutionException) {
                val cause = error.cause
                if (cause is LinkException && cause.code == "file_busy" &&
                    System.nanoTime() < deadline
                ) {
                    try {
                        Thread.sleep(350)
                    } catch (_: InterruptedException) {
                        Thread.currentThread().interrupt()
                        throw LinkException("interrupted", "Отправка прервана")
                    }
                    continue
                }
                throw (cause ?: error)
            } catch (error: TimeoutException) {
                throw LinkException("timeout", "Компьютер не подготовил файловый канал")
            } finally {
                pendingFileReady.remove(requestId)
            }
        }
    }

    private fun uploadOneOnce(
        session: Session,
        network: Network,
        file: StagedUpload
    ) {
        val deadline = System.nanoTime() + 120_000_000_000L
        while (true) {
            val requestId = LanLinkProtocol.randomB64(8)
            send(session, fileOffer(requestId, file))
            socket?.soTimeout = 8_000
            var ready: JSONObject? = null
            var busy = false
            while (System.nanoTime() < deadline) {
                val message = LanLinkProtocol.readFrame(session.input)
                when (message.optString("t")) {
                    "file_ready" -> {
                        val id = message.optString("request_id")
                        if (id.isEmpty() || id == requestId) {
                            ready = message
                            break
                        }
                    }
                    "error" -> {
                        val code = message.optString("code")
                        val text = message.optString("message")
                        val id = message.optString("request_id")
                        if (id.isEmpty() || id == requestId) {
                            if (code == "file_busy") {
                                busy = true
                                break
                            }
                            throw LinkException(code.ifEmpty { "file_error" }, text)
                        }
                    }
                    "ping" -> send(
                        session,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "pong")
                            .put("id", message.optString("id"))
                    )
                    "task" -> send(
                        session,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "task_ack")
                            .put("task_id", message.optString("task_id"))
                            .put("accepted", false)
                    )
                }
            }
            if (ready != null) {
                transferFileSocket(session, file, ready, network)
                return
            }
            if (!busy) {
                throw LinkException("timeout", "Компьютер не подготовил файловый канал")
            }
            try {
                Thread.sleep(350)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                throw LinkException("interrupted", "Отправка прервана")
            }
        }
    }

    private fun fileOffer(requestId: String, file: StagedUpload): JSONObject {
        return JSONObject()
            .put("v", 1)
            .put("t", "file_offer")
            .put("direction", "to_pc")
            .put("request_id", requestId)
            .put("name", file.name)
            .put("size", file.size)
            .put("mime", file.mime)
    }

    private fun transferFileSocket(
        session: Session,
        file: StagedUpload,
        ready: JSONObject,
        network: Network = session.network
    ) {
        val port = ready.optInt("port", -1)
        val token = ready.optString("token")
        if (port !in 1..65535 || token.isEmpty()) {
            throw LinkException("bad_file_ready", "Компьютер передал некорректные параметры файла")
        }
        val socket = Socket()
        try {
            if (!wifi.bind(socket, network)) {
                throw LinkException("no_wifi", "Не удалось использовать Wi-Fi")
            }
            socket.connect(InetSocketAddress(session.pcAddress, port), 10_000)
            socket.tcpNoDelay = true
            socket.soTimeout = 30_000
            try {
                socket.sendBufferSize = 1024 * 1024
            } catch (_: Exception) {
            }
            val output = BufferedOutputStream(socket.getOutputStream(), 256 * 1024)
            FileTransferProtocol.writeHandshake(output, token)
            val input = try {
                file.openStream()
            } catch (error: Exception) {
                throw LinkException("file_unreadable", "Не удалось открыть файл")
            }
            var sent = 0L
            try {
                val buffer = ByteArray(256 * 1024)
                while (true) {
                    val read = input.read(buffer)
                    if (read < 0) {
                        break
                    }
                    output.write(buffer, 0, read)
                    sent += read
                }
                output.flush()
            } finally {
                try {
                    input.close()
                } catch (_: IOException) {
                }
            }
            val status = FileTransferProtocol.readStatus(socket.getInputStream())
            if (status != FileTransferProtocol.STATUS_OK) {
                throw LinkException("file_rejected", FileTransferProtocol.statusError(status))
            }
            if (sent != file.size) {
                throw LinkException("file_changed", "Файл изменился во время отправки")
            }
            Log.i(TAG, "file sent to PC: ${file.name} ($sent bytes)")
        } finally {
            try {
                socket.close()
            } catch (_: IOException) {
            }
        }
    }

    private fun describeUploadError(error: Throwable): String {
        return (error as? LinkException)?.message ?: error.message ?: "неизвестная ошибка"
    }

    private fun readLoop(session: Session) {
        val batteryMonitor = BatteryMonitor(session)
        batteryMonitor.start()
        try {
            while (running) {
                val message = LanLinkProtocol.readFrame(session.input)
                when (message.optString("t")) {
                    "ping" -> send(
                        session,
                        JSONObject()
                            .put("v", 1)
                            .put("t", "pong")
                            .put("id", message.optString("id"))
                    )
                    "task" -> {
                        val task = RemoteTask(
                            taskId = message.optString("task_id"),
                            kind = message.optString("kind"),
                            payload = message.optJSONObject("payload") ?: JSONObject()
                        )
                        val accepted = listener.onTask(task)
                        send(
                            session,
                            JSONObject()
                                .put("v", 1)
                                .put("t", "task_ack")
                                .put("task_id", task.taskId)
                                .put("accepted", accepted)
                        )
                    }
                    "file_ready" -> {
                        val requestId = message.optString("request_id")
                        pendingFileReady.remove(requestId)?.complete(message)
                    }
                    "clipboard_text" -> {
                        val text = message.optString("text")
                        if (text.isNotEmpty()) {
                            listener.onClipboard(text)
                        }
                    }
                    "file_offer" -> {
                        val offer = FileOffer.from(message)
                        if (offer == null) {
                            Log.w(TAG, "ignoring malformed file_offer")
                        } else {
                            listener.onFileOffer(offer)
                        }
                    }
                    "file_result" -> {
                        Log.i(
                            TAG,
                            "PC file result ${message.optString("transfer_id")}: " +
                                message.optBoolean("ok", false)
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
                        monitorsCache = monitors
                        selectedMonitorId = selected
                        listener.onMonitors(monitors, selected)
                    }
                    "stream_start" -> {
                        val start = StreamStart.from(message)
                        if (start == null) {
                            Log.w(TAG, "ignoring malformed stream_start")
                        } else {
                            currentStream = start
                            listener.onStreamStart(start)
                        }
                    }
                    "stream_stop" -> {
                        val stop = StreamStop.from(message)
                        currentStream = null
                        listener.onStreamStop(stop)
                    }
                    "error" -> {
                        val code = message.optString("code")
                        val text = message.optString("message")
                        val request = message.optString("request_id")
                        val pending = pendingFileReady.remove(request)
                        if (pending != null) {
                            pending.completeExceptionally(
                                LinkException(code.ifEmpty { "file_error" }, text)
                            )
                        } else {
                            Log.w(TAG, "server error $code: $text")
                            if (code == "unauthorized" || code == "not_paired") {
                                throw LinkException(code, text)
                            }
                            listener.onServerError(code, text)
                        }
                    }
                    "pong" -> Unit
                    else -> Unit
                }
            }
        } finally {
            batteryMonitor.stop()
        }
    }

    private fun send(session: Session, message: JSONObject) {
        synchronized(session.output) {
            LanLinkProtocol.writeFrame(session.output, message)
        }
    }

    private fun sendCommand(message: JSONObject.() -> Unit): Boolean {
        val session = sessionRef ?: return false
        val payload = JSONObject().put("v", 1).apply(message)
        if (payload.optString("t") != "input") {
            Log.i(TAG, "sending ${payload.optString("t")}")
        }
        return try {
            outgoing.execute {
                try {
                    send(session, payload)
                } catch (error: IOException) {
                    Log.w(TAG, "command send failed", error)
                    closeSocket()
                }
            }
            true
        } catch (_: RejectedExecutionException) {
            false
        }
    }

    fun serverAddress(): String? = sessionRef?.pcAddress

    fun isConnected(): Boolean = sessionRef != null

    fun monitorsSnapshot(): List<MonitorInfo> = monitorsCache

    fun selectedMonitor(): String? = selectedMonitorId

    fun activeStream(): StreamStart? = currentStream

    fun sendStreamReady(taskId: String, udpPort: Int): Boolean {
        return sendCommand {
            put("t", "stream_ready")
            if (taskId.isNotEmpty()) {
                put("task_id", taskId)
            }
            put("udp_port", udpPort)
        }
    }

    fun requestStream(monitorId: String, udpPort: Int): Boolean {
        return sendCommand {
            put("t", "request_stream")
            put("request_id", LanLinkProtocol.randomB64(8))
            put("monitor_id", monitorId)
            put("udp_port", udpPort)
        }
    }

    fun switchMonitor(monitorId: String): Boolean {
        return sendCommand {
            put("t", "switch_monitor")
            put("request_id", LanLinkProtocol.randomB64(8))
            put("monitor_id", monitorId)
        }
    }

    fun sendDecoderReady(streamId: Long): Boolean {
        return sendCommand {
            put("t", "decoder_ready")
            put("stream_id", streamId)
        }
    }

    fun sendVideoStarted(streamId: Long): Boolean {
        return sendCommand {
            put("t", "video_started")
            put("stream_id", streamId)
        }
    }

    fun sendPli(streamId: Long): Boolean {
        return sendCommand {
            put("t", "pli")
            put("stream_id", streamId)
            put("reason", "loss")
        }
    }

    fun sendControlMode(enabled: Boolean): Boolean {
        return sendCommand {
            put("t", "control_mode")
            put("enabled", enabled)
        }
    }

    fun sendInput(payload: JSONObject): Boolean {
        return sendCommand {
            put("t", "input")
            val keys = payload.keys()
            while (keys.hasNext()) {
                val key = keys.next()
                put(key, payload.get(key))
            }
        }
    }

    fun sendStreamStop(streamId: Long, reason: String): Boolean {
        return sendCommand {
            put("t", "stream_stop")
            if (streamId > 0L) {
                put("stream_id", streamId)
            }
            put("reason", reason)
            put("keep_viewer", false)
        }
    }

    private fun batteryMessage(battery: PhoneBattery): JSONObject {
        return JSONObject()
            .put("v", 1)
            .put("t", "battery_status")
            .put("level", battery.level)
            .put("charging", battery.charging)
    }

    private fun publishBattery(session: Session, battery: PhoneBattery) {
        if (battery == lastBattery) {
            return
        }
        lastBattery = battery
        listener.onBattery(battery)
        try {
            send(session, batteryMessage(battery))
        } catch (error: IOException) {
            Log.w(TAG, "battery status send failed", error)
            closeSocket()
        }
    }

    private inner class BatteryMonitor(private val session: Session) {
        private val thread = HandlerThread("lanlink-battery")
        private var registered = false
        private val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                val battery = intent?.let { PhoneBattery.fromIntent(it) } ?: return
                publishBattery(session, battery)
            }
        }

        fun start() {
            thread.start()
            val filter = IntentFilter(Intent.ACTION_BATTERY_CHANGED)
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    // ACTION_BATTERY_CHANGED is a protected system broadcast; the
                    // sticky registration also delivers the current value immediately.
                    appContext.registerReceiver(
                        receiver,
                        filter,
                        null,
                        Handler(thread.looper),
                        Context.RECEIVER_EXPORTED
                    )
                } else {
                    @Suppress("DEPRECATION")
                    appContext.registerReceiver(receiver, filter, null, Handler(thread.looper))
                }
                registered = true
            } catch (error: Exception) {
                Log.w(TAG, "battery receiver registration failed", error)
                thread.quitSafely()
            }
        }

        fun stop() {
            if (registered) {
                try {
                    appContext.unregisterReceiver(receiver)
                } catch (_: IllegalArgumentException) {
                }
                registered = false
            }
            thread.quitSafely()
        }
    }

    private fun closeSocket() {
        try {
            socket?.close()
        } catch (_: IOException) {
        }
        socket = null
        sessionRef = null
        currentStream = null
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

        @Volatile
        private var active: LinkClient? = null

        fun current(): LinkClient? = active

        fun pair(
            context: Context,
            host: String,
            port: Int,
            code: String,
            deviceId: String,
            deviceName: String
        ): PairResult {
            val wifi = WifiNetworks(context)
            val network = wifi.active()
                ?: throw LinkException("no_wifi", "Нет подключения к Wi-Fi")
            Socket().use { socket ->
                if (!wifi.bind(socket, network)) {
                    throw LinkException("no_wifi", "Не удалось использовать Wi-Fi")
                }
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
