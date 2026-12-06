package com.lanlink.app

import java.net.URI

/**
 * Достаёт первый http/https URL из произвольного текста Share Intent.
 * Хвостовая пунктуация и кавычки отбрасываются, текст вокруг игнорируется.
 */
object UrlExtractor {
    private const val MAX_URL_LENGTH = 8192
    private const val TRAILING = ".,;:!?)]}>»”’\"'…"
    private const val LEADING = "([{<«“„'\""

    fun firstHttpUrl(text: String?): String? {
        if (text.isNullOrBlank()) {
            return null
        }
        var from = 0
        while (from < text.length) {
            val http = indexOfIgnoreCase(text, "http://", from)
            val https = indexOfIgnoreCase(text, "https://", from)
            val start = when {
                http < 0 -> https
                https < 0 -> http
                else -> minOf(http, https)
            }
            if (start < 0) {
                return null
            }
            var end = start
            while (end < text.length) {
                val char = text[end]
                if (char.isWhitespace() || char.isISOControl()) {
                    break
                }
                end++
            }
            val candidate = trimCandidate(text.substring(start, end))
            if (isValidHttpUrl(candidate)) {
                return candidate
            }
            from = start + 4
        }
        return null
    }

    fun isValidHttpUrl(value: String): Boolean {
        if (value.length !in 8..MAX_URL_LENGTH) {
            return false
        }
        if (value.any { it.isWhitespace() || it.isISOControl() }) {
            return false
        }
        val uri = try {
            URI(value)
        } catch (_: Exception) {
            return false
        }
        val scheme = uri.scheme?.lowercase() ?: return false
        if (scheme != "http" && scheme != "https") {
            return false
        }
        return !uri.host.isNullOrEmpty()
    }

    private fun trimCandidate(raw: String): String {
        var value = raw
        while (value.isNotEmpty() && value.first() in LEADING) {
            value = value.drop(1)
        }
        while (value.isNotEmpty() && value.last() in TRAILING) {
            value = value.dropLast(1)
        }
        return value
    }

    private fun indexOfIgnoreCase(text: String, needle: String, from: Int): Int {
        if (from > text.length - needle.length) {
            return -1
        }
        for (index in from..text.length - needle.length) {
            if (text.regionMatches(index, needle, 0, needle.length, ignoreCase = true)) {
                return index
            }
        }
        return -1
    }
}
