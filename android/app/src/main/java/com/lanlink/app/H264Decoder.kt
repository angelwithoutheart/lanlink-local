package com.lanlink.app

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * MediaCodec H.264 decoder writing directly into a SurfaceView surface.
 * The decoder thread is separate from the UDP receive thread; frames are
 * queued in arrival order and rendered as soon as the codec produces output.
 */
class H264Decoder(
    surface: Surface,
    start: StreamStart,
    private val onFirstFrame: () -> Unit,
    private val onError: (String) -> Unit
) {
    private val codec: MediaCodec = configure(surface, start)
    private val queue = LinkedBlockingQueue<UdpVideoReceiver.VideoFrame>(QUEUE_FRAMES)
    private val bufferInfo = MediaCodec.BufferInfo()
    private var running = true
    private val thread = Thread({ decodeLoop() }, "lanlink-h264")

    fun start() {
        thread.start()
    }

    fun submit(frame: UdpVideoReceiver.VideoFrame) {
        if (!queue.offer(frame)) {
            // Keep the newest data: a slow decoder must not build an
            // unbounded backlog. Dropping a frame makes the receiver request
            // an IDR on the next gap.
            queue.poll()
            queue.offer(frame)
        }
    }

    fun stop() {
        running = false
        try {
            thread.join(1_500)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        try {
            codec.stop()
        } catch (_: Exception) {
        }
        try {
            codec.release()
        } catch (_: Exception) {
        }
    }

    private fun decodeLoop() {
        try {
            while (running) {
                drainOutput()
                if (!running) {
                    break
                }
                if (queue.isEmpty()) {
                    Thread.sleep(4)
                    continue
                }
                val inputIndex = codec.dequeueInputBuffer(10_000)
                if (inputIndex < 0) {
                    continue
                }
                val frame = queue.poll() ?: continue
                val input = codec.getInputBuffer(inputIndex) ?: continue
                input.clear()
                if (frame.data.size > input.remaining()) {
                    onError("H.264 access unit does not fit into the decoder input buffer")
                    return
                }
                input.put(frame.data)
                val flags = if (frame.keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                codec.queueInputBuffer(inputIndex, 0, frame.data.size, frame.ptsUs, flags)
            }
        } catch (error: Exception) {
            if (running) {
                onError("MediaCodec: ${error.message ?: error.javaClass.simpleName}")
            }
        }
    }

    private fun drainOutput() {
        var produced = false
        while (true) {
            val outputIndex = codec.dequeueOutputBuffer(bufferInfo, 0)
            when {
                outputIndex >= 0 -> {
                    codec.releaseOutputBuffer(outputIndex, true)
                    if (bufferInfo.size > 0 && !produced) {
                        produced = true
                        onFirstFrame()
                    }
                }
                outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> Unit
                outputIndex == MediaCodec.INFO_TRY_AGAIN_LATER -> break
                else -> break
            }
        }
    }

    private fun configure(surface: Surface, start: StreamStart): MediaCodec {
        val lowLatency = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
        return try {
            createConfigured(surface, start, lowLatency)
        } catch (first: Exception) {
            if (!lowLatency) {
                throw first
            }
            // Older vendor codecs may reject the low-latency flag.
            createConfigured(surface, start, false)
        }
    }

    private fun createConfigured(
        surface: Surface,
        start: StreamStart,
        lowLatency: Boolean
    ): MediaCodec {
        val format = MediaFormat.createVideoFormat(
            MediaFormat.MIMETYPE_VIDEO_AVC,
            start.width,
            start.height
        )
        format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, MAX_INPUT_SIZE)
        format.setInteger(MediaFormat.KEY_FRAME_RATE, start.fps)
        format.setByteBuffer("csd-0", ByteBuffer.wrap(annexB(start.sps)))
        format.setByteBuffer("csd-1", ByteBuffer.wrap(annexB(start.pps)))
        if (lowLatency) {
            format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        val codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        try {
            codec.configure(format, surface, null, 0)
            codec.start()
        } catch (error: Exception) {
            try {
                codec.release()
            } catch (_: Exception) {
            }
            throw error
        }
        return codec
    }

    private fun annexB(nal: ByteArray): ByteArray {
        if (nal.size >= 4 &&
            nal[0] == 0.toByte() &&
            nal[1] == 0.toByte() &&
            nal[2] == 0.toByte() &&
            nal[3] == 1.toByte()
        ) {
            return nal
        }
        if (nal.size >= 3 &&
            nal[0] == 0.toByte() &&
            nal[1] == 0.toByte() &&
            nal[2] == 1.toByte()
        ) {
            return byteArrayOf(0, 0, 0, 1) + nal
        }
        return byteArrayOf(0, 0, 0, 1) + nal
    }

    companion object {
        private const val QUEUE_FRAMES = 8
        private const val MAX_INPUT_SIZE = 2 * 1024 * 1024
    }
}
