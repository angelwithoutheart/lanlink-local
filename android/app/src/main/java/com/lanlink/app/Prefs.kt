package com.lanlink.app

import android.content.Context
import android.util.Base64
import java.security.SecureRandom

class Prefs(context: Context) {
    private val sp = context.applicationContext.getSharedPreferences("lanlink", Context.MODE_PRIVATE)

    var pcId: String?
        get() = sp.getString("pc_id", null)
        set(value) = sp.edit().putString("pc_id", value).apply()

    var pcName: String?
        get() = sp.getString("pc_name", null)
        set(value) = sp.edit().putString("pc_name", value).apply()

    var host: String?
        get() = sp.getString("host", null)
        set(value) = sp.edit().putString("host", value).apply()

    var port: Int
        get() = sp.getInt("port", 47822)
        set(value) = sp.edit().putInt("port", value).apply()

    var token: String?
        get() = sp.getString("token", null)
        set(value) = sp.edit().putString("token", value).apply()

    /**
     * Фоновый сервис — только осознанный opt-in. По умолчанию выключен,
     * чтобы в фоне не было резидентного процесса.
     */
    var backgroundEnabled: Boolean
        get() = sp.getBoolean("background_enabled", false)
        set(value) = sp.edit().putBoolean("background_enabled", value).apply()

    val isPaired: Boolean
        get() = !pcId.isNullOrEmpty() && !token.isNullOrEmpty()

    fun ensureDeviceId(): String {
        val existing = sp.getString("device_id", null)
        if (!existing.isNullOrEmpty()) {
            return existing
        }
        val bytes = ByteArray(16)
        SecureRandom().nextBytes(bytes)
        val id = Base64.encodeToString(
            bytes,
            Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING
        )
        sp.edit().putString("device_id", id).apply()
        return id
    }

    fun savePairing(pcId: String, pcName: String, host: String, port: Int, token: String) {
        sp.edit()
            .putString("pc_id", pcId)
            .putString("pc_name", pcName)
            .putString("host", host)
            .putInt("port", port)
            .putString("token", token)
            .apply()
    }

    fun clearPairing() {
        sp.edit()
            .remove("pc_id")
            .remove("pc_name")
            .remove("host")
            .remove("port")
            .remove("token")
            .apply()
    }
}
