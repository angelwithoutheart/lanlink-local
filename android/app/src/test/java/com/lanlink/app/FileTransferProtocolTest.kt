package com.lanlink.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream

class FileTransferProtocolTest {
    @Test
    fun file_name_is_flat_and_safe() {
        assertEquals("passwd", FileTransferProtocol.sanitizeFileName("../../etc/passwd"))
        assertEquals("a_b_c_d.txt", FileTransferProtocol.sanitizeFileName("a<b>c:d.txt"))
        assertEquals("name", FileTransferProtocol.sanitizeFileName("  ..name...  "))
        assertEquals("_CON.txt", FileTransferProtocol.sanitizeFileName("CON.txt"))
        assertEquals("file", FileTransferProtocol.sanitizeFileName(""))
    }

    @Test
    fun long_name_keeps_extension() {
        val name = "x".repeat(400) + ".pdf"
        val sanitized = FileTransferProtocol.sanitizeFileName(name)
        assertTrue(sanitized.endsWith(".pdf"))
        assertTrue(sanitized.toByteArray(Charsets.UTF_8).size <= 180)
    }

    @Test
    fun handshake_roundtrips_the_one_time_token() {
        val token = LanLinkProtocol.randomB64(24)
        val buffer = ByteArrayOutputStream()
        FileTransferProtocol.writeHandshake(buffer, token)
        FileTransferProtocol.verifyHandshake(ByteArrayInputStream(buffer.toByteArray()), token)
    }

    @Test
    fun mime_fallback_uses_extension() {
        assertEquals("application/pdf", FileTransferProtocol.mimeForName("report.PDF"))
        assertEquals("image/png", FileTransferProtocol.mimeForName("shot.png"))
        assertEquals("application/octet-stream", FileTransferProtocol.mimeForName("blob"))
    }
}
