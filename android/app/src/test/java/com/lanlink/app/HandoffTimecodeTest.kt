package com.lanlink.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class HandoffTimecodeTest {
    @Test
    fun formats_minutes_and_hours() {
        assertEquals("00:00", HandoffTimecode.format(0))
        assertEquals("05:51", HandoffTimecode.format(351_420))
        assertEquals("01:05", HandoffTimecode.format(65_000))
        assertEquals("01:00:00", HandoffTimecode.format(3_600_000))
        assertEquals("12:34:56", HandoffTimecode.format(45_296_000))
    }

    @Test
    fun shows_timecode_only_when_pc_kept_original_url() {
        assertEquals(
            "05:51",
            HandoffTimecode.forHandoff(
                openUrl = "https://example.com/watch",
                url = "https://example.com/watch",
                positionMs = 351_420
            )
        )
        assertNull(
            HandoffTimecode.forHandoff(
                openUrl = "https://youtube.com/watch?t=351",
                url = "https://youtube.com/watch",
                positionMs = 351_420
            )
        )
        assertNull(
            HandoffTimecode.forHandoff(
                openUrl = "https://example.com/watch",
                url = "https://example.com/watch",
                positionMs = 0
            )
        )
    }
}
