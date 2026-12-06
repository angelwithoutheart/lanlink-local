package com.lanlink.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.drawable.Icon
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.widget.Toast

object ClipboardBridge {
    const val CHANNEL = "lanlink_clipboard"
    private const val TAG = "LanLink"
    private const val PREVIEW_LIMIT = 220

    fun read(context: Context): String? {
        return try {
            val manager = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            val clip = manager.primaryClip ?: return null
            if (clip.itemCount == 0) {
                return null
            }
            clip.getItemAt(0).coerceToText(context)?.toString()
        } catch (error: Exception) {
            Log.w(TAG, "clipboard read failed", error)
            null
        }
    }

    fun write(context: Context, text: String): Boolean {
        if (text.isEmpty()) {
            return false
        }
        return try {
            val manager = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            manager.setPrimaryClip(ClipData.newPlainText("LanLink", text))
            true
        } catch (error: Exception) {
            Log.w(TAG, "clipboard write failed", error)
            false
        }
    }

    fun toast(context: Context, message: String) {
        Handler(Looper.getMainLooper()).post {
            Toast.makeText(context.applicationContext, message, Toast.LENGTH_LONG).show()
        }
    }

    /**
     * PC -> Android notification. Even when writing the clipboard from a
     * background service is restricted, the user can tap "Скопировать" to
     * perform it from a visible Activity.
     */
    fun showReceived(context: Context, text: String, copiedInBackground: Boolean) {
        val appContext = context.applicationContext
        createChannel(appContext)
        val manager = appContext.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val applyIntent = Intent(appContext, ClipboardApplyActivity::class.java)
            .putExtra(ClipboardApplyActivity.EXTRA_TEXT, text)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        val pending = PendingIntent.getActivity(
            appContext,
            text.hashCode(),
            applyIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val preview = preview(text)
        val title = if (copiedInBackground) {
            appContext.getString(R.string.clipboard_received_copied)
        } else {
            appContext.getString(R.string.clipboard_received)
        }
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(appContext, CHANNEL)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(appContext)
        }
        val notification = builder
            .setSmallIcon(R.drawable.ic_stat_lanlink)
            .setContentTitle(title)
            .setContentText(preview)
            .setStyle(Notification.BigTextStyle().bigText(text.take(2000)))
            .setContentIntent(pending)
            .addAction(
                Notification.Action.Builder(
                    Icon.createWithResource(appContext, R.drawable.ic_stat_lanlink),
                    appContext.getString(R.string.clipboard_copy_action),
                    pending
                ).build()
            )
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .build()
        try {
            manager.notify(text.hashCode(), notification)
        } catch (error: Exception) {
            Log.w(TAG, "clipboard notification failed", error)
        }
    }

    private fun createChannel(context: Context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return
        }
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL,
            context.getString(R.string.clipboard_channel_name),
            NotificationManager.IMPORTANCE_DEFAULT
        ).apply {
            description = context.getString(R.string.clipboard_channel_description)
        }
        manager.createNotificationChannel(channel)
    }

    private fun preview(text: String): String {
        val singleLine = text.replace('\n', ' ').replace('\r', ' ').trim()
        return if (singleLine.length > PREVIEW_LIMIT) {
            singleLine.take(PREVIEW_LIMIT) + "…"
        } else {
            singleLine
        }
    }
}
