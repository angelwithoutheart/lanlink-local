package com.lanlink.app

import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper

/**
 * Reads the Android clipboard and sends it to the PC. Uses the already
 * authenticated connection when possible, otherwise opens a short one-shot
 * session. A visible Activity is not required for the one-shot path.
 */
object ClipboardSender {
    fun send(
        context: Context,
        text: String?,
        onDone: ((Boolean, String?) -> Unit)? = null
    ) {
        val appContext = context.applicationContext
        val content = (text ?: ClipboardBridge.read(appContext))?.takeIf { it.isNotEmpty() }
        if (content == null) {
            finish(onDone, false, appContext.getString(R.string.clipboard_empty))
            return
        }
        if (content.toByteArray(Charsets.UTF_8).size > FileTransferProtocol.MAX_CLIPBOARD_BYTES) {
            finish(onDone, false, appContext.getString(R.string.clipboard_too_large))
            return
        }
        Thread({
            var ok = false
            var detail: String? = null
            try {
                val active = LinkClient.current()
                if (active != null && active.isConnected() && active.sendClipboard(content)) {
                    ok = true
                } else {
                    val prefs = Prefs(appContext)
                    if (!prefs.isPaired) {
                        throw LinkException("not_paired", appContext.getString(R.string.clipboard_not_paired))
                    }
                    val client = LinkClient(
                        appContext,
                        prefs,
                        prefs.ensureDeviceId(),
                        deviceName(),
                        NoopListener
                    )
                    ok = client.sendClipboardOnce(content)
                    if (!ok) {
                        detail = appContext.getString(R.string.clipboard_pc_failed)
                    }
                }
            } catch (error: Exception) {
                detail = if (error is LinkException) {
                    when (error.code) {
                        "no_wifi" -> appContext.getString(R.string.clipboard_no_wifi)
                        "not_found" -> appContext.getString(R.string.clipboard_not_found)
                        "not_paired" -> appContext.getString(R.string.clipboard_not_paired)
                        else -> error.message
                    }
                } else {
                    error.message
                }
            }
            finish(onDone, ok, detail)
        }, "lanlink-clipboard-send").start()
    }

    private fun finish(
        onDone: ((Boolean, String?) -> Unit)?,
        ok: Boolean,
        detail: String?
    ) {
        Handler(Looper.getMainLooper()).post {
            onDone?.invoke(ok, detail)
        }
    }

    private fun deviceName(): String {
        return Build.MODEL?.trim()?.ifBlank { "Android" } ?: "Android"
    }

    private object NoopListener : LinkClient.Listener {
        override fun onStatus(text: String) = Unit
        override fun onConnected(pcName: String) = Unit
        override fun onDisconnected() = Unit
        override fun onMonitors(monitors: List<MonitorInfo>, selectedId: String?) = Unit
        override fun onBattery(battery: PhoneBattery) = Unit
        override fun onTask(task: RemoteTask): Boolean = false
        override fun onFatal(message: String) = Unit
    }
}
