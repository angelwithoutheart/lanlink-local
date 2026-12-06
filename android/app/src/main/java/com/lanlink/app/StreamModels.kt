package com.lanlink.app

import android.content.Context
import android.content.Intent
import org.json.JSONObject

data class StreamStart(
    val streamId: Long,
    val monitorId: String,
    val width: Int,
    val height: Int,
    val fps: Int,
    val sps: ByteArray,
    val pps: ByteArray,
    val videoPort: Int
) {
    companion object {
        fun from(message: JSONObject): StreamStart? {
            val streamId = message.optLong("stream_id", 0L)
            if (streamId <= 0L || streamId > 0xFFFF_FFFFL) {
                return null
            }
            val width = message.optInt("width", 0)
            val height = message.optInt("height", 0)
            if (width <= 0 || height <= 0) {
                return null
            }
            val sps = decodeParameterSet(message.optString("sps"))
            val pps = decodeParameterSet(message.optString("pps"))
            if (sps == null || pps == null) {
                return null
            }
            return StreamStart(
                streamId = streamId,
                monitorId = message.optString("monitor_id"),
                width = width,
                height = height,
                fps = message.optInt("fps", 30).coerceIn(1, 120),
                sps = sps,
                pps = pps,
                videoPort = message.optInt("video_port", 47823)
            )
        }

        private fun decodeParameterSet(value: String): ByteArray? {
            if (value.isEmpty()) {
                return null
            }
            return try {
                LanLinkProtocol.b64Decode(value)
            } catch (_: Exception) {
                null
            }
        }
    }
}

data class StreamStop(
    val streamId: Long,
    val reason: String,
    val keepViewer: Boolean
) {
    companion object {
        fun from(message: JSONObject): StreamStop {
            return StreamStop(
                streamId = message.optLong("stream_id", 0L),
                reason = message.optString("reason").ifEmpty { "unknown" },
                keepViewer = message.optBoolean("keep_viewer", false)
            )
        }
    }
}

object StreamLauncher {
    fun launchInvite(context: Context, task: RemoteTask) {
        val monitorId = task.payload.optString("monitor_id")
        if (monitorId.isEmpty()) {
            return
        }
        val intent = Intent(context, StreamViewerActivity::class.java)
            .putExtra(StreamViewerActivity.EXTRA_MODE, StreamViewerActivity.MODE_INVITE)
            .putExtra(StreamViewerActivity.EXTRA_TASK_ID, task.taskId)
            .putExtra(StreamViewerActivity.EXTRA_MONITOR_ID, monitorId)
            .putExtra(
                StreamViewerActivity.EXTRA_MONITOR_LABEL,
                task.payload.optString("monitor_label")
            )
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        context.startActivity(intent)
    }

    fun launchRequest(context: Context, monitor: MonitorInfo) {
        val intent = Intent(context, StreamViewerActivity::class.java)
            .putExtra(StreamViewerActivity.EXTRA_MODE, StreamViewerActivity.MODE_REQUEST)
            .putExtra(StreamViewerActivity.EXTRA_MONITOR_ID, monitor.id)
            .putExtra(StreamViewerActivity.EXTRA_MONITOR_LABEL, monitor.label)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        context.startActivity(intent)
    }
}
