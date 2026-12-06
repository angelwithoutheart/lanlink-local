package com.lanlink.app

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import java.io.InputStream

/**
 * A shared file whose descriptor is opened while ShareActivity still owns the
 * URI read grant. The descriptor travels to FileUploadService, so the upload
 * survives the activity finishing and the incoming URI grant being revoked.
 */
class StagedUpload private constructor(
    val name: String,
    val size: Long,
    val mime: String,
    private val descriptor: ParcelFileDescriptor
) : AutoCloseable {
    fun openStream(): InputStream = ParcelFileDescriptor.AutoCloseInputStream(descriptor)

    override fun close() {
        try {
            descriptor.close()
        } catch (_: Exception) {
        }
    }

    companion object {
        fun prepare(context: Context, uri: Uri): StagedUpload {
            val resolver = context.contentResolver
            val displayName = queryDisplayName(resolver, uri)
            val name = FileTransferProtocol.sanitizeFileName(displayName)
            var size = querySize(resolver, uri)
            val descriptor = resolver.openFileDescriptor(uri, "r")
                ?: throw LinkException("file_unreadable", "Не удалось открыть файл")
            try {
                if (size < 0) {
                    size = descriptor.statSize
                }
                if (size < 0) {
                    throw LinkException("file_unknown_size", "Не удалось определить размер файла")
                }
                if (size > FileTransferProtocol.MAX_FILE_BYTES) {
                    throw LinkException("file_too_large", "Файл больше 4 ГиБ")
                }
                val mime = resolver.getType(uri)
                    ?.takeIf { it.contains('/') && it.length <= 128 }
                    ?: FileTransferProtocol.mimeForName(name)
                return StagedUpload(name, size, mime, descriptor)
            } catch (error: Exception) {
                try {
                    descriptor.close()
                } catch (_: Exception) {
                }
                throw error
            }
        }

        private fun queryDisplayName(resolver: ContentResolver, uri: Uri): String {
            var name = uri.lastPathSegment?.substringAfterLast('/') ?: "file"
            try {
                resolver.query(
                    uri,
                    arrayOf(OpenableColumns.DISPLAY_NAME),
                    null,
                    null,
                    null
                )?.use { cursor ->
                    if (cursor.moveToFirst()) {
                        val index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                        if (index >= 0 && !cursor.isNull(index)) {
                            name = cursor.getString(index)
                        }
                    }
                }
            } catch (_: Exception) {
            }
            return name
        }

        private fun querySize(resolver: ContentResolver, uri: Uri): Long {
            try {
                resolver.query(
                    uri,
                    arrayOf(OpenableColumns.SIZE),
                    null,
                    null,
                    null
                )?.use { cursor ->
                    if (cursor.moveToFirst()) {
                        val index = cursor.getColumnIndex(OpenableColumns.SIZE)
                        if (index >= 0 && !cursor.isNull(index)) {
                            return cursor.getLong(index)
                        }
                    }
                }
            } catch (_: Exception) {
            }
            return -1L
        }
    }
}
