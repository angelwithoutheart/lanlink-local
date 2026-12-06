package com.lanlink.app

object HandoffTimecode {
    /**
     * ММ:СС до часа, ЧЧ:ММ:СС начиная с часа. Отрицательные значения → 00:00.
     */
    fun format(positionMs: Long): String {
        val totalSeconds = if (positionMs <= 0) 0 else positionMs / 1000
        val hours = totalSeconds / 3600
        val minutes = (totalSeconds % 3600) / 60
        val seconds = totalSeconds % 60
        return if (hours > 0) {
            "%02d:%02d:%02d".format(hours, minutes, seconds)
        } else {
            "%02d:%02d".format(minutes, seconds)
        }
    }

    /**
     * По протоколу таймкод показываем только когда ПК не переписал URL
     * (open_url совпадает с исходным url) и позиция положительная.
     */
    fun forHandoff(openUrl: String, url: String, positionMs: Long): String? {
        if (positionMs <= 0 || openUrl.isBlank() || openUrl != url) {
            return null
        }
        return format(positionMs)
    }
}
