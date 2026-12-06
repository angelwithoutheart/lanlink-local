package com.lanlink.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException

class LanLinkProtocolTest {
    @Test
    fun frame_has_8_byte_header_and_payload() {
        val payload = "{\"v\":1,\"t\":\"ping\"}".toByteArray(Charsets.UTF_8)
        val frame = LanLinkProtocol.encodeFrame(payload)

        assertEquals(8 + payload.size, frame.size)
        assertEquals(payload.size, LanLinkProtocol.decodeFrameHeader(frame.copyOfRange(0, 8)))
        assertArrayEquals(payload, frame.copyOfRange(8, frame.size))
        assertEquals(1, frame[4].toInt())
        assertEquals(0, frame[5].toInt())
    }

    @Test
    fun frame_header_rejects_bad_type_and_reserved_fields() {
        val frame = LanLinkProtocol.encodeFrame("{}".toByteArray(Charsets.UTF_8))
        val badType = frame.copyOfRange(0, 8).also { it[4] = 2 }
        assertThrows(IOException::class.java) {
            LanLinkProtocol.decodeFrameHeader(badType)
        }
        val badFlags = frame.copyOfRange(0, 8).also { it[5] = 1 }
        assertThrows(IOException::class.java) {
            LanLinkProtocol.decodeFrameHeader(badFlags)
        }
    }

    @Test
    fun frame_rejects_empty_and_oversized_payload() {
        assertThrows(IOException::class.java) {
            LanLinkProtocol.encodeFrame(ByteArray(0))
        }
        assertThrows(IOException::class.java) {
            LanLinkProtocol.encodeFrame(ByteArray(262_145))
        }
    }

    @Test
    fun base64url_has_no_padding_and_roundtrips() {
        val bytes = ByteArray(32) { index -> (index * 7 + 3).toByte() }
        val encoded = LanLinkProtocol.b64(bytes)

        assertFalse(encoded.contains('='))
        assertTrue(encoded.all { it.isLetterOrDigit() || it == '-' || it == '_' })
        assertArrayEquals(bytes, LanLinkProtocol.b64Decode(encoded))
    }

    @Test
    fun hmac_matches_rfc4231_test_case_2() {
        val key = "Jefe".toByteArray(Charsets.UTF_8)
        val message = "what do ya want for nothing?"
        val proof = LanLinkProtocol.b64(LanLinkProtocol.hmac(key, message))

        assertEquals("W9zBRr9gdU5qBCQmCJV1x1oAPwidJzmDnexYuWTsOEM", proof)
        assertTrue(LanLinkProtocol.verify(key, message, proof))
        assertFalse(LanLinkProtocol.verify(key, "$message!", proof))
    }
}
