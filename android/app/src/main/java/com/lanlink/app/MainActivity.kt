package com.lanlink.app

import android.Manifest
import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.View
import android.widget.AdapterView
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.Spinner
import android.widget.TextView
import android.widget.Toast

class MainActivity : Activity() {
    companion object {
        @Volatile
        var isVisible = false

        private const val REQUEST_NOTIFICATIONS = 11
    }

    private lateinit var prefs: Prefs
    private lateinit var statusView: TextView
    private lateinit var pcSpinner: Spinner
    private lateinit var codeInput: EditText
    private lateinit var pairButton: Button
    private lateinit var scanButton: Button
    private lateinit var forgetButton: Button
    private lateinit var pairHint: TextView
    private lateinit var monitorsTitle: TextView
    private lateinit var monitorsText: TextView
    private lateinit var spinnerAdapter: ArrayAdapter<String>

    private var found = emptyList<PcAnnounce>()
    private var scanning = false
    private var pairing = false
    private var receiverRegistered = false

    private val statusReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            val status = intent?.getStringExtra(LinkService.EXTRA_STATUS) ?: return
            val connected = intent.getBooleanExtra(LinkService.EXTRA_CONNECTED, false)
            statusView.text = status
            statusView.setTextColor(
                getColor(if (connected) R.color.lanlink_blue_dark else R.color.lanlink_text)
            )
            val monitors = intent.getStringExtra(LinkService.EXTRA_MONITORS)
            if (!monitors.isNullOrBlank()) {
                monitorsTitle.visibility = View.VISIBLE
                monitorsText.visibility = View.VISIBLE
                monitorsText.text = monitors
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        prefs = Prefs(this)

        statusView = findViewById(R.id.statusText)
        pcSpinner = findViewById(R.id.pcSpinner)
        codeInput = findViewById(R.id.codeInput)
        pairButton = findViewById(R.id.pairButton)
        scanButton = findViewById(R.id.scanButton)
        forgetButton = findViewById(R.id.forgetButton)
        pairHint = findViewById(R.id.pairHint)
        monitorsTitle = findViewById(R.id.monitorsTitle)
        monitorsText = findViewById(R.id.monitorsText)

        spinnerAdapter = ArrayAdapter<String>(
            this,
            android.R.layout.simple_spinner_item,
            mutableListOf()
        ).apply {
            setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item)
        }
        pcSpinner.adapter = spinnerAdapter
        pcSpinner.onItemSelectedListener = object : AdapterView.OnItemSelectedListener {
            override fun onItemSelected(
                parent: AdapterView<*>?,
                view: View?,
                position: Int,
                id: Long
            ) {
                updatePairAvailability()
            }

            override fun onNothingSelected(parent: AdapterView<*>?) {
                pairButton.isEnabled = false
            }
        }

        scanButton.setOnClickListener { scan() }
        pairButton.setOnClickListener { pair() }
        forgetButton.setOnClickListener { forgetComputer() }

        if (prefs.isPaired) {
            showPairedState()
        } else {
            showNotPairedState()
            statusView.postDelayed({ scan() }, 450)
        }
        requestNotificationPermission()
    }

    override fun onStart() {
        super.onStart()
        isVisible = true
        if (!receiverRegistered) {
            val filter = IntentFilter(LinkService.ACTION_STATUS)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(statusReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                @Suppress("DEPRECATION")
                registerReceiver(statusReceiver, filter)
            }
            receiverRegistered = true
        }
        if (prefs.isPaired) {
            startLinkService()
        }
    }

    override fun onStop() {
        isVisible = false
        if (receiverRegistered) {
            try {
                unregisterReceiver(statusReceiver)
            } catch (_: IllegalArgumentException) {
            }
            receiverRegistered = false
        }
        super.onStop()
    }

    private fun showPairedState() {
        statusView.text = "Сопряжено: ${prefs.pcName ?: "компьютер"}"
        statusView.setTextColor(getColor(R.color.lanlink_text))
        forgetButton.visibility = View.VISIBLE
        monitorsTitle.visibility = View.VISIBLE
        monitorsText.visibility = View.VISIBLE
        monitorsText.text = "Список мониторов появится после подключения."
        pairHint.text = "Чтобы пересопрячь, откройте окно сопряжения на ПК и введите новый код."
    }

    private fun showNotPairedState() {
        statusView.text = getString(R.string.status_not_paired)
        statusView.setTextColor(getColor(R.color.lanlink_text))
        forgetButton.visibility = View.GONE
        monitorsTitle.visibility = View.GONE
        monitorsText.visibility = View.GONE
        pairHint.text = getString(R.string.pair_hint)
    }

    private fun scan() {
        if (scanning || pairing) {
            return
        }
        scanning = true
        scanButton.isEnabled = false
        pairButton.isEnabled = false
        statusView.text = "Поиск компьютеров в локальной сети…"
        Thread({
            try {
                val result = Discovery.scan(
                    prefs.ensureDeviceId(),
                    deviceName(),
                    2_200
                )
                runOnUiThreadSafely {
                    scanning = false
                    scanButton.isEnabled = true
                    found = result
                    updatePcList()
                }
            } catch (error: Exception) {
                runOnUiThreadSafely {
                    scanning = false
                    scanButton.isEnabled = true
                    statusView.text = "Не удалось выполнить поиск: ${error.message}"
                    updatePairAvailability()
                }
            }
        }, "lanlink-discovery").start()
    }

    private fun updatePcList() {
        spinnerAdapter.clear()
        spinnerAdapter.addAll(
            found.map { pc ->
                buildString {
                    append(pc.name)
                    append(" · ")
                    append(pc.host)
                    if (pc.pairingOpen) {
                        append(" · сопряжение открыто")
                    }
                }
            }
        )
        spinnerAdapter.notifyDataSetChanged()
        if (found.isEmpty()) {
            statusView.text = "Компьютеры не найдены. Проверьте, что оба устройства в одной Wi-Fi сети."
        } else {
            val selectedIndex = found.indexOfFirst { it.pairingOpen }.coerceAtLeast(0)
            pcSpinner.setSelection(selectedIndex)
            statusView.text = "Найдено компьютеров: ${found.size}"
        }
        updatePairAvailability()
    }

    private fun updatePairAvailability() {
        val pc = found.getOrNull(pcSpinner.selectedItemPosition)
        val canPair = pc != null && pc.pairingOpen && !scanning && !pairing
        pairButton.isEnabled = canPair
        if (pc == null) {
            pairHint.text = getString(R.string.pair_hint)
            return
        }
        pairHint.text = if (pc.pairingOpen) {
            "Окно сопряжения открыто. Введите 6-значный код с ПК."
        } else {
            "Окно сопряжения закрыто. Откройте его в меню LanLink в трее Windows и нажмите «Найти компьютеры»."
        }
    }

    private fun pair() {
        if (pairing || scanning) {
            return
        }
        val pc = found.getOrNull(pcSpinner.selectedItemPosition)
        if (pc == null) {
            return
        }
        val code = codeInput.text.toString().trim()
        if (code.length != 6) {
            pairHint.text = "Введите все 6 цифр кода сопряжения."
            return
        }
        pairing = true
        pairButton.isEnabled = false
        scanButton.isEnabled = false
        statusView.text = "Сопряжение с ${pc.name}…"
        Thread({
            try {
                val result = LinkClient.pair(
                    pc.host,
                    pc.port,
                    code,
                    prefs.ensureDeviceId(),
                    deviceName()
                )
                prefs.savePairing(result.pcId, result.pcName, pc.host, pc.port, result.token)
                runOnUiThreadSafely {
                    pairing = false
                    scanButton.isEnabled = true
                    codeInput.setText("")
                    showPairedState()
                    statusView.text = "Сопряжено: ${result.pcName}"
                    restartLinkService()
                    Toast.makeText(this, "Сопряжение выполнено", Toast.LENGTH_SHORT).show()
                }
            } catch (error: LinkException) {
                runOnUiThreadSafely {
                    pairing = false
                    scanButton.isEnabled = true
                    statusView.text = pairErrorMessage(error.code, error.message ?: "")
                    updatePairAvailability()
                }
            } catch (error: Exception) {
                runOnUiThreadSafely {
                    pairing = false
                    scanButton.isEnabled = true
                    statusView.text = "Сопряжение не удалось: ${error.message}"
                    updatePairAvailability()
                }
            }
        }, "lanlink-pair").start()
    }

    private fun pairErrorMessage(code: String, fallback: String): String {
        return when (code) {
            "pairing_closed" -> "Окно сопряжения на ПК закрыто. Откройте его снова."
            "pairing_invalid_code" -> "Неверный код сопряжения. Проверьте цифры на ПК."
            "pairing_rate_limited" -> "Слишком много неверных попыток. Откройте окно сопряжения заново."
            "unauthorized" -> "ПК не принял сопряжение. Откройте окно сопряжения заново."
            else -> if (fallback.isBlank()) "Не удалось сопрячься с компьютером" else "Ошибка: $fallback"
        }
    }

    private fun forgetComputer() {
        stopService(Intent(this, LinkService::class.java))
        prefs.clearPairing()
        found = emptyList()
        spinnerAdapter.clear()
        spinnerAdapter.notifyDataSetChanged()
        codeInput.setText("")
        showNotPairedState()
        pcSpinner.postDelayed({ scan() }, 300)
        Toast.makeText(this, "Компьютер забыт", Toast.LENGTH_SHORT).show()
    }

    private fun startLinkService() {
        if (!prefs.isPaired) {
            return
        }
        val intent = Intent(this, LinkService::class.java).setAction(LinkService.ACTION_START)
        try {
            startForegroundService(intent)
        } catch (error: Exception) {
            statusView.text = "Не удалось запустить фоновое подключение: ${error.message}"
        }
    }

    private fun restartLinkService() {
        stopService(Intent(this, LinkService::class.java))
        statusView.postDelayed({ startLinkService() }, 350)
    }

    private fun requestNotificationPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(
                arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                REQUEST_NOTIFICATIONS
            )
        }
    }

    private fun deviceName(): String = Build.MODEL?.trim()?.ifBlank { "Android" } ?: "Android"

    private inline fun runOnUiThreadSafely(crossinline action: () -> Unit) {
        runOnUiThread {
            if (!isFinishing && !isDestroyed) {
                action()
            }
        }
    }
}
