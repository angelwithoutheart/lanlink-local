package com.lanlink.app

import org.json.JSONObject
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream

/**
 * On-demand file channel (TCP 47824). The authenticated control connection
 * (47822) carries a one-time token and metadata; the file channel starts with
 * `LNLF`, a one-byte token length and the UTF-8 token.
 */
object FileTransferProtocol {
    const val PORT = 47824
    const val MAX_CLIPBOARD_BYTES = 64 * 1024
    const val MAX_FILE_BYTES = 4L * 1024 * 1024 * 1024
    const val STATUS_OK: Int = 0
    const val STATUS_SIZE_MISMATCH: Int = 1
    const val STATUS_IO_ERROR: Int = 2
    const val STATUS_BAD_TOKEN: Int = 3
    private val MAGIC = byteArrayOf(0x4C, 0x4E, 0x4C, 0x46)

    fun writeHandshake(output: OutputStream, token: String) {
        val bytes = token.toByteArray(Charsets.US_ASCII)
        require(bytes.isNotEmpty() && bytes.size <= 128) { "invalid file token" }
        output.write(MAGIC)
        output.write(bytes.size)
        output.write(bytes)
        output.flush()
    }

    fun writeHandshake(output: DataOutputStream, token: String) {
        writeHandshake(output as OutputStream, token)
    }

    fun verifyHandshake(input: InputStream, token: String) {
        val magic = ByteArray(4)
        DataInputStream(input).readFully(magic)
        if (!magic.contentEquals(MAGIC)) {
            throw LinkException("bad_file_handshake", "Компьютер не подтвердил файловый канал")
        }
        val length = input.read()
        if (length <= 0 || length > 128) {
            throw LinkException("bad_file_handshake", "Некорректный файловый токен")
        }
        val bytes = ByteArray(length)
        DataInputStream(input).readFully(bytes)
        val actual = String(bytes, Charsets.US_ASCII)
        if (actual != token) {
            throw LinkException("bad_file_token", "Компьютер отклонил файловый токен")
        }
    }

    fun readStatus(input: InputStream): Int {
        val status = input.read()
        if (status < 0) {
            throw LinkException("file_closed", "Компьютер закрыл файловый канал")
        }
        return status
    }

    fun statusError(status: Int): String = when (status) {
        STATUS_SIZE_MISMATCH -> "Размер файла не совпал"
        STATUS_IO_ERROR -> "Ошибка записи файла"
        STATUS_BAD_TOKEN -> "Компьютер отклонил файловый токен"
        else -> "Ошибка файлового канала ($status)"
    }

    fun sanitizeFileName(raw: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\')
            .trim()
            .trim('.')
        val cleaned = buildString {
            for (character in base) {
                if (character.isISOControl() || character in "<>:\"\\|?*") {
                    append('_')
                } else {
                    append(character)
                }
            }
        }.trim().trimEnd('.').trim()
        if (cleaned.isEmpty()) {
            return "file"
        }
        val dot = cleaned.lastIndexOf('.')
        val stem = if (dot > 0 && dot < cleaned.length - 1) cleaned.substring(0, dot) else cleaned
        val extension = if (dot > 0 && dot < cleaned.length - 1) {
            cleaned.substring(dot + 1).take(20)
        } else {
            ""
        }
        val reserved = setOf(
            "CON", "PRN", "AUX", "NUL",
            "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
            "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"
        )
        var safeStem = stem.take(179 - extension.length - 1).trim().trimEnd('.')
        if (safeStem.isEmpty()) {
            safeStem = "file"
        }
        if (reserved.contains(safeStem.uppercase())) {
            safeStem = "_$safeStem"
        }
        return if (extension.isEmpty()) safeStem else "$safeStem.$extension"
    }

    fun mimeForName(name: String): String {
        return when (name.substringAfterLast('.', "").lowercase()) {
            "txt", "log", "md" -> "text/plain"
            "html", "htm" -> "text/html"
            "css" -> "text/css"
            "csv" -> "text/csv"
            "json" -> "application/json"
            "xml" -> "application/xml"
            "pdf" -> "application/pdf"
            "png" -> "image/png"
            "jpg", "jpeg" -> "image/jpeg"
            "gif" -> "image/gif"
            "webp" -> "image/webp"
            "svg" -> "image/svg+xml"
            "mp3" -> "audio/mpeg"
            "m4a" -> "audio/mp4"
            "wav" -> "audio/wav"
            "mp4" -> "video/mp4"
            "webm" -> "video/webm"
            "mkv" -> "video/x-matroska"
            "zip" -> "application/zip"
            "7z" -> "application/x-7z-compressed"
            "rar" -> "application/vnd.rar"
            "doc" -> "application/msword"
            "docx" -> "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            "xls" -> "application/vnd.ms-excel"
            "xlsx" -> "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            "ppt" -> "application/vnd.ms-powerpoint"
            "pptx" -> "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            "apk" -> "application/vnd.android.package-archive"
            else -> "application/octet-stream"
        }
    }

    fun formatSize(bytes: Long): String {
        val kib = 1024.0
        val mib = kib * 1024.0
        val gib = mib * 1024.0
        return when {
            bytes >= gib -> String.format("%.1f ГиБ", bytes / gib)
            bytes >= mib -> String.format("%.1f МиБ", bytes / mib)
            bytes >= kib -> String.format("%.1f КиБ", bytes / kib)
            else -> "$bytes Б"
        }
    }
}

data class FileOffer(
    val transferId: String,
    val token: String,
    val port: Int,
    val name: String,
    val size: Long,
    val mime: String
) {
    companion object {
        fun from(message: JSONObject): FileOffer? {
            if (message.optString("direction") != "to_phone") {
                return null
            }
            val transferId = message.optString("transfer_id")
            val token = message.optString("token")
            val rawName = message.optString("name")
            val size = message.optLong("size", -1L)
            val port = message.optInt("port", -1)
            if (transferId.isEmpty() || token.isEmpty() || token.length > 128) {
                return null
            }
            if (rawName.isEmpty() || size < 0 || size > FileTransferProtocol.MAX_FILE_BYTES) {
                return null
            }
            if (port !in 1..65535) {
                return null
            }
            val name = FileTransferProtocol.sanitizeFileName(rawName)
            val mime = message.optString("mime")
                .ifEmpty { FileTransferProtocol.mimeForName(name) }
            return FileOffer(transferId, token, port, name, size, mime)
        }
    }
}
