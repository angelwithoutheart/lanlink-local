package com.lanlink.app

import android.content.Context
import android.os.Build

/**
 * Shared upload path for the share Activity and the foreground upload service.
 * The list is always processed sequentially to keep file_offer/file_ready
 * handshakes unambiguous.
 */
object FileUploader {
    fun upload(
        context: Context,
        files: List<StagedUpload>,
        onProgress: (Int, String) -> Unit = { _, _ -> }
    ): FileUploadResult {
        val prefs = Prefs(context)
        if (!prefs.isPaired) {
            throw LinkException("not_paired", "Телефон не сопряжён с ПК")
        }
        val active = LinkClient.current()
        if (active != null && active.isConnected()) {
            try {
                return active.uploadFiles(files, onProgress)
            } catch (error: LinkException) {
                if (error.code != "not_connected") {
                    throw error
                }
            }
        }
        val client = LinkClient(
            context,
            prefs,
            prefs.ensureDeviceId(),
            Build.MODEL?.trim()?.ifBlank { "Android" } ?: "Android",
            object : LinkClient.Listener {
                override fun onStatus(text: String) = Unit
                override fun onConnected(pcName: String) = Unit
                override fun onDisconnected() = Unit
                override fun onMonitors(monitors: List<MonitorInfo>, selectedId: String?) = Unit
                override fun onBattery(battery: PhoneBattery) = Unit
                override fun onTask(task: RemoteTask): Boolean = false
                override fun onFatal(message: String) = Unit
            }
        )
        return client.uploadFilesOnce(files, onProgress)
    }

    fun summary(context: Context, result: FileUploadResult): String {
        return when {
            result.failed == 0 -> context.resources.getQuantityString(
                R.plurals.share_files_sent,
                result.uploaded,
                result.uploaded
            )
            result.uploaded == 0 -> context.getString(
                R.string.share_files_failed,
                result.lastError ?: "ошибка передачи"
            )
            else -> context.getString(
                R.string.share_files_partial,
                result.uploaded,
                result.failed,
                result.lastError ?: ""
            )
        }
    }
}
