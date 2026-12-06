package com.lanlink.app

import android.app.Activity
import android.os.Bundle
import android.widget.Toast

/**
 * Visible helper used by the PC -> Android notification action. On Android
 * 10+ background clipboard writes are restricted, but a visible, focused
 * Activity is allowed to perform the same action after the user taps it.
 */
class ClipboardApplyActivity : Activity() {
    private var applied = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || applied) {
            return
        }
        applied = true
        val text = intent?.getStringExtra(EXTRA_TEXT).orEmpty()
        if (text.isEmpty()) {
            finish()
            return
        }
        val ok = ClipboardBridge.write(this, text)
        Toast.makeText(
            this,
            if (ok) R.string.clipboard_copied else R.string.clipboard_copy_failed,
            Toast.LENGTH_SHORT
        ).show()
        finish()
    }

    companion object {
        const val EXTRA_TEXT = "text"
    }
}
