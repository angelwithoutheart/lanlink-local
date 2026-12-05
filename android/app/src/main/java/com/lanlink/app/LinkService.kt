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
import android.os.IBinder
import android.util.Log

class LinkService : Service(), LinkClient.Listener {
    companion object {
        const val ACTION_START = "com.lanlink.app.action.START"
        const val ACTION_STOP = "com.lanlink.app.action.STOP"
        const val ACTION_STATUS = "com.lanlink.app.action.STATUS"
        const val EXTRA_STATUS = "status"
        const val EXTRA_CONNECTED = "connected"
        const val EXTRA_MONITORS = "monitors"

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
            client = LinkClient(prefs, prefs.ensureDeviceId(), deviceName, this)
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

    override fun onTask(task: RemoteTask): Boolean {
        if (task.kind != "handoff") {
            showUnsupportedTask()
            return false
        }
        val rawUrl = task.payload.optString("open_url")
            .ifEmpty { task.payload.optString("url") }
        val uri = safeUrl(rawUrl)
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
                lastStatus = "Ссылка открыта на телефоне"
                notifyService(lastStatus)
                broadcastStatus(lastStatus, connected)
                return true
            } catch (error: Exception) {
                Log.w(TAG, "cannot open handoff URL", error)
            }
        }
        showTaskNotification(task.taskId, uri, title)
        lastStatus = "Ссылка с компьютера ждёт открытия"
        notifyService(lastStatus)
        broadcastStatus(lastStatus, connected)
        return true
    }

    override fun onFatal(message: String) {
        connected = false
        lastStatus = message
        notifyService(message)
        broadcastStatus(message, false)
    }

    private fun safeUrl(raw: String): Uri? {
        if (raw.isBlank()) {
            return null
        }
        return try {
            val uri = Uri.parse(raw)
            if ((uri.scheme == "http" || uri.scheme == "https") && !uri.host.isNullOrEmpty()) {
                uri
            } else {
                null
            }
        } catch (_: Exception) {
            null
        }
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
            .setContentText("Компьютер предлагает трансляцию, но просмотр пока не реализован.")
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setCategory(Notification.CATEGORY_MESSAGE)
            .build()
        notifier.notify(NOTIFICATION_TASK, notification)
    }

    private fun showTaskNotification(taskId: String, uri: Uri, title: String) {
        val openIntent = Intent(Intent.ACTION_VIEW, uri).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val pending = PendingIntent.getActivity(
            this,
            taskId.hashCode(),
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val text = title.ifEmpty { uri.host ?: "Ссылка с компьютера" }
        val notification = Notification.Builder(this, CHANNEL_TASKS)
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle("Ссылка с компьютера")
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
        getSystemService(NotificationManager::class.java)
            .notify(NOTIFICATION_SERVICE, buildServiceNotification(text))
    }

    private fun broadcastStatus(text: String, isConnected: Boolean, monitors: String? = null) {
        val intent = Intent(ACTION_STATUS)
            .setPackage(packageName)
            .putExtra(EXTRA_STATUS, text)
            .putExtra(EXTRA_CONNECTED, isConnected)
        if (monitors != null) {
            intent.putExtra(EXTRA_MONITORS, monitors)
        }
        sendBroadcast(intent)
    }
}
