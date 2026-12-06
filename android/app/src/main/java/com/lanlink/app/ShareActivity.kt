package com.lanlink.app

import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.widget.Toast

/**
 * Невидимая ShareActivity: принимает текст, достаёт первый http/https URL
 * и отправляет handoff_to_pc разовым TCP-коннектом.
 */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val text = intent?.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
            ?: intent?.clipData?.getItemAt(0)?.coerceToText(this)?.toString()
        val url = UrlExtractor.firstHttpUrl(text)
        if (url == null) {
            Toast.makeText(this, R.string.share_no_url, Toast.LENGTH_SHORT).show()
            finish()
            return
        }

        val appContext = applicationContext
        Thread({
            val detail = try {
                val prefs = Prefs(appContext)
                val client = LinkClient(
                    appContext,
                    prefs,
                    prefs.ensureDeviceId(),
                    deviceName(),
                    IgnoreListener
                )
                if (client.sendHandoffOnce(url)) {
                    null
                } else {
                    appContext.getString(R.string.share_pc_rejected)
                }
            } catch (error: Exception) {
                describe(error)
            }
            val message = if (detail == null) {
                appContext.getString(R.string.share_sent)
            } else {
                appContext.getString(R.string.share_failed, detail)
            }
            Handler(Looper.getMainLooper()).post {
                Toast.makeText(appContext, message, Toast.LENGTH_LONG).show()
            }
        }, "lanlink-share").start()

        Toast.makeText(this, R.string.share_sending, Toast.LENGTH_SHORT).show()
        // ShareActivity невидимая: не держим её на экране, пока идёт discovery.
        finish()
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
