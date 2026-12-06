package com.lanlink.app

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager

data class PhoneBattery(val level: Int, val charging: Boolean) {
    companion object {
        /**
         * Reads the current charge. BatteryManager properties are the normal path;
         * the sticky battery intent is only a fallback for devices that return -1.
         */
        @Suppress("UnspecifiedRegisterReceiverFlag")
        fun read(context: Context): PhoneBattery? {
            val manager = context.getSystemService(Context.BATTERY_SERVICE) as? BatteryManager
            var level = manager?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) ?: -1
            var status = manager?.getIntProperty(BatteryManager.BATTERY_PROPERTY_STATUS) ?: -1
            var plugged = 0
            if (level !in 0..100 || status < 0) {
                val intent =
                    context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
                if (intent != null) {
                    if (level !in 0..100) {
                        level = levelFrom(intent)
                    }
                    if (status < 0) {
                        status = intent.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
                    }
                    plugged = intent.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0)
                }
            }
            if (level !in 0..100) {
                return null
            }
            return PhoneBattery(level, isCharging(status, plugged))
        }

        fun fromIntent(intent: Intent): PhoneBattery? {
            val level = levelFrom(intent)
            if (level !in 0..100) {
                return null
            }
            val status = intent.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
            val plugged = intent.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0)
            return PhoneBattery(level, isCharging(status, plugged))
        }

        private fun levelFrom(intent: Intent): Int {
            val raw = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
            val scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
            if (raw < 0 || scale <= 0 || raw > scale) {
                return -1
            }
            return (raw * 100 / scale).coerceIn(0, 100)
        }

        private fun isCharging(status: Int, plugged: Int): Boolean {
            return status == BatteryManager.BATTERY_STATUS_CHARGING ||
                status == BatteryManager.BATTERY_STATUS_FULL ||
                (status < 0 && plugged != 0)
        }
    }
}
