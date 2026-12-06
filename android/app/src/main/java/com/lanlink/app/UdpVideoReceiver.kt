package com.lanlink.app

import android.os.SystemClock
import android.util.Log
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Receives H.264 access units from UDP/47823 and reassembles each frame from
 * its 1200-byte fragments. Delivery is strictly ordered by frame_id; a gap or
 * an incomplete frame triggers a PLI and drops P-frames until the next IDR.
 */
class UdpVideoReceiver(
    private val socket: DatagramSocket,
    private val streamId: Long,
    private val expectedSource: InetAddress?,
    private val onFrame: (VideoFrame) -> Unit,
    private val onLoss: () -> Unit
) {
    class VideoFrame(val data: ByteArray, val keyframe: Boolean, val ptsUs: Long)

    @Volatile
    private var running = true
    private val thread = Thread({ receiveLoop() }, "lanlink-video-udp")

    fun start() {
        thread.start()
    }

    fun stop() {
        running = false
        try {
            thread.join(1_000)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }

    private fun receiveLoop() {
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_AUDIO)
        val buffer = ByteArray(MAX_PACKET)
        var currentId = -1L
        var currentCount = 0
        var currentKeyframe = false
        var currentPts = 0L
        var currentStartedAt = 0L
        var parts: Array<ByteArray?>? = null
        var received = 0
        var lastDelivered = -1L
        var waitingKeyframe = true
        var lastPliAt = 0L

        fun signalLoss() {
            val now = SystemClock.elapsedRealtime()
            if (now - lastPliAt >= PLI_INTERVAL_MS) {
                lastPliAt = now
                onLoss()
            }
        }

        fun resetFrame() {
            currentId = -1L
            currentCount = 0
            parts = null
            received = 0
            currentStartedAt = 0L
        }

        while (running) {
            val packet = DatagramPacket(buffer, buffer.size)
            try {
                socket.receive(packet)
            } catch (_: SocketTimeoutException) {
                val now = SystemClock.elapsedRealtime()
                if (currentId >= 0 && now - currentStartedAt >= INCOMPLETE_TIMEOUT_MS) {
                    Log.w(TAG, "frame $currentId incomplete; requesting IDR")
                    resetFrame()
                    waitingKeyframe = true
                    signalLoss()
                }
                continue
            } catch (_: SocketException) {
                break
            }
            if (!running) {
                break
            }
            if (packet.port != VIDEO_PORT) {
                continue
            }
            if (expectedSource != null && packet.address != expectedSource) {
                continue
            }
            val offset = packet.offset
            val length = packet.length
            if (length < HEADER_LEN) {
                continue
            }
            val data = packet.data
            val packetStream = u32(data, offset)
            if (packetStream != streamId) {
                continue
            }
            val frameId = u32(data, offset + 4)
            val ptsUs = i64(data, offset + 8)
            val fragmentIndex = u16(data, offset + 16)
            val fragmentCount = u16(data, offset + 18)
            val payloadLength = u16(data, offset + 20)
            val flags = data[offset + 22].toInt() and 0xFF
            val version = data[offset + 23].toInt() and 0xFF
            if (version != 1 ||
                fragmentCount !in 1..MAX_FRAGMENTS ||
                fragmentIndex >= fragmentCount ||
                payloadLength > MAX_PAYLOAD ||
                HEADER_LEN + payloadLength > length
            ) {
                continue
            }
            if (frameId <= lastDelivered) {
                continue
            }

            val keyframe = flags and FLAG_KEYFRAME != 0
            if (frameId != currentId) {
                if (currentId >= 0 || (lastDelivered >= 0 && frameId != lastDelivered + 1)) {
                    resetFrame()
                    waitingKeyframe = true
                    signalLoss()
                } else {
                    resetFrame()
                }
                currentId = frameId
                currentCount = fragmentCount
                currentKeyframe = keyframe
                currentPts = ptsUs
                currentStartedAt = SystemClock.elapsedRealtime()
                parts = arrayOfNulls(fragmentCount)
                received = 0
            }
            if (currentId != frameId || currentCount != fragmentCount) {
                continue
            }
            val slot = parts ?: continue
            if (slot[fragmentIndex] != null) {
                continue
            }
            slot[fragmentIndex] = data.copyOfRange(
                offset + HEADER_LEN,
                offset + HEADER_LEN + payloadLength
            )
            received++
            if (received < currentCount) {
                continue
            }

            var total = 0
            for (part in slot) {
                if (part == null) {
                    total = -1
                    break
                }
                total += part.size
            }
            if (total <= 0 || total > MAX_ACCESS_UNIT) {
                resetFrame()
                waitingKeyframe = true
                signalLoss()
                continue
            }
            if (waitingKeyframe && !currentKeyframe) {
                resetFrame()
                signalLoss()
                continue
            }
            val accessUnit = ByteArray(total)
            var position = 0
            for (part in slot) {
                if (part == null) {
                    continue
                }
                part.copyInto(accessUnit, position)
                position += part.size
            }
            if (currentKeyframe) {
                waitingKeyframe = false
            }
            lastDelivered = currentId
            onFrame(VideoFrame(accessUnit, currentKeyframe, currentPts))
            resetFrame()
        }
    }

    private fun u16(data: ByteArray, offset: Int): Int {
        return ((data[offset].toInt() and 0xFF) shl 8) or
            (data[offset + 1].toInt() and 0xFF)
    }

    private fun u32(data: ByteArray, offset: Int): Long {
        return ((data[offset].toLong() and 0xFF) shl 24) or
            ((data[offset + 1].toLong() and 0xFF) shl 16) or
            ((data[offset + 2].toLong() and 0xFF) shl 8) or
            (data[offset + 3].toLong() and 0xFF)
    }

    private fun i64(data: ByteArray, offset: Int): Long {
        return ByteBuffer.wrap(data, offset, 8)
            .order(ByteOrder.BIG_ENDIAN)
            .long
            .coerceAtLeast(0L)
    }

    companion object {
        private const val TAG = "LanLinkVideo"
        private const val VIDEO_PORT = 47823
        private const val HEADER_LEN = 24
        private const val MAX_PAYLOAD = 1200
        private const val MAX_FRAGMENTS = 3500
        private const val MAX_ACCESS_UNIT = 4 * 1024 * 1024
        private const val MAX_PACKET = HEADER_LEN + MAX_PAYLOAD
        private const val PLI_INTERVAL_MS = 300L
        private const val INCOMPLETE_TIMEOUT_MS = 180L
        private const val FLAG_KEYFRAME = 1
    }
}
