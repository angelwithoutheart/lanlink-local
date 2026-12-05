package com.lanlink.app

import android.util.Base64
import org.json.JSONObject
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

class LinkException(val code: String, message: String) : IOException(message)

object LanLinkProtocol {
    private const val MAX_FRAME = 65536
    private const val FRAME_TYPE_JSON = 1

    fun writeFrame(output: DataOutputStream, message: JSONObject) {
        val payload = message.toString().toByteArray(Charsets.UTF_8)
        if (payload.size > MAX_FRAME) {
            throw IOException("Frame too large")
        }
        val header = ByteArray(8)
        header[0] = (payload.size and 0xFF).toByte()
        header[1] = ((payload.size ushr 8) and 0xFF).toByte()
        header[2] = ((payload.size ushr 16) and 0xFF).toByte()
        header[3] = ((payload.size ushr 24) and 0xFF).toByte()
        header[4] = FRAME_TYPE_JSON.toByte()
        output.write(header)
        output.write(payload)
        output.flush()
    }

    fun readFrame(input: DataInputStream): JSONObject {
        val header = ByteArray(8)
        input.readFully(header)
        val length = (header[0].toInt() and 0xFF) or
            ((header[1].toInt() and 0xFF) shl 8) or
            ((header[2].toInt() and 0xFF) shl 16) or
            ((header[3].toInt() and 0xFF) shl 24)
        val type = header[4].toInt() and 0xFF
        if (type != FRAME_TYPE_JSON) {
            throw IOException("Unsupported frame type $type")
        }
        if (length < 0 || length > MAX_FRAME) {
            throw IOException("Invalid frame length $length")
        }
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

    fun b64(bytes: ByteArray): String {
        return Base64.encodeToString(bytes, Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING)
    }

    fun b64Decode(value: String): ByteArray {
        val padded = when (value.length % 4) {
            2 -> "$value=="
            3 -> "$value="
            else -> value
        }
        return Base64.decode(padded, Base64.URL_SAFE or Base64.NO_WRAP)
    }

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
