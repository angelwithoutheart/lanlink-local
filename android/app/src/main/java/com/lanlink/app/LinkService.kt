package com.lanlink.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import android.widget.Toast

class LinkService : Service(), LinkClient.Listener {
    companion object {
        const val ACTION_START = "com.lanlink.app.action.START"
        const val ACTION_STOP = "com.lanlink.app.action.STOP"
        const val ACTION_STATUS = "com.lanlink.app.action.STATUS"
        const val EXTRA_STATUS = "status"
        const val EXTRA_CONNECTED = "connected"
        const val EXTRA_MONITORS = "monitors"
        const val EXTRA_BATTERY_LEVEL = "battery_level"
        const val EXTRA_BATTERY_CHARGING = "battery_charging"

        private const val TAG = "LanLink"
        private const val CHANNEL_SERVICE = "lanlink_service"
        private const val CHANNEL_TASKS = "lanlink_tasks"
        private const val NOTIFICATION_SERVICE = 1
        private const val NOTIFICATION_TASK = 2
    }

    private lateinit var prefs: Prefs
    private var worker: Thread? = null
    private var client: LinkClient? = null

    @Volatile
    private var lastStatus = "Ожидание подключения"

    @Volatile
    private var connected = false

    @Volatile
    private var lastBattery: PhoneBattery? = null

    override fun onCreate() {
        super.onCreate()
        prefs = Prefs(this)
        createChannels()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopSelf()
            return START_NOT_STICKY
        }
        startForegroundCompat(buildServiceNotification(lastStatus))
        if (worker?.isAlive != true) {
            connected = false
            val deviceName = Build.MODEL.ifBlank { "Android" }
            client = LinkClient(applicationContext, prefs, prefs.ensureDeviceId(), deviceName, this)
            worker = Thread({ client?.runBlocking() }, "lanlink-link").also { it.start() }
        } else {
            broadcastStatus(lastStatus, connected)
        }
        return START_STICKY
    }

    override fun onDestroy() {
        client?.stop()
        worker?.interrupt()
        connected = false
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStatus(text: String) {
        lastStatus = text
        notifyService(text)
        broadcastStatus(text, connected)
    }

    override fun onConnected(pcName: String) {
        connected = true
        lastStatus = "Подключено: $pcName"
        notifyService(lastStatus)
        broadcastStatus(lastStatus, true)
    }

    override fun onDisconnected() {
        connected = false
        lastStatus = "Нет связи с компьютером. Переподключение…"
        StreamViewerActivity.deliverDisconnected()
        notifyService(lastStatus)
        broadcastStatus(lastStatus, false)
    }

    override fun onMonitors(monitors: List<MonitorInfo>, selectedId: String?) {
        val text = if (monitors.isEmpty()) {
            "Мониторы не найдены"
        } else {
            monitors.joinToString("\n") { monitor ->
                val marks = buildList {
                    if (monitor.primary) add("основной")
                    if (monitor.id == selectedId) add("выбран")
                }
                val suffix = if (marks.isEmpty()) "" else " · ${marks.joinToString(", ")}"
                "• ${monitor.label} (${monitor.width}×${monitor.height})$suffix"
            }
        }
        broadcastStatus(lastStatus, connected, text)
    }

    override fun onBattery(battery: PhoneBattery) {
        lastBattery = battery
        notifyService(lastStatus)
        broadcastStatus(lastStatus, connected)
    }

    override fun onTask(task: RemoteTask): Boolean {
        if (task.kind == "clipboard") {
            val text = task.payload.optString("text")
            if (text.isEmpty()) {
                return false
            }
            applyClipboardFromPc(text)
            return true
        }
        if (task.kind == "stream_invite") {
            if (task.payload.optString("monitor_id").isEmpty()) {
                return false
            }
            try {
                StreamLauncher.launchInvite(this, task)
            } catch (error: Exception) {
                Log.w(TAG, "cannot open stream viewer", error)
                return false
            }
            return true
        }
        if (task.kind != "handoff") {
            showUnsupportedTask()
            return false
        }
        val rawUrl = task.payload.optString("open_url")
            .ifEmpty { task.payload.optString("url") }
        val uri = HandoffPresenter.safeHttpUrl(rawUrl)
        if (uri == null) {
            lastStatus = "Компьютер прислал некорректную ссылку"
            notifyService(lastStatus)
            broadcastStatus(lastStatus, connected)
            return false
        }
        val title = task.payload.optString("title")
        if (MainActivity.isVisible) {
            try {
                startActivity(
                    Intent(Intent.ACTION_VIEW, uri).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                )
                HandoffPresenter.timecode(task)?.let { code ->
                    val text = getString(R.string.handoff_timecode, code)
                    lastStatus = text
                    Handler(Looper.getMainLooper()).post {
                        Toast.makeText(applicationContext, text, Toast.LENGTH_SHORT).show()
                    }
                } ?: run {
                    lastStatus = "Ссылка открыта на телефоне"
                }
                notifyService(lastStatus)
                broadcastStatus(lastStatus, connected)
                return true
            } catch (error: Exception) {
                Log.w(TAG, "cannot open handoff URL", error)
            }
        }
        showTaskNotification(task, uri, title)
        lastStatus = if (HandoffPresenter.timecode(task) != null) {
            "Ссылка с компьютера ждёт открытия (таймкод)"
        } else {
            "Ссылка с компьютера ждёт открытия"
        }
        notifyService(lastStatus)
        broadcastStatus(lastStatus, connected)
        return true
    }

    override fun onFatal(message: String) {
        connected = false
        lastStatus = message
        StreamViewerActivity.deliverDisconnected()
        notifyService(message)
        broadcastStatus(message, false)
    }

    override fun onStreamStart(start: StreamStart) {
        StreamViewerActivity.deliverStart(start)
    }

    override fun onStreamStop(stop: StreamStop) {
        StreamViewerActivity.deliverStop(stop)
    }

    override fun onServerError(code: String, message: String) {
        StreamViewerActivity.deliverServerError(code, message)
        lastStatus = if (message.isBlank()) "Ошибка компьютера: $code" else message
        notifyService(lastStatus)
        broadcastStatus(lastStatus, connected)
    }

    override fun onClipboard(text: String) {
        if (text.isEmpty()) {
            return
        }
        applyClipboardFromPc(text)
    }

    override fun onFileOffer(offer: FileOffer) {
        val host = client?.serverAddress() ?: prefs.host
        val downloader = IncomingFileDownloader(applicationContext)
        downloader.download(offer, host, client) { status ->
            lastStatus = status
            notifyService(status)
            broadcastStatus(status, connected)
        }
    }

    private fun applyClipboardFromPc(text: String) {
        val copied = ClipboardBridge.write(applicationContext, text)
        ClipboardBridge.showReceived(applicationContext, text, copied)
        if (MainActivity.isVisible) {
            Handler(Looper.getMainLooper()).post {
                Toast.makeText(
                    applicationContext,
                    if (copied) R.string.clipboard_received_copied else R.string.clipboard_received,
                    Toast.LENGTH_LONG
                ).show()
            }
        }
        lastStatus = getString(R.string.clipboard_received_status)
        notifyService(lastStatus)
        broadcastStatus(lastStatus, connected)
    }

    private fun showUnsupportedTask() {
        val notifier = getSystemService(NotificationManager::class.java)
        val intent = Intent(this, MainActivity::class.java)
        val pending = PendingIntent.getActivity(
            this,
            NOTIFICATION_TASK,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val notification = Notification.Builder(this, CHANNEL_TASKS)
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle("LanLink")
            .setContentText("Компьютер прислал неизвестную задачу.")
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setCategory(Notification.CATEGORY_MESSAGE)
            .build()
        notifier.notify(NOTIFICATION_TASK, notification)
    }

    private fun showTaskNotification(task: RemoteTask, uri: Uri, title: String) {
        val openIntent = Intent(Intent.ACTION_VIEW, uri).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val pending = PendingIntent.getActivity(
            this,
            task.taskId.hashCode(),
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val base = title.ifEmpty { uri.host ?: "Ссылка с компьютера" }
        val timecode = HandoffPresenter.timecode(task)
        val text = if (timecode != null) "$base · таймкод $timecode" else base
        val notification = Notification.Builder(this, CHANNEL_TASKS)
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle(if (timecode != null) "Ссылка с компьютера · $timecode" else "Ссылка с компьютера")
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setCategory(Notification.CATEGORY_MESSAGE)
            .build()
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION_TASK, notification)
    }

    private fun createChannels() {
        val manager = getSystemService(NotificationManager::class.java)
        val serviceChannel = NotificationChannel(
            CHANNEL_SERVICE,
            "Соединение с компьютером",
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "Фоновое подключение LanLink к компьютеру"
        }
        val taskChannel = NotificationChannel(
            CHANNEL_TASKS,
            "Ссылки с компьютера",
            NotificationManager.IMPORTANCE_HIGH
        ).apply {
            description = "Ссылки и приглашения, отправленные с компьютера"
        }
        manager.createNotificationChannels(listOf(serviceChannel, taskChannel))
    }

    private fun buildServiceNotification(text: String): Notification {
        val pending = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        return Notification.Builder(this, CHANNEL_SERVICE)
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle("LanLink")
            .setContentText(text)
            .setContentIntent(pending)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .build()
    }

    private fun startForegroundCompat(notification: Notification) {
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(
                NOTIFICATION_SERVICE,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            )
        } else {
            startForeground(NOTIFICATION_SERVICE, notification)
        }
    }

    private fun notifyService(text: String) {
        val battery = lastBattery
        val display = if (connected && battery != null) {
            val charge = if (battery.charging) " ⚡" else ""
            "$text · ${battery.level}%$charge"
        } else {
            text
        }
        getSystemService(NotificationManager::class.java)
            .notify(NOTIFICATION_SERVICE, buildServiceNotification(display))
    }

    private fun broadcastStatus(text: String, isConnected: Boolean, monitors: String? = null) {
        val intent = Intent(ACTION_STATUS)
            .setPackage(packageName)
            .putExtra(EXTRA_STATUS, text)
            .putExtra(EXTRA_CONNECTED, isConnected)
        if (monitors != null) {
            intent.putExtra(EXTRA_MONITORS, monitors)
        }
        lastBattery?.let { battery ->
            intent.putExtra(EXTRA_BATTERY_LEVEL, battery.level)
            intent.putExtra(EXTRA_BATTERY_CHARGING, battery.charging)
        }
        sendBroadcast(intent)
    }
}
