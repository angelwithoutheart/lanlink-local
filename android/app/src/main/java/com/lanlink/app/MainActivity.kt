package com.lanlink.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.AdapterView
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.Spinner
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast

class MainActivity : Activity() {
    companion object {
        @Volatile
        var isVisible = false

        @Volatile
        private var instance: MainActivity? = null

        private const val REQUEST_NOTIFICATIONS = 11

        fun stopHiddenForegroundLink() {
            instance?.runOnUiThread {
                instance?.stopForegroundLink()
            }
        }
    }

    private lateinit var prefs: Prefs
    private lateinit var content: View
    private lateinit var statusView: TextView
    private lateinit var batteryView: TextView
    private lateinit var pcSpinner: Spinner
    private lateinit var codeInput: EditText
    private lateinit var pairButton: Button
    private lateinit var scanButton: Button
    private lateinit var forgetButton: Button
    private lateinit var pairHint: TextView
    private lateinit var monitorsTitle: TextView
    private lateinit var monitorsText: TextView
    private lateinit var watchButton: Button
    private lateinit var clipboardButton: Button
    private lateinit var backgroundSwitch: Switch
    private lateinit var backgroundHint: TextView
    private lateinit var spinnerAdapter: ArrayAdapter<String>

    private var found = emptyList<PcAnnounce>()
    private var scanning = false
    private var pairing = false
    private var receiverRegistered = false
    private var updatingSwitch = false
    private var pendingEnableBackground = false

    private var foregroundClient: LinkClient? = null
    private var foregroundThread: Thread? = null
    private var linkGeneration = 0
    private var lastBattery: PhoneBattery? = null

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
                showMonitors(monitors)
            }
            if (intent.hasExtra(LinkService.EXTRA_BATTERY_LEVEL)) {
                showBattery(
                    PhoneBattery(
                        intent.getIntExtra(LinkService.EXTRA_BATTERY_LEVEL, 0),
                        intent.getBooleanExtra(LinkService.EXTRA_BATTERY_CHARGING, false)
                    ),
                    stale = !connected
                )
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        instance = this
        setContentView(R.layout.activity_main)
        // DecorView уже создан: WindowInsetsController до setContentView
        // на части прошивок возвращает NPE.
        configureEdgeToEdge()
        prefs = Prefs(this)

        content = findViewById(R.id.mainContent)
        statusView = findViewById(R.id.statusText)
        batteryView = findViewById(R.id.batteryText)
        pcSpinner = findViewById(R.id.pcSpinner)
        codeInput = findViewById(R.id.codeInput)
        pairButton = findViewById(R.id.pairButton)
        scanButton = findViewById(R.id.scanButton)
        forgetButton = findViewById(R.id.forgetButton)
        pairHint = findViewById(R.id.pairHint)
        monitorsTitle = findViewById(R.id.monitorsTitle)
        monitorsText = findViewById(R.id.monitorsText)
        watchButton = findViewById(R.id.watchButton)
        clipboardButton = findViewById(R.id.clipboardButton)
        backgroundSwitch = findViewById(R.id.backgroundSwitch)
        backgroundHint = findViewById(R.id.backgroundHint)

        applySystemBarInsets()
        configureBackgroundSwitch()
        configurePairingControls()
        watchButton.setOnClickListener { chooseMonitorAndWatch() }
        clipboardButton.setOnClickListener { sendClipboardToPc() }

        if (prefs.isPaired) {
            showPairedState()
            backgroundSwitch.isEnabled = true
        } else {
            showNotPairedState()
            backgroundSwitch.isEnabled = false
            statusView.postDelayed({ scan() }, 450)
        }
        updateBackgroundHint()
    }

    override fun onStart() {
        super.onStart()
        isVisible = true
        registerStatusReceiver()
        if (prefs.isPaired) {
            if (prefs.backgroundEnabled) {
                // Ask the already running service for its cached status and battery.
                startLinkService()
            } else {
                startForegroundLink()
            }
        }
    }

    override fun onStop() {
        isVisible = false
        if (!StreamViewerActivity.isOpen()) {
            stopForegroundLink()
        }
        if (receiverRegistered) {
            try {
                unregisterReceiver(statusReceiver)
            } catch (_: IllegalArgumentException) {
            }
            receiverRegistered = false
        }
        super.onStop()
    }

    override fun onDestroy() {
        if (instance === this) {
            instance = null
        }
        super.onDestroy()
    }

    private fun configurePairingControls() {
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
    }

    private fun configureBackgroundSwitch() {
        updatingSwitch = true
        backgroundSwitch.isChecked = prefs.backgroundEnabled
        updatingSwitch = false
        backgroundSwitch.setOnCheckedChangeListener { _, checked ->
            if (updatingSwitch) {
                return@setOnCheckedChangeListener
            }
            if (checked) {
                requestBackgroundEnable()
            } else {
                setBackgroundEnabled(false)
            }
        }
    }

    private fun requestBackgroundEnable() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            pendingEnableBackground = true
            setSwitchChecked(false)
            requestPermissions(
                arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                REQUEST_NOTIFICATIONS
            )
            return
        }
        setSwitchChecked(true)
        setBackgroundEnabled(true)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQUEST_NOTIFICATIONS) {
            return
        }
        val granted = grantResults.isNotEmpty() &&
            grantResults[0] == PackageManager.PERMISSION_GRANTED
        if (granted && pendingEnableBackground) {
            pendingEnableBackground = false
            setSwitchChecked(true)
            setBackgroundEnabled(true)
        } else {
            pendingEnableBackground = false
            setSwitchChecked(false)
            Toast.makeText(this, R.string.background_notification_denied, Toast.LENGTH_LONG).show()
            updateBackgroundHint()
        }
    }

    private fun setBackgroundEnabled(enabled: Boolean) {
        prefs.backgroundEnabled = enabled
        setSwitchChecked(enabled)
        if (enabled) {
            stopForegroundLink()
            if (prefs.isPaired) {
                startLinkService()
            } else {
                statusView.text = getString(R.string.background_wait_pairing)
            }
        } else {
            stopService(Intent(this, LinkService::class.java))
            if (prefs.isPaired) {
                startForegroundLink()
            }
        }
        updateBackgroundHint()
    }

    private fun setSwitchChecked(checked: Boolean) {
        updatingSwitch = true
        backgroundSwitch.isChecked = checked
        updatingSwitch = false
    }

    private fun updateBackgroundHint() {
        backgroundHint.text = when {
            !prefs.isPaired -> getString(R.string.background_hint_unpaired)
            prefs.backgroundEnabled -> getString(R.string.background_hint_on)
            else -> getString(R.string.background_hint_off)
        }
    }

    private fun sendClipboardToPc() {
        val text = ClipboardBridge.read(this)
        if (text.isNullOrEmpty()) {
            Toast.makeText(this, R.string.clipboard_empty, Toast.LENGTH_SHORT).show()
            return
        }
        ClipboardSender.send(this, text) { ok, detail ->
            val message = if (ok) {
                getString(R.string.clipboard_sent)
            } else {
                getString(R.string.clipboard_send_failed, detail ?: "неизвестная ошибка")
            }
            Toast.makeText(this, message, Toast.LENGTH_LONG).show()
        }
    }

    private fun applyClipboardFromPc(text: String) {
        if (text.isEmpty()) {
            return
        }
        runOnUiThreadSafely {
            val copied = ClipboardBridge.write(this, text)
            Toast.makeText(
                this,
                if (copied) R.string.clipboard_received_copied else R.string.clipboard_received,
                Toast.LENGTH_LONG
            ).show()
            statusView.text = getString(R.string.clipboard_received_status)
        }
    }

    private fun startForegroundLink() {
        if (!prefs.isPaired || prefs.backgroundEnabled || foregroundClient != null) {
            return
        }
        val generation = ++linkGeneration
        val client = LinkClient(
            applicationContext,
            prefs,
            prefs.ensureDeviceId(),
            deviceName(),
            object : LinkClient.Listener {
                override fun onStatus(text: String) {
                    if (generation != linkGeneration) {
                        return
                    }
                    runOnUiThreadSafely {
                        statusView.text = text
                        statusView.setTextColor(getColor(R.color.lanlink_text))
                    }
                }

                override fun onConnected(pcName: String) {
                    if (generation != linkGeneration) {
                        return
                    }
                    runOnUiThreadSafely {
                        statusView.text = "Подключено: $pcName"
                        statusView.setTextColor(getColor(R.color.lanlink_blue_dark))
                        showBatteryOrUnknown()
                    }
                }

                override fun onDisconnected() {
                    if (generation != linkGeneration) {
                        return
                    }
                    StreamViewerActivity.deliverDisconnected()
                    runOnUiThreadSafely {
                        statusView.text = "Нет связи с компьютером. Повтор при открытом приложении…"
                        statusView.setTextColor(getColor(R.color.lanlink_text))
                        showStaleBattery()
                    }
                }

                override fun onMonitors(monitors: List<MonitorInfo>, selectedId: String?) {
                    if (generation != linkGeneration) {
                        return
                    }
                    runOnUiThreadSafely {
                        showMonitors(monitorText(monitors, selectedId))
                    }
                }

                override fun onBattery(battery: PhoneBattery) {
                    if (generation != linkGeneration) {
                        return
                    }
                    runOnUiThreadSafely {
                        showBattery(battery)
                    }
                }

                override fun onTask(task: RemoteTask): Boolean {
                    if (generation != linkGeneration) {
                        return false
                    }
                    if (task.kind == "stream_invite") {
                        if (task.payload.optString("monitor_id").isEmpty()) {
                            return false
                        }
                        StreamLauncher.launchInvite(this@MainActivity, task)
                        return true
                    }
                    if (task.kind == "clipboard") {
                        val text = task.payload.optString("text")
                        if (text.isEmpty()) {
                            return false
                        }
                        applyClipboardFromPc(text)
                        return true
                    }
                    if (task.kind != "handoff") {
                        return false
                    }
                    val rawUrl = task.payload.optString("open_url")
                        .ifEmpty { task.payload.optString("url") }
                    if (HandoffPresenter.safeHttpUrl(rawUrl) == null) {
                        return false
                    }
                    runOnUiThreadSafely {
                        HandoffPresenter.presentForeground(this@MainActivity, task)
                    }
                    return true
                }

                override fun onFatal(message: String) {
                    if (generation != linkGeneration) {
                        return
                    }
                    StreamViewerActivity.deliverDisconnected()
                    runOnUiThreadSafely {
                        statusView.text = message
                        statusView.setTextColor(getColor(R.color.lanlink_text))
                        showStaleBattery()
                    }
                }

                override fun onClipboard(text: String) {
                    if (generation != linkGeneration) {
                        return
                    }
                    applyClipboardFromPc(text)
                }

                override fun onFileOffer(offer: FileOffer) {
                    if (generation != linkGeneration) {
                        return
                    }
                    val host = foregroundClient?.serverAddress() ?: prefs.host
                    val downloader = IncomingFileDownloader(applicationContext)
                    downloader.download(offer, host, foregroundClient) { status ->
                        runOnUiThreadSafely {
                            statusView.text = status
                            statusView.setTextColor(getColor(R.color.lanlink_text))
                        }
                    }
                }

                override fun onStreamStart(start: StreamStart) {
                    if (generation != linkGeneration) {
                        return
                    }
                    StreamViewerActivity.deliverStart(start)
                }

                override fun onStreamStop(stop: StreamStop) {
                    if (generation != linkGeneration) {
                        return
                    }
                    StreamViewerActivity.deliverStop(stop)
                }

                override fun onServerError(code: String, message: String) {
                    if (generation != linkGeneration) {
                        return
                    }
                    StreamViewerActivity.deliverServerError(code, message)
                    runOnUiThreadSafely {
                        statusView.text = if (message.isBlank()) "Ошибка компьютера: $code" else message
                    }
                }
            }
        )
        foregroundClient = client
        foregroundThread = Thread({ client.runBlocking() }, "lanlink-foreground").also { it.start() }
    }

    private fun stopForegroundLink() {
        linkGeneration++
        foregroundClient?.stop()
        foregroundClient = null
        foregroundThread = null
    }

    private fun registerStatusReceiver() {
        if (receiverRegistered) {
            return
        }
        val filter = IntentFilter(LinkService.ACTION_STATUS)
        registerReceiverCompat(filter)
        receiverRegistered = true
    }

    @SuppressLint("UnspecifiedRegisterReceiverFlag")
    private fun registerReceiverCompat(filter: IntentFilter) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(statusReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            @Suppress("DEPRECATION")
            registerReceiver(statusReceiver, filter)
        }
    }

    private fun configureEdgeToEdge() {
        if (Build.VERSION.SDK_INT >= 30) {
            window.setDecorFitsSystemWindows(false)
            window.insetsController?.setSystemBarsAppearance(
                WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                    WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS,
                WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                    WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            )
        } else {
            @Suppress("DEPRECATION")
            var flags = View.SYSTEM_UI_FLAG_LAYOUT_STABLE or
                View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or
                View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION or
                View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or
                View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
            @Suppress("DEPRECATION")
            window.decorView.systemUiVisibility = flags
        }
        if (Build.VERSION.SDK_INT >= 28) {
            val attributes = window.attributes
            attributes.layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            window.attributes = attributes
        }
    }

    private fun applySystemBarInsets() {
        val baseLeft = content.paddingLeft
        val baseTop = dp(16)
        val baseRight = content.paddingRight
        val baseBottom = content.paddingBottom
        content.setOnApplyWindowInsetsListener { view, insets ->
            val left: Int
            val top: Int
            val right: Int
            val bottom: Int
            if (Build.VERSION.SDK_INT >= 30) {
                val bars = insets.getInsets(
                    WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout()
                )
                left = bars.left
                top = bars.top
                right = bars.right
                bottom = bars.bottom
            } else {
                @Suppress("DEPRECATION")
                val systemLeft = insets.systemWindowInsetLeft
                @Suppress("DEPRECATION")
                val systemTop = insets.systemWindowInsetTop
                @Suppress("DEPRECATION")
                val systemRight = insets.systemWindowInsetRight
                @Suppress("DEPRECATION")
                val systemBottom = insets.systemWindowInsetBottom
                var cutoutLeft = 0
                var cutoutTop = 0
                var cutoutRight = 0
                var cutoutBottom = 0
                if (Build.VERSION.SDK_INT >= 28) {
                    val cutout = insets.displayCutout
                    if (cutout != null) {
                        cutoutLeft = cutout.safeInsetLeft
                        cutoutTop = cutout.safeInsetTop
                        cutoutRight = cutout.safeInsetRight
                        cutoutBottom = cutout.safeInsetBottom
                    }
                }
                left = maxOf(systemLeft, cutoutLeft)
                top = maxOf(systemTop, cutoutTop)
                right = maxOf(systemRight, cutoutRight)
                bottom = maxOf(systemBottom, cutoutBottom)
            }
            view.setPadding(
                baseLeft + left,
                baseTop + top,
                baseRight + right,
                baseBottom + bottom
            )
            insets
        }
        content.requestApplyInsets()
    }

    private fun showPairedState() {
        statusView.text = "Сопряжено: ${prefs.pcName ?: "компьютер"}"
        statusView.setTextColor(getColor(R.color.lanlink_text))
        forgetButton.visibility = View.VISIBLE
        if (lastBattery == null) {
            batteryView.visibility = View.VISIBLE
            batteryView.text = getString(R.string.battery_unknown)
        } else {
            showBattery(lastBattery!!)
        }
        monitorsTitle.visibility = View.VISIBLE
        monitorsText.visibility = View.VISIBLE
        monitorsText.text = "Список мониторов появится после подключения."
        watchButton.visibility = View.VISIBLE
        clipboardButton.visibility = View.VISIBLE
        pairHint.text = "Чтобы пересопрячь, откройте окно сопряжения на ПК и введите новый код."
        backgroundSwitch.isEnabled = true
        updateBackgroundHint()
    }

    private fun showNotPairedState() {
        statusView.text = getString(R.string.status_not_paired)
        statusView.setTextColor(getColor(R.color.lanlink_text))
        forgetButton.visibility = View.GONE
        lastBattery = null
        batteryView.visibility = View.GONE
        monitorsTitle.visibility = View.GONE
        monitorsText.visibility = View.GONE
        watchButton.visibility = View.GONE
        clipboardButton.visibility = View.GONE
        pairHint.text = getString(R.string.pair_hint)
        backgroundSwitch.isEnabled = false
        updateBackgroundHint()
    }

    private fun showBattery(battery: PhoneBattery, stale: Boolean = false) {
        lastBattery = battery
        batteryView.visibility = View.VISIBLE
        batteryView.text = when {
            stale -> getString(R.string.battery_stale, battery.level)
            battery.charging -> getString(R.string.battery_charging, battery.level)
            else -> getString(R.string.battery_level, battery.level)
        }
    }

    private fun showBatteryOrUnknown() {
        val battery = lastBattery
        if (battery == null) {
            batteryView.visibility = View.VISIBLE
            batteryView.text = getString(R.string.battery_unknown)
        } else {
            showBattery(battery)
        }
    }

    private fun showStaleBattery() {
        val battery = lastBattery
        if (battery == null) {
            batteryView.visibility = View.VISIBLE
            batteryView.text = getString(R.string.battery_unknown)
        } else {
            showBattery(battery, stale = true)
        }
    }

    private fun showMonitors(text: String) {
        monitorsTitle.visibility = View.VISIBLE
        monitorsText.visibility = View.VISIBLE
        monitorsText.text = text
    }

    private fun chooseMonitorAndWatch() {
        if (!prefs.isPaired) {
            return
        }
        val monitors = LinkClient.current()?.monitorsSnapshot().orEmpty()
        if (monitors.isEmpty()) {
            Toast.makeText(
                this,
                "Нет связи с компьютером или список мониторов ещё не получен",
                Toast.LENGTH_LONG
            ).show()
            return
        }
        val labels = monitors.map { monitor ->
            if (monitor.primary) "${monitor.label} (основной)" else monitor.label
        }.toTypedArray()
        AlertDialog.Builder(this)
            .setTitle("Какой монитор показать?")
            .setItems(labels) { _, index ->
                monitors.getOrNull(index)?.let { monitor ->
                    try {
                        StreamLauncher.launchRequest(this, monitor)
                    } catch (error: Exception) {
                        Toast.makeText(
                            this,
                            "Не удалось открыть трансляцию: ${error.message}",
                            Toast.LENGTH_LONG
                        ).show()
                    }
                }
            }
            .show()
    }

    private fun monitorText(monitors: List<MonitorInfo>, selectedId: String?): String {
        if (monitors.isEmpty()) {
            return "Мониторы не найдены"
        }
        return monitors.joinToString("\n") { monitor ->
            val marks = buildList {
                if (monitor.primary) add("основной")
                if (monitor.id == selectedId) add("выбран")
            }
            val suffix = if (marks.isEmpty()) "" else " · ${marks.joinToString(", ")}"
            "• ${monitor.label} (${monitor.width}×${monitor.height})$suffix"
        }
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
                    applicationContext,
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
                    applicationContext,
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
                    if (prefs.backgroundEnabled) {
                        startLinkService()
                    } else {
                        startForegroundLink()
                    }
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
            "no_wifi" -> "Нет подключения к Wi-Fi. Подключитесь к домашней сети и повторите."
            else -> if (fallback.isBlank()) "Не удалось сопрячься с компьютером" else "Ошибка: $fallback"
        }
    }

    private fun forgetComputer() {
        stopForegroundLink()
        stopService(Intent(this, LinkService::class.java))
        prefs.clearPairing()
        prefs.backgroundEnabled = false
        setSwitchChecked(false)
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
            setSwitchChecked(false)
            prefs.backgroundEnabled = false
            updateBackgroundHint()
        }
    }

    private fun deviceName(): String = Build.MODEL?.trim()?.ifBlank { "Android" } ?: "Android"

    private fun dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()

    private inline fun runOnUiThreadSafely(crossinline action: () -> Unit) {
        runOnUiThread {
            if (!isFinishing && !isDestroyed) {
                action()
            }
        }
    }
}
