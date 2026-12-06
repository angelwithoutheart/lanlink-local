package com.lanlink.app

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.widget.Toast

/**
 * Transparent share target:
 * - ACTION_SEND with files: uploads to the PC (active link or one-shot).
 * - ACTION_SEND with a URL: handoff_to_pc.
 * - ACTION_PROCESS_TEXT: sends the selected text as clipboard.
 */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val appContext = applicationContext
        when (intent?.action) {
            Intent.ACTION_PROCESS_TEXT -> {
                val text = intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)?.toString()
                if (text.isNullOrEmpty()) {
                    toast(appContext, getString(R.string.clipboard_empty))
                    finish()
                    return
                }
                ClipboardSender.send(this, text) { ok, detail ->
                    val message = if (ok) {
                        getString(R.string.clipboard_sent)
                    } else {
                        getString(R.string.clipboard_send_failed, detail ?: "неизвестная ошибка")
                    }
                    Toast.makeText(appContext, message, Toast.LENGTH_LONG).show()
                }
                finish()
                return
            }
        }

        val files = collectUris(intent)
        if (files.isNotEmpty()) {
            try {
                val staged = FileUploadService.start(appContext, files.take(20))
                toast(
                    appContext,
                    resources.getQuantityString(R.plurals.share_sending_files, staged, staged)
                )
            } catch (error: Exception) {
                Log.w("LanLink", "share file send failed", error)
                toast(appContext, getString(R.string.share_files_failed, describe(error)))
            }
            finish()
            return
        }

        val text = intent?.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
            ?: intent?.clipData?.getItemAt(0)?.coerceToText(this)?.toString()
        val url = UrlExtractor.firstHttpUrl(text)
        if (url == null) {
            Toast.makeText(this, R.string.share_no_url, Toast.LENGTH_SHORT).show()
            finish()
            return
        }

        val appContextForHandoff = applicationContext
        Thread({
            val detail = try {
                val prefs = Prefs(appContextForHandoff)
                val client = LinkClient(
                    appContextForHandoff,
                    prefs,
                    prefs.ensureDeviceId(),
                    deviceName(),
                    IgnoreListener
                )
                if (client.sendHandoffOnce(url)) {
                    null
                } else {
                    appContextForHandoff.getString(R.string.share_pc_rejected)
                }
            } catch (error: Exception) {
                describe(error)
            }
            val message = if (detail == null) {
                appContextForHandoff.getString(R.string.share_sent)
            } else {
                appContextForHandoff.getString(R.string.share_failed, detail)
            }
            mainToast(appContextForHandoff, message)
        }, "lanlink-share").start()

        Toast.makeText(this, R.string.share_sending, Toast.LENGTH_SHORT).show()
        finish()
    }

    @Suppress("DEPRECATION")
    private fun collectUris(intent: Intent?): List<Uri> {
        if (intent == null) {
            return emptyList()
        }
        val result = mutableListOf<Uri>()
        when (intent.action) {
            Intent.ACTION_SEND -> {
                intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)?.let(result::add)
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)?.let(result::addAll)
            }
        }
        val clip = intent.clipData
        if (clip != null) {
            for (index in 0 until clip.itemCount) {
                clip.getItemAt(index).uri?.let(result::add)
            }
        }
        return result
            .filter { it.scheme == "content" || it.scheme == "file" }
            .distinct()
            .take(20)
    }

    private fun describe(error: Exception): String {
        return if (error is LinkException) {
            when (error.code) {
                "no_wifi" -> "нет Wi-Fi"
                "not_paired" -> "телефон не сопряжён с ПК"
                "not_found" -> "компьютер не найден"
                "timeout" -> "компьютер не ответил"
                "open_failed" -> "ПК не смог открыть ссылку"
                "url_invalid" -> "некорректная ссылка"
                else -> error.message ?: error.code
            }
        } else {
            error.message ?: "неизвестная ошибка"
        }
    }

    private fun deviceName(): String = Build.MODEL?.trim()?.ifBlank { "Android" } ?: "Android"

    private fun toast(context: android.content.Context, message: String) {
        Toast.makeText(context, message, Toast.LENGTH_SHORT).show()
    }

    private fun mainToast(context: android.content.Context, message: String) {
        Handler(Looper.getMainLooper()).post {
            Toast.makeText(context, message, Toast.LENGTH_LONG).show()
        }
    }

    private object IgnoreListener : LinkClient.Listener {
        override fun onStatus(text: String) = Unit
        override fun onConnected(pcName: String) = Unit
        override fun onDisconnected() = Unit
        override fun onMonitors(monitors: List<MonitorInfo>, selectedId: String?) = Unit
        override fun onBattery(battery: PhoneBattery) = Unit
        override fun onTask(task: RemoteTask): Boolean = false
        override fun onFatal(message: String) = Unit
    }
}
