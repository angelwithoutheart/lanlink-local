# Зависимости и ограничения сборки

## Rust / Windows

Целевая ОС: Windows x64. Один `lanlink.exe`, без console в release. Сборка проверяется текущим установленным toolchain (`x86_64-pc-windows-gnu`); при наличии VS Build Tools переключаемся на MSVC без изменения кода.
Версии фиксируются в `Cargo.lock` по актуальным стабильным при создании проекта.

| Крейт | Назначение | Почему допустим |
|---|---|---|
| `tray-icon` | иконка и меню в трее; меню — через `tray_icon::menu` | лёгкий Windows backend, без Electron/WebView; без отдельного `muda` |
| `windows` | Win32, DXGI, D3D11, Media Foundation, ShellExecute, SendInput, IpHelper | typed COM/API; компилируются только нужные features |
| `serde` (`derive`) | структуры протокола/конфига | только сериализация, без runtime |
| `serde_json` | JSON control/discovery | минимальный JSON, без async |
| `tiny_http` | loopback API расширения | блокирующий лёгкий HTTP-сервер, без tokio/axum |
| `crossbeam-channel` | события tray/network/capture | быстрый bounded/unbounded mpsc, без async |
| `rand` | CSPRNG для токенов, nonce, ID | через OS RNG (`getrandom`) |
| `hmac` | HMAC-SHA256 pairing/auth | только auth, не шифрование |
| `sha2` | SHA-256 для HMAC | минимальная реализация |
| `base64` | Base64url токенов/nonce/SPS/pps | без ручных ошибок |
| `thiserror` | типизированные ошибки | proc-macro, нулевой runtime-оверхед |

Иконка трея генерируется в коде как плоский RGBA-массив 32×32, без `ico`/`image`.
`muda` не добавляется отдельно: используются типы из реэкспорта `tray_icon::menu`, чтобы версии не разъезжались.

Не тянем: `tokio`, `axum`, `hyper`, `winit`/`tao`, `ffmpeg`, `opencv`, `webrtc`, `mdns-sd`, `openssl`/`rustls`, `image`, `notify`.

Ключевые features `windows` (уточняются компилятором при первом билде):
`Win32_Foundation`, `Win32_UI_WindowsAndMessaging`, `Win32_UI_Shell`,
`Win32_UI_Input_KeyboardAndMouse`, `Win32_Graphics_Gdi`, `Win32_Graphics_Dxgi`,
`Win32_Graphics_Direct3D11`, `Win32_Media_MediaFoundation`, `Win32_System_Com`,
`Win32_System_Threading`, `Win32_NetworkManagement_IpHelper`.
Фактически на шаге 3 включены также `Win32_Security` (named mutex),
`Win32_Networking_WinSock`, `Win32_NetworkManagement_Ndis`, `Win32_System_LibraryLoader`
и `Win32_UI_HiDpi` (DPI awareness).

Особенности реализации:

- В самом начале `main` вызывается `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`: координаты мониторов, SendInput и будущий DXGI должны быть в физических пикселях при масштабировании 125–200%.
- Главный поток — собственный Win32 message loop для tray/menu; `winit` не используется.
- Центральный coordinator на std threads + `crossbeam-channel`; сеть блокирующая.
- В idle нет encoder, D3D-устройства и capture; создаются только по команде stream.
- Tray-меню пересобирается по `WM_DISPLAYCHANGE` и при изменении состояния; нет polling.
- Иконка трея: один экземпляр приложения через Win32 named mutex.
- Release: `opt-level="s"`, `lto="fat"`, `codegen-units=1`, `panic="abort"`, `strip=true`.
- Idle-замер: `tools/measure_memory.ps1` (Private Working Set через `Win32_PerfFormattedData_PerfProc_Process`, без polling-таймера).
- Discovery шлёт по всем Ethernet/Wi-Fi IPv4-интерфейсам с оперативным status up и корректным prefix broadcast; loopback/tunnel/WSL/Docker/VPN отфильтровываются, кроме случая, когда других интерфейсов нет.
- H.264 encoder: Media Foundation hardware MFT в приоритете; программный MF MFT — fallback с предупреждением о повышенной нагрузке. NVENC SDK в v1 не подключаем.
- Видео на UDP 47823; TCP control с `TCP_NODELAY`. Video sender и capture/encode не блокируют приём `pli`/input.
- Для статичного рабочего стола сохраняется последний захваченный кадр; IDR по `pli` восстанавливается в том числе без нового dirty-frame от DXGI.

## Android

Runtime-зависимости: **только Kotlin stdlib**. Никаких AndroidX, Compose, Material, OkHttp, Retrofit, Gson/Moshi, Glide, Firebase, Media3, WorkManager, корутин.

Только build-зависимости:
- Android Gradle Plugin;
- Kotlin Android plugin;
- `testImplementation("junit:junit:4.13.2")` для unit-тестов.

Используются штатные API:

- UI: `Activity`, XML-разметка, `View`, `TextView`, `Button`, `Switch`, `ProgressBar`, `SurfaceView`, плоские drawable без анимаций.
- Сеть: `java.net.Socket`, `ServerSocket`-не нужен, `DatagramSocket`, `NetworkInterface`, `ConnectivityManager`.
- JSON: `org.json.JSONObject` / `JSONArray`.
- Crypto: `SecureRandom`, `Mac` (`HmacSHA256`), `java.util.Base64` либо `android.util.Base64`.
- Video: `MediaCodec`, `MediaFormat` (H.264, Surface, `KEY_LOW_LATENCY` на API 30+).
- Storage: `SharedPreferences`.
- Notification/FGS: `Service`, `NotificationChannel`, `PendingIntent`.
- Share Intent: `ACTION_SEND`, filter `text/plain`; URL извлекается, `file:`/не-HTTP отбрасываются.

Параметры:

- `minSdk 26`, `compileSdk`/`targetSdk` — актуальный стабильный на момент сборки.
- `surfaceOrientation` для просмотрщика — `sensorLandscape`; SurfaceView сохраняется, декодер при смене Surface пересоздаётся по `pli`.
- Release: R8 + resource shrinking, без reflection-heavy библиотек; APK без нативных библиотек.
- Разрешения: `INTERNET`, `ACCESS_NETWORK_STATE`, `ACCESS_WIFI_STATE`, `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_SPECIAL_USE`, `POST_NOTIFICATIONS` (API 33+). Без location, overlay, accessibility, MANAGE_EXTERNAL_STORAGE, лишних Bluetooth/USB.
- `LinkService` — opt-in foreground service с типом `specialUse` (не `connectedDevice`): на API 34+ манифест содержит `<property android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE" android:value="local_lan_handoff"/>` и пояснение, что сервис поддерживает локальную LAN-связь с ПК. Показывается постоянное уведомление. Это ~15–30 МБ, не «0 МБ».
- `FOREGROUND_SERVICE_CONNECTED_DEVICE` не объявляется и тип `connectedDevice` не используется: на Android 14+ он требует прав Bluetooth/USB и падает с `SecurityException`. Точный фрагмент манифеста:

```xml
<uses-permission android:name="android.permission.FOREGROUND_SERVICE" />
<uses-permission android:name="android.permission.FOREGROUND_SERVICE_SPECIAL_USE" />

<service
    android:name=".LinkService"
    android:exported="false"
    android:foregroundServiceType="specialUse">
    <property
        android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE"
        android:value="local_lan_handoff" />
</service>
```

- `startForeground`: на API 34+ вызывается трёхаргументная версия с `ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE`; на API 29–33 — обычная двухаргументная, чтобы не передавать неизвестный платформе тип.
- Без включённого сервиса телефон не держит процесс: in-app и ShareActivity работают через короткое TCP-подключение. Именно этот режим соответствует `0 МБ` активной резидентной работы.
- Автозапуск после перезагрузки не включаем. Фон в фоне: уведомление, открытие по тапу; foreground-активность не подменяется нелегальными overlay/full-screen intent.
- Loopback HTTP и его CORS/PNA относятся только к ПК. Android общается с ПК по raw TCP, поэтому cleartext-policy HTTP ни при чём.

## Бюджет

| Компонент | Idle | Активно |
|---|---:|---:|
| `lanlink.exe` | измерено 1,83 МБ private working set, 0% CPU (release, idle) | capture/encode только во время stream |
| Extension MV3 | SW выгружается браузером | единичный inject/HTTP POST |
| Android, экономный режим | нет резидентной работы (cached process может быть в списке ОС, но вытесняем) | ShareActivity на время отправки |
| Android, online-режим | 15–30 МБ + постоянное уведомление | плюс decoder/SurfaceView во время stream |
