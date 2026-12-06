package com.lanlink.app

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.VibrationEffect
import android.os.Vibrator
import android.util.Log
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewConfiguration
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.Button
import android.widget.PopupMenu
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.Toast
import java.net.DatagramSocket
import java.net.InetAddress
import kotlin.math.abs
import kotlin.math.min
import kotlin.math.sqrt

class StreamViewerActivity : Activity(), SurfaceHolder.Callback {
    companion object {
        private const val TAG = "LanLinkStream"

        const val EXTRA_MODE = "mode"
        const val EXTRA_TASK_ID = "task_id"
        const val EXTRA_MONITOR_ID = "monitor_id"
        const val EXTRA_MONITOR_LABEL = "monitor_label"

        const val MODE_INVITE = "invite"
        const val MODE_REQUEST = "request"

        @Volatile
        private var current: StreamViewerActivity? = null

        fun isOpen(): Boolean = current != null

        fun deliverStart(start: StreamStart) {
            val activity = current
            if (activity == null) {
                Log.w(TAG, "stream_start without an open viewer")
                LinkClient.current()?.sendStreamStop(start.streamId, "viewer_closed")
                return
            }
            activity.runOnUiThread { activity.handleStreamStart(start) }
        }

        fun deliverStop(stop: StreamStop) {
            val activity = current
            if (activity == null) {
                if (!stop.keepViewer) {
                    Log.w(TAG, "stream_stop without an open viewer")
                }
                return
            }
            activity.runOnUiThread { activity.handleStreamStop(stop) }
        }

        fun deliverDisconnected() {
            val activity = current ?: return
            activity.runOnUiThread { activity.handleDisconnected() }
        }

        fun deliverServerError(code: String, message: String) {
            val activity = current ?: return
            activity.runOnUiThread { activity.handleServerError(code, message) }
        }
    }

    private lateinit var surfaceView: SurfaceView
    private lateinit var spinner: ProgressBar
    private lateinit var statusText: TextView
    private lateinit var hintText: TextView
    private lateinit var monitorButton: Button
    private lateinit var controlButton: Button
    private val ui = Handler(Looper.getMainLooper())

    private var surface: Surface? = null
    private var socket: DatagramSocket? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var receiver: UdpVideoReceiver? = null
    private var decoder: H264Decoder? = null
    private var streamStart: StreamStart? = null
    private var streamId = 0L
    private var expectedSource: InetAddress? = null
    private var pendingTaskId: String? = null
    private var pendingMonitorId: String? = null
    private var monitorLabel: String? = null
    private var startedSent = false
    private var closingSent = false
    private var controlEnabled = false
    private var inviteAttempts = 0
    private var requestAttempts = 0

    private val touchSlop by lazy { ViewConfiguration.get(this).scaledTouchSlop.toFloat() }
    private var downX = 0f
    private var downY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var moved = false
    private var multiTouch = false
    private var wheelLastY = 0f
    private var wheelAccum = 0f
    private var moveAccumX = 0f
    private var moveAccumY = 0f
    private var leftDrag = false
    private var rightDown = false
    private var lastTapAt = 0L
    private var lastTapX = 0f
    private var lastTapY = 0f

    private val longPress = Runnable {
        if (!moved && !multiTouch && !leftDrag && !rightDown) {
            rightDown = true
            sendButton("right", "down")
            vibrate()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        current = this
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_stream)
        // DecorView создан: WindowInsetsController до setContentView
        // на части прошивок возвращает NPE.
        configureFullscreen()
        surfaceView = findViewById(R.id.streamSurface)
        spinner = findViewById(R.id.streamSpinner)
        statusText = findViewById(R.id.streamStatus)
        hintText = findViewById(R.id.streamHint)
        monitorButton = findViewById(R.id.streamMonitors)
        controlButton = findViewById(R.id.streamControl)
        val closeButton = findViewById<Button>(R.id.streamClose)

        surfaceView.holder.addCallback(this)
        surfaceView.setOnTouchListener { _, event -> handleTouch(event) }
        closeButton.setOnClickListener { finish() }
        monitorButton.setOnClickListener { showMonitorMenu() }
        controlButton.setOnClickListener { toggleControl() }
        updateControlUi()

        acquireWifiLock()
        bindVideoSocket()
        val mode = intent.getStringExtra(EXTRA_MODE)
        when (mode) {
            MODE_INVITE -> {
                pendingTaskId = intent.getStringExtra(EXTRA_TASK_ID).orEmpty()
                pendingMonitorId = intent.getStringExtra(EXTRA_MONITOR_ID)
                monitorLabel = intent.getStringExtra(EXTRA_MONITOR_LABEL)
                setStatus(waitingLabel("Ожидание компьютера…"))
                sendStreamReady()
            }
            MODE_REQUEST -> {
                pendingMonitorId = intent.getStringExtra(EXTRA_MONITOR_ID)
                monitorLabel = intent.getStringExtra(EXTRA_MONITOR_LABEL)
                setStatus(waitingLabel("Запуск трансляции…"))
                requestStream()
            }
            else -> {
                setStatus("Трансляция не запущена")
                ui.postDelayed({ finish() }, 1_200)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (intent.getStringExtra(EXTRA_MODE) != MODE_INVITE) {
            return
        }
        if (streamStart != null) {
            return
        }
        pendingTaskId = intent.getStringExtra(EXTRA_TASK_ID).orEmpty()
        pendingMonitorId = intent.getStringExtra(EXTRA_MONITOR_ID)
        monitorLabel = intent.getStringExtra(EXTRA_MONITOR_LABEL)
        setStatus(waitingLabel("Ожидание компьютера…"))
        sendStreamReady()
    }

    override fun onStop() {
        super.onStop()
        if (!isChangingConfigurations && !isFinishing) {
            finish()
        }
    }

    override fun onDestroy() {
        ui.removeCallbacksAndMessages(null)
        stopPipeline()
        if (!closingSent) {
            LinkClient.current()?.sendStreamStop(streamId, "viewer_closed")
            closingSent = true
        }
        try {
            socket?.close()
        } catch (_: Exception) {
        }
        socket = null
        releaseWifiLock()
        if (current === this) {
            current = null
        }
        if (!MainActivity.isVisible && !Prefs(applicationContext).backgroundEnabled) {
            MainActivity.stopHiddenForegroundLink()
        }
        super.onDestroy()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        surface = holder.surface
        streamStart?.let { startPipeline(it) }
    }

    override fun surfaceChanged(
        holder: SurfaceHolder,
        format: Int,
        width: Int,
        height: Int
    ) {
        updateAspect()
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        stopPipeline()
        surface = null
    }

    private fun configureFullscreen() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            window.setDecorFitsSystemWindows(false)
            window.insetsController?.let { controller ->
                controller.hide(WindowInsets.Type.systemBars())
                controller.systemBarsBehavior =
                    WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            }
        } else {
            @Suppress("DEPRECATION")
            window.decorView.systemUiVisibility =
                View.SYSTEM_UI_FLAG_FULLSCREEN or
                    View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or
                    View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or
                    View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION or
                    View.SYSTEM_UI_FLAG_LAYOUT_STABLE
        }
    }

    private fun acquireWifiLock() {
        try {
            val manager = applicationContext.getSystemService(WifiManager::class.java) ?: return
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = manager.createWifiLock(mode, "lanlink:stream")?.also {
                it.setReferenceCounted(false)
                it.acquire()
            }
        } catch (error: Exception) {
            Log.w(TAG, "cannot acquire Wi-Fi lock", error)
        }
    }

    private fun releaseWifiLock() {
        try {
            wifiLock?.release()
        } catch (_: Exception) {
        }
        wifiLock = null
    }

    private fun bindVideoSocket() {
        try {
            val datagram = DatagramSocket(null as java.net.SocketAddress?)
            datagram.receiveBufferSize = 4 * 1024 * 1024
            datagram.soTimeout = 200
            val wifi = WifiNetworks(applicationContext)
            if (!wifi.bind(datagram)) {
                datagram.close()
                throw IllegalStateException("Wi-Fi network is unavailable")
            }
            Log.i(
                TAG,
                "video socket ${datagram.localAddress}:${datagram.localPort} " +
                    "rcvbuf=${datagram.receiveBufferSize}"
            )
            socket = datagram
            expectedSource = LinkClient.current()?.serverAddress()?.let {
                try {
                    InetAddress.getByName(it)
                } catch (_: Exception) {
                    null
                }
            }
        } catch (error: Exception) {
            Log.w(TAG, "cannot bind video socket", error)
            setStatus("Не удалось открыть UDP-порт: ${error.message}")
            ui.postDelayed({ finish() }, 1_500)
        }
    }

    private fun sendStreamReady() {
        val datagram = socket ?: return
        val client = LinkClient.current()
        if (client == null || !client.sendStreamReady(pendingTaskId.orEmpty(), datagram.localPort)) {
            inviteAttempts++
            if (inviteAttempts >= 20) {
                setStatus("Нет связи с компьютером")
                ui.postDelayed({ finish() }, 1_500)
            } else {
                setStatus("Ожидание связи с компьютером…")
                ui.postDelayed({ sendStreamReady() }, 500)
            }
        }
    }

    private fun requestStream() {
        val datagram = socket ?: return
        val monitor = pendingMonitorId
        if (monitor.isNullOrEmpty()) {
            setStatus("Не выбран монитор компьютера")
            ui.postDelayed({ finish() }, 1_500)
            return
        }
        val client = LinkClient.current()
        if (client == null || !client.requestStream(monitor, datagram.localPort)) {
            requestAttempts++
            if (requestAttempts >= 20) {
                setStatus("Нет связи с компьютером")
                ui.postDelayed({ finish() }, 1_500)
            } else {
                setStatus("Ожидание связи с компьютером…")
                ui.postDelayed({ requestStream() }, 500)
            }
        }
    }

    private fun handleStreamStart(start: StreamStart) {
        if (isFinishing || isDestroyed) {
            return
        }
        stopPipeline()
        streamStart = start
        streamId = start.streamId
        startedSent = false
        closingSent = false
        controlEnabled = false
        updateControlUi()
        monitorLabel = LinkClient.current()?.monitorsSnapshot()
            ?.firstOrNull { it.id == start.monitorId }?.label
            ?: monitorLabel
        updateAspect()
        spinner.visibility = View.VISIBLE
        setStatus(waitingLabel("Подключение…"))
        startPipeline(start)
    }

    private fun startPipeline(start: StreamStart) {
        val target = surface ?: return
        val datagram = socket ?: return
        stopPipeline()
        try {
            val decoding = H264Decoder(
                target,
                start,
                onFirstFrame = { onFirstFrame(start.streamId) },
                onError = { message -> onDecoderError(start.streamId, message) }
            )
            val receiving = UdpVideoReceiver(
                datagram,
                start.streamId,
                expectedSource,
                onFrame = { frame -> decoder?.submit(frame) },
                onLoss = { onLoss(start.streamId) }
            )
            decoder = decoding
            receiver = receiving
            receiving.start()
            decoding.start()
            val client = LinkClient.current()
            if (client == null || !client.sendDecoderReady(start.streamId)) {
                throw IllegalStateException("нет связи с компьютером")
            }
            setStatus(waitingLabel("Ожидание первого кадра…"))
        } catch (error: Exception) {
            Log.w(TAG, "cannot start decoder", error)
            stopPipeline()
            setStatus("Декодер не запустился: ${error.message}")
            spinner.visibility = View.GONE
            LinkClient.current()?.sendStreamStop(start.streamId, "decoder_error")
            ui.postDelayed({ finish() }, 1_800)
        }
    }

    private fun stopPipeline() {
        receiver?.stop()
        receiver = null
        decoder?.stop()
        decoder = null
    }

    private fun onFirstFrame(id: Long) {
        runOnUiThread {
            if (streamId != id || startedSent || isFinishing) {
                return@runOnUiThread
            }
            startedSent = true
            spinner.visibility = View.GONE
            setStatus(monitorLabel ?: "Трансляция идёт")
            LinkClient.current()?.sendVideoStarted(id)
        }
    }

    private fun onDecoderError(id: Long, message: String) {
        runOnUiThread {
            if (streamId != id || isFinishing) {
                return@runOnUiThread
            }
            Log.w(TAG, "decoder error: $message")
            setStatus("Ошибка декодера: $message")
            spinner.visibility = View.GONE
            LinkClient.current()?.sendStreamStop(id, "decoder_error")
            ui.postDelayed({ finish() }, 1_800)
        }
    }

    private fun onLoss(id: Long) {
        if (streamId != id) {
            return
        }
        LinkClient.current()?.sendPli(id)
    }

    private fun handleStreamStop(stop: StreamStop) {
        if (stop.streamId != 0L && streamId != 0L && stop.streamId != streamId) {
            return
        }
        stopPipeline()
        if (stop.keepViewer) {
            closingSent = false
            streamStart = null
            spinner.visibility = View.VISIBLE
            setStatus("Переключение монитора…")
            return
        }
        closingSent = true
        spinner.visibility = View.GONE
        setStatus(stopReason(stop.reason))
        ui.postDelayed({ finish() }, 1_200)
    }

    private fun handleDisconnected() {
        if (isFinishing) {
            return
        }
        stopPipeline()
        closingSent = true
        spinner.visibility = View.GONE
        setStatus("Связь с компьютером потеряна")
        ui.postDelayed({ finish() }, 1_500)
    }

    private fun handleServerError(code: String, message: String) {
        Log.w(TAG, "server error $code: $message")
        val text = when (code) {
            "stream_busy" -> "Компьютер уже транслирует экран"
            "unknown_monitor" -> "Монитор больше недоступен"
            "stream_not_active" -> "Трансляция уже остановлена"
            else -> if (message.isBlank()) "Ошибка компьютера: $code" else message
        }
        setStatus(text)
        Toast.makeText(this, "$code: $message", Toast.LENGTH_LONG).show()
        if (streamStart == null) {
            spinner.visibility = View.GONE
            ui.postDelayed({ finish() }, 1_500)
        } else {
            Toast.makeText(this, text, Toast.LENGTH_SHORT).show()
        }
    }

    private fun showMonitorMenu() {
        val monitors = LinkClient.current()?.monitorsSnapshot().orEmpty()
        if (monitors.isEmpty()) {
            Toast.makeText(this, "Список мониторов ещё не получен", Toast.LENGTH_SHORT).show()
            return
        }
        val popup = PopupMenu(this, monitorButton)
        monitors.forEachIndexed { index, monitor ->
            popup.menu.add(0, index, index, monitor.label)
        }
        popup.setOnMenuItemClickListener { item ->
            val monitor = monitors.getOrNull(item.itemId) ?: return@setOnMenuItemClickListener false
            if (monitor.id == streamStart?.monitorId) {
                return@setOnMenuItemClickListener true
            }
            val client = LinkClient.current()
            if (client == null || !client.switchMonitor(monitor.id)) {
                Toast.makeText(this, "Нет связи с компьютером", Toast.LENGTH_SHORT).show()
            }
            setStatus("Переключение на ${monitor.label}…")
            spinner.visibility = View.VISIBLE
            true
        }
        popup.show()
    }

    private fun toggleControl() {
        controlEnabled = !controlEnabled
        LinkClient.current()?.sendControlMode(controlEnabled)
        updateControlUi()
    }

    private fun updateControlUi() {
        controlButton.text = if (controlEnabled) "Управление: вкл" else "Управление"
        hintText.visibility = if (controlEnabled) View.VISIBLE else View.GONE
        if (controlEnabled) {
            hintText.text =
                "Свайп — курсор, тап — клик, удержание — правая кнопка, два пальца — прокрутка"
        }
    }

    private fun handleTouch(event: MotionEvent): Boolean {
        if (!controlEnabled) {
            return true
        }
        val action = event.actionMasked
        val now = SystemClock.uptimeMillis()
        when (action) {
            MotionEvent.ACTION_DOWN -> {
                ui.removeCallbacks(longPress)
                downX = event.x
                downY = event.y
                lastX = downX
                lastY = downY
                moved = false
                multiTouch = false
                wheelAccum = 0f
                wheelLastY = 0f
                moveAccumX = 0f
                moveAccumY = 0f
                leftDrag = false
                rightDown = false
                val doubleTap = now - lastTapAt <= 300L &&
                    abs(event.x - lastTapX) <= touchSlop * 2 &&
                    abs(event.y - lastTapY) <= touchSlop * 2
                if (doubleTap) {
                    leftDrag = true
                    sendButton("left", "down")
                } else {
                    ui.postDelayed(longPress, 500)
                }
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (event.pointerCount >= 2) {
                    multiTouch = true
                    moved = true
                    ui.removeCallbacks(longPress)
                    releaseButtons()
                    wheelLastY = (event.getY(0) + event.getY(1)) / 2f
                    wheelAccum = 0f
                }
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount >= 2) {
                    multiTouch = true
                    moved = true
                    ui.removeCallbacks(longPress)
                    releaseButtons()
                    val y = (event.getY(0) + event.getY(1)) / 2f
                    if (wheelLastY == 0f) {
                        wheelLastY = y
                    }
                    wheelAccum += y - wheelLastY
                    wheelLastY = y
                    val step = 90f * resources.displayMetrics.density
                    while (abs(wheelAccum) >= step) {
                        val direction = if (wheelAccum > 0f) 1 else -1
                        sendWheel(direction * 120)
                        wheelAccum -= direction * step
                    }
                    return true
                }
                val dx = event.x - lastX
                val dy = event.y - lastY
                lastX = event.x
                lastY = event.y
                if (!moved &&
                    sqrt((event.x - downX) * (event.x - downX) + (event.y - downY) * (event.y - downY)) >
                    touchSlop
                ) {
                    moved = true
                    ui.removeCallbacks(longPress)
                }
                if (moved) {
                    moveAccumX += dx * 1.35f
                    moveAccumY += dy * 1.35f
                    val ix = moveAccumX.toInt()
                    val iy = moveAccumY.toInt()
                    if (ix != 0 || iy != 0) {
                        sendMove(ix, iy)
                        moveAccumX -= ix
                        moveAccumY -= iy
                    }
                }
                return true
            }
            MotionEvent.ACTION_POINTER_UP -> {
                if (event.pointerCount <= 2) {
                    multiTouch = false
                    wheelLastY = 0f
                    val remaining = if (event.actionIndex == 0) 1 else 0
                    if (remaining < event.pointerCount) {
                        lastX = event.getX(remaining)
                        lastY = event.getY(remaining)
                    }
                }
                return true
            }
            MotionEvent.ACTION_UP -> {
                ui.removeCallbacks(longPress)
                if (rightDown) {
                    sendButton("right", "up")
                } else if (leftDrag) {
                    sendButton("left", "up")
                } else if (!moved && !multiTouch) {
                    sendButton("left", "down")
                    sendButton("left", "up")
                    lastTapAt = now
                    lastTapX = event.x
                    lastTapY = event.y
                }
                leftDrag = false
                rightDown = false
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                ui.removeCallbacks(longPress)
                releaseButtons()
                return true
            }
        }
        return true
    }

    private fun releaseButtons() {
        if (rightDown) {
            sendButton("right", "up")
            rightDown = false
        }
        if (leftDrag) {
            sendButton("left", "up")
            leftDrag = false
        }
    }

    private fun sendButton(button: String, action: String) {
        LinkClient.current()?.sendInput(
            org.json.JSONObject()
                .put("kind", "button")
                .put("button", button)
                .put("action", action)
        )
    }

    private fun sendMove(dx: Int, dy: Int) {
        LinkClient.current()?.sendInput(
            org.json.JSONObject()
                .put("kind", "move")
                .put("dx", dx.coerceIn(-4096, 4096))
                .put("dy", dy.coerceIn(-4096, 4096))
        )
    }

    private fun sendWheel(delta: Int) {
        LinkClient.current()?.sendInput(
            org.json.JSONObject()
                .put("kind", "wheel")
                .put("dx", 0)
                .put("dy", delta)
        )
    }

    private fun vibrate() {
        try {
            val vibrator = getSystemService(Vibrator::class.java) ?: return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                vibrator.vibrate(
                    VibrationEffect.createOneShot(20, VibrationEffect.DEFAULT_AMPLITUDE)
                )
            } else {
                @Suppress("DEPRECATION")
                vibrator.vibrate(20)
            }
        } catch (_: Exception) {
        }
    }

    private fun updateAspect() {
        val start = streamStart ?: return
        surfaceView.post {
            val parent = surfaceView.parent as? View ?: return@post
            val maxWidth = parent.width
            val maxHeight = parent.height
            if (maxWidth <= 0 || maxHeight <= 0) {
                return@post
            }
            val scale = min(
                maxWidth.toFloat() / start.width,
                maxHeight.toFloat() / start.height
            )
            val params = surfaceView.layoutParams
            params.width = (start.width * scale).toInt().coerceAtLeast(2)
            params.height = (start.height * scale).toInt().coerceAtLeast(2)
            surfaceView.layoutParams = params
        }
    }

    private fun setStatus(text: String) {
        statusText.text = text
    }

    private fun waitingLabel(prefix: String): String {
        val label = monitorLabel
        return if (label.isNullOrBlank()) prefix else "$prefix · $label"
    }

    private fun stopReason(reason: String): String {
        return when (reason) {
            "user_tray" -> "Трансляция остановлена на компьютере"
            "monitor_lost" -> "Монитор отключён"
            "capture_error" -> "Ошибка захвата экрана"
            "video_timeout" -> "Видео не дошло до телефона"
            "decoder_error" -> "Ошибка декодера"
            "phone_disconnected" -> "Связь с компьютером потеряна"
            "viewer_closed" -> "Просмотр закрыт"
            else -> "Трансляция остановлена"
        }
    }
}
