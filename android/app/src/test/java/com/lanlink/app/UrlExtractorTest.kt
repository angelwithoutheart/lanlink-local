package com.lanlink.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UrlExtractorTest {
    @Test
    fun extracts_url_from_surrounding_text_and_punctuation() {
        assertEquals(
            "https://example.com/watch?v=abc",
            UrlExtractor.firstHttpUrl("Смотри: https://example.com/watch?v=abc).")
        )
        assertEquals(
            "https://example.com/path",
            UrlExtractor.firstHttpUrl("(https://example.com/path), дальше текст")
        )
        assertEquals(
            "http://example.com/a?b=c",
            UrlExtractor.firstHttpUrl("\"http://example.com/a?b=c\" — ссылка")
        )
    }

    @Test
    fun skips_invalid_scheme_and_finds_next_http_url() {
        assertEquals(
            "https://good.example/path",
            UrlExtractor.firstHttpUrl("ftp://bad.example and then https://good.example/path.")
        )
        assertEquals(
            "https://good.example",
            UrlExtractor.firstHttpUrl("см. https:// и потом https://good.example;")
        )
    }

    @Test
    fun rejects_non_http_and_empty_input() {
        assertNull(UrlExtractor.firstHttpUrl(null))
        assertNull(UrlExtractor.firstHttpUrl(""))
        assertNull(UrlExtractor.firstHttpUrl("просто текст без ссылки"))
        assertNull(UrlExtractor.firstHttpUrl("javascript:alert(1)"))
        assertNull(UrlExtractor.firstHttpUrl("file:///C:/Windows"))
        assertNull(UrlExtractor.firstHttpUrl("https://"))
    }

    @Test
    fun validates_only_http_and_https_with_host() {
        assertTrue(UrlExtractor.isValidHttpUrl("https://example.com/path?q=1#frag"))
        assertTrue(UrlExtractor.isValidHttpUrl("http://192.168.1.10:47822"))
        assertFalse(UrlExtractor.isValidHttpUrl("https://exa mple.com"))
        assertFalse(UrlExtractor.isValidHttpUrl("ftp://example.com"))
        assertFalse(UrlExtractor.isValidHttpUrl("https://"))
    }
}
