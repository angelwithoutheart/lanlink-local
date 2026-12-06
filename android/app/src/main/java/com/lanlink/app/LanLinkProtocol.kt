package com.lanlink.app

import org.json.JSONObject
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

class LinkException(val code: String, message: String) : IOException(message)

object LanLinkProtocol {
    private const val MAX_FRAME = 262144
    private const val FRAME_TYPE_JSON = 1
    private val encoder = Base64.getUrlEncoder().withoutPadding()
    private val decoder = Base64.getUrlDecoder()

    /**
     * Чистое кодирование кадра без android.util.Base64/JSONObject:
     * используется и в приложении, и в JVM unit-тестах.
     */
    fun encodeFrame(payload: ByteArray): ByteArray {
        if (payload.isEmpty() || payload.size > MAX_FRAME) {
            throw IOException("Frame too large")
        }
        val frame = ByteArray(8 + payload.size)
        frame[0] = (payload.size and 0xFF).toByte()
        frame[1] = ((payload.size ushr 8) and 0xFF).toByte()
        frame[2] = ((payload.size ushr 16) and 0xFF).toByte()
        frame[3] = ((payload.size ushr 24) and 0xFF).toByte()
        frame[4] = FRAME_TYPE_JSON.toByte()
        payload.copyInto(frame, 8)
        return frame
    }

    /**
     * Проверяет 8-байтовый заголовок и возвращает длину JSON-полезной нагрузки.
     * Бросает IOException на неизвестный тип, резервные поля или плохую длину.
     */
    fun decodeFrameHeader(header: ByteArray): Int {
        if (header.size != 8) {
            throw IOException("Invalid frame header")
        }
        val length = (header[0].toInt() and 0xFF) or
            ((header[1].toInt() and 0xFF) shl 8) or
            ((header[2].toInt() and 0xFF) shl 16) or
            ((header[3].toInt() and 0xFF) shl 24)
        val type = header[4].toInt() and 0xFF
        if (type != FRAME_TYPE_JSON) {
            throw IOException("Unsupported frame type $type")
        }
        if (length <= 0 || length > MAX_FRAME) {
            throw IOException("Invalid frame length $length")
        }
        if (header[5].toInt() != 0 || header[6].toInt() != 0 || header[7].toInt() != 0) {
            throw IOException("Reserved frame fields are non-zero")
        }
        return length
    }

    fun writeFrame(output: DataOutputStream, message: JSONObject) {
        val frame = encodeFrame(message.toString().toByteArray(Charsets.UTF_8))
        output.write(frame)
        output.flush()
    }

    fun readFrame(input: DataInputStream): JSONObject {
        val header = ByteArray(8)
        input.readFully(header)
        val length = decodeFrameHeader(header)
        val payload = ByteArray(length)
        input.readFully(payload)
        return try {
            JSONObject(String(payload, Charsets.UTF_8))
        } catch (error: Exception) {
            throw IOException("Invalid JSON frame", error)
        }
    }

    fun randomB64(size: Int): String {
        val bytes = ByteArray(size)
        SecureRandom().nextBytes(bytes)
        return b64(bytes)
    }

    fun b64(bytes: ByteArray): String = encoder.encodeToString(bytes)

    fun b64Decode(value: String): ByteArray = decoder.decode(value.trim())

    fun hmac(key: ByteArray, message: String): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key, "HmacSHA256"))
        return mac.doFinal(message.toByteArray(Charsets.UTF_8))
    }

    fun verify(key: ByteArray, message: String, proof: String): Boolean {
        return try {
            MessageDigest.isEqual(hmac(key, message), b64Decode(proof))
        } catch (_: Exception) {
            false
        }
    }

    fun errorFrom(message: JSONObject): LinkException? {
        if (message.optString("t") != "error") {
            return null
        }
        val code = message.optString("code").ifEmpty { "internal_error" }
        val text = message.optString("message").ifEmpty { code }
        return LinkException(code, text)
    }
}
