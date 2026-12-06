package com.lanlink.app

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.widget.Toast

object HandoffPresenter {
    fun safeHttpUrl(raw: String): Uri? {
        if (raw.isBlank()) {
            return null
        }
        return try {
            val uri = Uri.parse(raw)
            val scheme = uri.scheme?.lowercase()
            if ((scheme == "http" || scheme == "https") && !uri.host.isNullOrEmpty()) {
                uri
            } else {
                null
            }
        } catch (_: Exception) {
            null
        }
    }

    fun timecode(task: RemoteTask): String? {
        return HandoffTimecode.forHandoff(
            openUrl = task.payload.optString("open_url"),
            url = task.payload.optString("url"),
            positionMs = task.payload.optLong("position_ms", 0L)
        )
    }

    /**
     * Handoff при видимой активности: сразу открыть ссылку и, если ПК не менял URL,
     * показать таймкод. Возвращает true, если задача принята.
     */
    fun presentForeground(context: Context, task: RemoteTask): Boolean {
        if (task.kind != "handoff") {
            return false
        }
        val rawUrl = task.payload.optString("open_url")
            .ifEmpty { task.payload.optString("url") }
        val uri = safeHttpUrl(rawUrl) ?: run {
            Toast.makeText(context, R.string.handoff_bad_url, Toast.LENGTH_SHORT).show()
            return false
        }
        return try {
            context.startActivity(
                Intent(Intent.ACTION_VIEW, uri).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            )
            timecode(task)?.let { code ->
                Toast.makeText(
                    context,
                    context.getString(R.string.handoff_timecode, code),
                    Toast.LENGTH_SHORT
                ).show()
            }
            true
        } catch (_: Exception) {
            Toast.makeText(context, R.string.handoff_open_failed, Toast.LENGTH_SHORT).show()
            false
        }
    }
}
