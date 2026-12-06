# PC-сервер LanLink: устройство и статус

Статус: **Шаг 3, первая часть**. Готовы каркас, конфиг, трей, мониторы, discovery,
loopback HTTP API, TCP control, сопряжение, HMAC-auth, очередь задач и handoff.
Видеоконвейер (`stream/`) — осознанная заглушка до финального этапа: DXGI capture,
Media Foundation encoder и UDP-отправка кадров ещё не подключены.

## Порты

| Порт | Модуль | Назначение |
|---|---|---|
| 47820/UDP | `discovery.rs` | `discover` → unicast `announce`, startup announce |
| 47821/TCP | `http_api.rs` | loopback API браузерного расширения |
| 47822/TCP | `link.rs` | hello, pairing, auth, control, task/task_ack |
| 47823/UDP | `stream/` | зарезервирован под H.264, сокет пока не открывается |

## Модули

| Файл | Ответственность |
|---|---|
| `main.rs` | DPI awareness, single-instance mutex, запуск потоков, Win32 message loop |
| `win32.rs` | `SetProcessDpiAwarenessContext`, named mutex, fatal MessageBox |
| `window.rs` | скрытое окно, `WM_DISPLAYCHANGE`, pairing-таймер только при открытом сопряжении, `WM_APP` wake |
| `tray.rs` | меню/иконка трея, код сопряжения, live-список мониторов, stub-трансляция |
| `monitors.rs` | `EnumDisplayMonitors` → физические пиксели, primary, device ID |
| `netif.rs` | Ethernet/Wi-Fi IPv4, prefix broadcast, фильтр WSL/Docker/VPN |
| `discovery.rs` | UDP discovery и announce, rate-limit по IP |
| `protocol.rs` | 8-байтный JSON-фрейм, Base64url, HMAC-SHA256, ошибки |
| `config.rs` | `%APPDATA%\LanLink\config.json`, paired phone, extension token |
| `battery_companion.rs` | Adaptive Card с зарядом телефона для BatteryHub/Phone Link |
| `hub.rs` | единое состояние: pairing, phone session, battery, pending task, monitors, stream |
| `link.rs` | TCP accept, hello, pair/auth, heartbeat, control-команды |
| `browser_ext.rs` | Chrome ID/key, gecko.id, `moz-extension://` UUID и CORS-политика |
| `http_api.rs` | register extension, handoff/to-phone, CORS/PNA, Host-check |
| `handoff.rs` | проверка URL, YouTube/Vimeo/media fragments, `ShellExecuteW` |
| `model.rs` | `MonitorInfo`, `PendingTask`, `UiSnapshot` |
| `stream/mod.rs` | `stream_id: u32`, `StreamController`, будущий capture/encode/send |

## Потоки и владение состоянием

- Главный поток — только Win32 message loop и трей. Сетевые потоки не трогают UI,
  а будят его через `PostMessageW(WM_APP_WAKE)`.
- `Hub` — общий `Arc`; конфиг и runtime-состояние под отдельными `Mutex`.
- TCP: accept-loop + поток на соединение + writer-поток + heartbeat-поток.
  Запись кадров сериализуется одним writer-ом, `TCP_NODELAY` включён.
- HTTP: `tiny_http`, блокирующий цикл, только `127.0.0.1`, тело ≤ 16 КиБ.
- Discovery: отдельный receive-loop и три startup announce с интервалом 250 мс.
- В idle нет encoder, D3D-устройства и capture.

## Сопряжение и auth

1. Трей открывает окно сопряжения на 90 с; код — 6 цифр, в лог не пишется.
2. TCP `hello` содержит `server_nonce`, `pairing_open`, `pc_id`, `proto`.
3. `pair_request` с верным кодом сохраняет `device_id` + 32-байтный токен.
4. `auth` проверяет HMAC от `lanlink.auth.client.v1|pc_id|server_nonce|client_nonce|device_id`.
5. `auth_ok` возвращает `session_id` и `server_proof`; телефон обязан проверить proof.
6. Неверный код: 5 попыток на окно, затем `pairing_rate_limited`.
7. Heartbeat: ping каждые 25 с, мёртвая сессия после 70 с без трафика.

## Батарея телефона

- После auth телефон присылает `battery_status` с `level` и `charging`; ПК хранит
  последнее значение в `Hub` и помечает его offline при разрыве TCP.
- Трей показывает строку «Батарея: …%», молнию при зарядке и кэш после отключения.
- `export_battery_companion` (по умолчанию `true`) пишет Adaptive Card в
  `%LOCALAPPDATA%\Packages\Microsoft.YourPhone_8wekyb3d8bbwe\LocalState\StartMenu\StartMenuCompanion.json`.
  Файл обновляется атомарно: имя, процент и `tooltip` с `charging`; BatteryHub
  читает его без своей сети. Обновление — сразу при изменении и не реже раза в
  5 минут по heartbeat. После отключения данные стареют (BatteryHub: 3 часа).
- При заряде `<= 15%` показывается одно уведомление в трее; повтор — после
  роста выше `25%`. Уведомление использует стабильный GUID иконки, второй
  экземпляр в трее не создаётся.
- В памяти и на диске нет истории заряда; только последнее значение.

## Задачи и handoff

- В памяти хранится одна последняя задача с TTL 120 с; TTL проверяется лениво.
- Новая задача заменяет старую. Онлайн-доставка → `delivered`, офлайн → `queued`.
- После `auth_ok` неистёкшая задача отправляется сразу; `task_ack` удаляет её.
- `stream_invite` и `handoff` используют один тип `PendingTask`.
- URL допускается только `http:`/`https:`, ≤ 8192 символов, без control/space.
- Открытие — `ShellExecuteW(L"open", ...)` в браузере по умолчанию.

## Мониторы и DPI

- `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` вызывается первой строкой
  `main`, до окон, `EnumDisplayMonitors`, будущего DXGI и `SendInput`.
- `WM_DISPLAYCHANGE` пересобирает список; выбранный монитор сохраняется, если жив,
  иначе выбирается primary. Активная stub-трансляция с исчезнувшим монитором
  сбрасывается (в будущем — `stream_stop` с `reason:"monitor_lost"`).
- Меню трея и `monitors_list` используют один и тот же live-список.

## Stream stub

`stream/mod.rs` уже фиксирует контракт:

- `StreamId = u32`, `0` запрещён, новый id на каждый stream/switch;
- `StreamController` хранит `Phase::Idle | AwaitingViewer`;
- `VIDEO_PORT = 47823` зарезервирован, но сокет не создаётся;
- трей показывает `stream_id` в подсказке меню, видео не отправляется.

Финальный этап добавит в этот каталог `capture.rs` (DXGI), `encoder.rs` (MF H.264)
и `udp.rs` (нарезка 1200 байт, 24-байтный заголовок), не меняя `stream_id`-тип.

## Проверка

```powershell
cd pc
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo check --all-targets
cargo test
cargo build --release
cd ..
powershell -File tools/smoke_http_browsers.ps1
powershell -File tools/measure_memory.ps1
```

Сборка: Windows x64, GNU toolchain; release — `opt-level="s"`, fat LTO, panic=abort,
strip, без консольного окна.
