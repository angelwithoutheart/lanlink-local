package com.lanlink.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ConcurrentLinkedQueue

internal data class UploadJob(
    val files: List<StagedUpload>,
    val skipped: Int,
    val skippedError: String?,
    val startId: Int = 0
)

/**
 * Staged descriptors must stay in the same process as the upload service.
 * FileUploadService has no android:process attribute, so ShareActivity and the
 * service share this registry without marshalling file descriptors through
 * Binder.
 */
internal object PendingUploads {
    private val jobs = ConcurrentHashMap<String, UploadJob>()

    fun put(token: String, job: UploadJob) {
        jobs[token] = job
    }

    fun take(token: String): UploadJob? = jobs.remove(token)

    fun remove(token: String): UploadJob? = jobs.remove(token)
}

/**
 * Keeps a shared file transfer alive while the user leaves ShareActivity.
 * Android 12+ forbids background starts, but ShareActivity is visible when it
 * starts this service, so a short dataSync foreground service is allowed.
 */
class FileUploadService : Service() {
    private val jobs = ConcurrentLinkedQueue<UploadJob>()
    private val lock = Any()
    private var workerRunning = false
    private var wakeLock: PowerManager.WakeLock? = null
    @Volatile
    private var finalNotification: Notification? = null

    override fun onCreate() {
        super.onCreate()
        ensureChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val token = intent?.getStringExtra(EXTRA_TOKEN)
        val job = token?.let(PendingUploads::take)
        Log.i(TAG, "upload service start: ${job?.files?.size ?: 0} file(s)")
        if (job == null || job.files.isEmpty()) {
            stopSelf(startId)
            return START_NOT_STICKY
        }
        jobs.add(job.copy(startId = startId))
        acquireWakeLock()
        startForegroundCompat(buildProgress(0, job.files.size, ""))
        synchronized(lock) {
            if (!workerRunning) {
                workerRunning = true
                Thread({ work() }, "lanlink-upload-service").start()
            }
        }
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        releaseWakeLock()
        super.onDestroy()
    }

    private fun acquireWakeLock() {
        if (wakeLock != null) {
            return
        }
        try {
            val power = getSystemService(Context.POWER_SERVICE) as PowerManager
            wakeLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LanLink:file-upload")
                .apply {
                    setReferenceCounted(false)
                    acquire(6 * 60 * 60 * 1000L)
                }
        } catch (error: Exception) {
            Log.w(TAG, "upload wake lock failed", error)
        }
    }

    private fun releaseWakeLock() {
        try {
            wakeLock?.release()
        } catch (_: Exception) {
        }
        wakeLock = null
    }

    private fun work() {
        var lastStartId = 0
        while (true) {
            val job = synchronized(lock) {
                jobs.poll() ?: run {
                    workerRunning = false
                    null
                }
            } ?: break
            lastStartId = job.startId
            process(job)
        }
        if (lastStartId == 0) {
            return
        }
        // If another share arrived while this worker was finishing, its
        // startId is newer and stopSelfResult must leave the service alive.
        if (stopSelfResult(lastStartId)) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            finalNotification?.let { notificationManager.notify(NOTIFICATION_ID, it) }
        }
    }

    private fun process(job: UploadJob) {
        try {
            val result = FileUploader.upload(applicationContext, job.files) { index, name ->
                notificationManager.notify(
                    NOTIFICATION_ID,
                    buildProgress(index + 1, job.files.size, name)
                )
            }
            val combined = FileUploadResult(
                uploaded = result.uploaded,
                failed = result.failed + job.skipped,
                lastError = result.lastError ?: job.skippedError
            )
            val summary = FileUploader.summary(applicationContext, combined)
            Log.i(TAG, "shared upload finished: $summary")
            mainToast(summary)
            finalNotification = buildFinal(summary)
            notificationManager.notify(NOTIFICATION_ID, finalNotification)
        } catch (error: Exception) {
            val message = error.message ?: "ошибка передачи"
            Log.w(TAG, "shared upload failed", error)
            val summary = getString(R.string.share_files_failed, message)
            mainToast(summary)
            finalNotification = buildFinal(summary)
            notificationManager.notify(NOTIFICATION_ID, finalNotification)
        } finally {
            job.files.forEach(StagedUpload::close)
        }
    }

    private fun buildProgress(index: Int, total: Int, name: String): Notification {
        val text = if (name.isEmpty()) {
            getString(R.string.upload_progress_start)
        } else {
            getString(R.string.upload_progress_file, index, total, name)
        }
        return baseBuilder()
            .setContentTitle(getString(R.string.upload_notification_title))
            .setContentText(text)
            .setOngoing(true)
            .setProgress(total, index, false)
            .setCategory(Notification.CATEGORY_PROGRESS)
            .build()
    }

    private fun buildFinal(text: String): Notification {
        val open = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        return baseBuilder()
            .setContentTitle(getString(R.string.upload_notification_done))
            .setContentText(text)
            .setContentIntent(open)
            .setAutoCancel(true)
            .setOngoing(false)
            .build()
    }

    private fun baseBuilder(): Notification.Builder {
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        return builder.setSmallIcon(R.drawable.ic_stat_lanlink)
    }

    private fun startForegroundCompat(notification: Notification) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun ensureChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return
        }
        val channel = NotificationChannel(
            CHANNEL,
            getString(R.string.upload_channel_name),
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = getString(R.string.upload_channel_description)
            setShowBadge(false)
        }
        notificationManager.createNotificationChannel(channel)
    }

    private fun mainToast(message: String) {
        android.os.Handler(mainLooper).post {
            android.widget.Toast.makeText(applicationContext, message, android.widget.Toast.LENGTH_LONG)
                .show()
        }
    }

    private val notificationManager: NotificationManager
        get() = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

    companion object {
        private const val TAG = "LanLink"
        private const val CHANNEL = "lanlink_uploads"
        private const val NOTIFICATION_ID = 0x4C46_0001
        private const val EXTRA_TOKEN = "token"

        /**
         * Opens shared descriptors synchronously while the caller still holds
         * the incoming URI grant, then hands them to the foreground service.
         * Returns the number of files that were staged.
         */
        fun start(context: Context, uris: List<Uri>): Int {
            if (uris.isEmpty()) {
                return 0
            }
            val files = ArrayList<StagedUpload>(uris.size)
            var skipped = 0
            var skippedError: String? = null
            for (uri in uris.take(20)) {
                try {
                    files.add(StagedUpload.prepare(context, uri))
                } catch (error: Exception) {
                    skipped++
                    skippedError = (error as? LinkException)?.message
                        ?: error.message
                        ?: "не удалось прочитать файл"
                    Log.w(TAG, "share staging failed for $uri", error)
                }
            }
            if (files.isEmpty()) {
                throw LinkException(
                    "file_unreadable",
                    skippedError ?: "Не удалось прочитать выбранные файлы"
                )
            }
            val token = UUID.randomUUID().toString()
            PendingUploads.put(token, UploadJob(files, skipped, skippedError))
            val intent = Intent(context, FileUploadService::class.java)
                .putExtra(EXTRA_TOKEN, token)
            Log.i(TAG, "starting upload service: ${files.size} file(s), skipped $skipped")
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
            } catch (error: Exception) {
                PendingUploads.remove(token)?.files?.forEach(StagedUpload::close)
                throw error
            }
            return files.size
        }
    }
}
