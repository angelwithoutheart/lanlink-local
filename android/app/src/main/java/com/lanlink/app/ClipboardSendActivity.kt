package com.lanlink.app

import android.app.Activity
import android.os.Bundle
import android.widget.Toast

/**
 * Transparent Activity behind the Quick Settings clipboard tile. Android 10+
 * only allows clipboard reads from a focused window, so the read happens after
 * the window gains focus rather than in onCreate.
 */
class ClipboardSendActivity : Activity() {
    private var started = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || started) {
            return
        }
        started = true
        ClipboardSender.send(this, text = null) { ok, detail ->
            val message = when {
                ok -> getString(R.string.clipboard_sent)
                detail != null -> getString(R.string.clipboard_send_failed, detail)
                else -> getString(R.string.clipboard_send_failed, "неизвестная ошибка")
            }
            Toast.makeText(this, message, Toast.LENGTH_LONG).show()
            finish()
        }
    }
}
