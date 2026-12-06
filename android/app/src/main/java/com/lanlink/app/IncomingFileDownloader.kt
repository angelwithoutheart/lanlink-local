package com.lanlink.app

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.MediaStore
import android.util.Log
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap

/**
 * PC -> Android file download into public Downloads/LanLink through
 * MediaStore. The notification doubles as progress UI and the final
 * "Открыть файл" action.
 */
@SuppressLint("NewApi")
class IncomingFileDownloader(private val context: Context) {
    private val appContext = context.applicationContext
    private val notificationManager =
        appContext.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    private val mainHandler = Handler(Looper.getMainLooper())
    private val active = ConcurrentHashMap.newKeySet<String>()

    fun download(
        offer: FileOffer,
        host: String?,
        client: LinkClient? = null,
        onStatus: (String) -> Unit = {}
    ) {
        if (offer.size > FileTransferProtocol.MAX_FILE_BYTES) {
            notifyError(offer, "Файл больше 4 ГиБ")
            client?.sendFileResult(offer.transferId, false)
            return
        }
        if (!active.add(offer.transferId)) {
            Log.i(TAG, "file offer ${offer.transferId} is already being downloaded")
            return
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            active.remove(offer.transferId)
            notifyError(offer, "Сохранение в Downloads требует Android 10+")
            client?.sendFileResult(offer.transferId, false)
            return
        }
        if (host.isNullOrEmpty()) {
            active.remove(offer.transferId)
            notifyError(offer, "Неизвестен адрес компьютера")
            client?.sendFileResult(offer.transferId, false)
            return
        }
        ensureChannel()
        val thread = Thread({
            try {
                receive(offer, host, client, onStatus)
            } catch (error: Exception) {
                Log.w(TAG, "incoming file failed", error)
                val message = when (error) {
                    is LinkException -> error.message ?: "Ошибка передачи"
                    else -> error.message ?: "Ошибка передачи"
                }
                notifyError(offer, message)
                mainHandler.post { onStatus("Не удалось получить ${offer.name}: $message") }
                client?.sendFileResult(offer.transferId, false)
            } finally {
                active.remove(offer.transferId)
            }
        }, "lanlink-file-in")
        thread.start()
        mainHandler.post { onStatus("Получение файла с ПК: ${offer.name}") }
    }

    private fun receive(
        offer: FileOffer,
        host: String,
        client: LinkClient?,
        onStatus: (String) -> Unit
    ) {
        val network = WifiNetworks(appContext).active()
            ?: throw LinkException("no_wifi", "Нет подключения к Wi-Fi")
        val relativePath = "${Environment.DIRECTORY_DOWNLOADS}/LanLink/"
        val displayName = uniqueDisplayName(relativePath, offer.name)
        val resolver = appContext.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, displayName)
            put(MediaStore.Downloads.MIME_TYPE, sanitizeMime(offer.mime, displayName))
            put(MediaStore.Downloads.RELATIVE_PATH, relativePath)
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
            ?: throw LinkException("file_write", "Не удалось создать файл в Downloads")
        var completed = false
        try {
            val socket = Socket()
            try {
                if (!WifiNetworks(appContext).bind(socket, network)) {
                    throw LinkException("no_wifi", "Не удалось использовать Wi-Fi")
                }
                socket.connect(InetSocketAddress(host, offer.port), 10_000)
                socket.tcpNoDelay = true
                socket.soTimeout = 30_000
                try {
                    socket.receiveBufferSize = 1024 * 1024
                } catch (_: Exception) {
                }
                val output = BufferedOutputStream(socket.getOutputStream(), 128 * 1024)
                FileTransferProtocol.writeHandshake(output, offer.token)
                showProgress(offer, 0)
                val input = BufferedInputStream(socket.getInputStream(), 256 * 1024)
                resolver.openOutputStream(uri, "w")?.use { fileOutput ->
                    val buffer = ByteArray(256 * 1024)
                    var received = 0L
                    var lastNotified = 0L
                    while (received < offer.size) {
                        val want = (offer.size - received).coerceAtMost(buffer.size.toLong()).toInt()
                        val read = input.read(buffer, 0, want)
                        if (read < 0) {
                            throw LinkException(
                                "file_closed",
                                "Компьютер закрыл канал после $received из ${offer.size} байт"
                            )
                        }
                        fileOutput.write(buffer, 0, read)
                        received += read
                        val now = SystemClock.elapsedRealtime()
                        if (now - lastNotified >= 220L || received == offer.size) {
                            lastNotified = now
                            showProgress(offer, received)
                        }
                    }
                } ?: throw LinkException("file_write", "Не удалось открыть файл для записи")
                val status = FileTransferProtocol.readStatus(input)
                if (status != FileTransferProtocol.STATUS_OK) {
                    throw LinkException("file_rejected", FileTransferProtocol.statusError(status))
                }
                val finalized = ContentValues().apply {
                    put(MediaStore.Downloads.IS_PENDING, 0)
                    put(MediaStore.Downloads.SIZE, offer.size)
                }
                resolver.update(uri, finalized, null, null)
                completed = true
                showSuccess(offer, uri, sanitizeMime(offer.mime, displayName))
                Log.i(TAG, "file received: $displayName (${offer.size} bytes)")
                mainHandler.post {
                    onStatus("Файл сохранён: Downloads/LanLink/$displayName")
                }
                client?.sendFileResult(offer.transferId, true)
            } finally {
                try {
                    socket.close()
                } catch (_: IOException) {
                }
            }
        } finally {
            if (!completed) {
                try {
                    resolver.delete(uri, null, null)
                } catch (_: Exception) {
                }
            }
        }
    }

    private fun uniqueDisplayName(relativePath: String, name: String): String {
        val base = FileTransferProtocol.sanitizeFileName(name)
        val dot = base.lastIndexOf('.')
        val stem = if (dot > 0 && dot < base.length - 1) base.substring(0, dot) else base
        val extension = if (dot > 0 && dot < base.length - 1) base.substring(dot) else ""
        val resolver = appContext.contentResolver
        for (index in 0..999) {
            val candidate = if (index == 0) base else "$stem ($index)$extension"
            val selection =
                "${MediaStore.Downloads.RELATIVE_PATH}=? AND ${MediaStore.Downloads.DISPLAY_NAME}=?"
            try {
                resolver.query(
                    MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                    arrayOf(MediaStore.Downloads._ID),
                    selection,
                    arrayOf(relativePath, candidate),
                    null
                )?.use { cursor ->
                    if (!cursor.moveToFirst()) {
                        return candidate
                    }
                } ?: return candidate
            } catch (_: Exception) {
                return candidate
            }
        }
        return "$stem (${System.currentTimeMillis()})$extension"
    }

    private fun sanitizeMime(mime: String, name: String): String {
        val valid = mime.length <= 128 && mime.matches(Regex("[A-Za-z0-9][A-Za-z0-9.+-]*/[A-Za-z0-9][A-Za-z0-9.+-]*"))
        return if (valid) mime else FileTransferProtocol.mimeForName(name)
    }

    private fun ensureChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return
        }
        val channel = NotificationChannel(
            CHANNEL,
            appContext.getString(R.string.transfer_channel_name),
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = appContext.getString(R.string.transfer_channel_description)
            setShowBadge(false)
        }
        notificationManager.createNotificationChannel(channel)
    }

    private fun builder(): Notification.Builder {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(appContext, CHANNEL)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(appContext)
        }
    }

    private fun showProgress(offer: FileOffer, received: Long) {
        val percent = if (offer.size <= 0) {
            0
        } else {
            ((received * 100) / offer.size).toInt().coerceIn(0, 100)
        }
        val notification = builder()
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle(appContext.getString(R.string.transfer_receiving))
            .setContentText("${offer.name} · ${FileTransferProtocol.formatSize(received)} из ${FileTransferProtocol.formatSize(offer.size)}")
            .setOnlyAlertOnce(true)
            .setOngoing(true)
            .setProgress(100, percent, false)
            .setCategory(Notification.CATEGORY_PROGRESS)
            .build()
        post(notificationId(offer), notification)
    }

    private fun showSuccess(offer: FileOffer, uri: Uri, mime: String) {
        val open = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, mime)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        val pending = PendingIntent.getActivity(
            appContext,
            notificationId(offer),
            open,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val notification = builder()
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle(appContext.getString(R.string.transfer_received))
            .setContentText("${offer.name} · ${FileTransferProtocol.formatSize(offer.size)}\nСохранено в Downloads/LanLink")
            .setStyle(Notification.BigTextStyle().bigText("${offer.name}\nСохранено в Downloads/LanLink"))
            .setAutoCancel(true)
            .setOngoing(false)
            .setContentIntent(pending)
            .build()
        post(notificationId(offer), notification)
    }

    private fun notifyError(offer: FileOffer, message: String) {
        ensureChannel()
        val notification = builder()
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle(appContext.getString(R.string.transfer_failed))
            .setContentText("${offer.name}: $message")
            .setAutoCancel(true)
            .setOngoing(false)
            .build()
        post(notificationId(offer), notification)
    }

    private fun post(id: Int, notification: Notification) {
        try {
            notificationManager.notify(id, notification)
        } catch (error: Exception) {
            Log.w(TAG, "notification failed", error)
        }
    }

    private fun notificationId(offer: FileOffer): Int {
        return 0x4C460000 or (offer.transferId.hashCode() and 0x0000FFFF)
    }

    companion object {
        private const val TAG = "LanLink"
        const val CHANNEL = "lanlink_transfers"
    }
}
