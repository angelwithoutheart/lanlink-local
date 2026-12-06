# LanLink Protocol v1

Рабочий черновик. Версия протокола: `1`. Кодировка JSON: UTF-8. Binary: little-endian.
Все ID/токены/nonce/proof используют Base64url без padding. ID — 16 случайных байт, если не указано иное.

## 1. Транспорт и порты

| Порт | Транспорт | Bind | Назначение |
|---|---|---|---|
| 47820 | UDP | LAN | discovery |
| 47821 | HTTP/TCP | `127.0.0.1` | API браузерного расширения и CLI |
| 47822 | TCP | LAN | control/handoff/mouse/pairing |
| 47823 | UDP | LAN | только H.264-видео |
| 47824 | TCP | LAN | файловый канал по запросу (одна передача, одноразовый токен) |

Видео не идёт через TCP 47822. TCP используется для управления, Handoff, `pli`, запросов ключевого кадра и списка мониторов. На обоих концах TCP включён `TCP_NODELAY`.

`stream_id` — случайное ненулевое число `u32` (не Base64url, не строка). Одно и то же число используется и в JSON control-сообщениях, и в заголовке UDP-пакета; маппинг не нужен. `0` зарезервирован как «нет потока». Новый `stream_id` генерируется на каждый stream и на каждый `switch_monitor`; повторно использовать старый нельзя.

Почему UDP для видео: TCP head-of-line blocking на Wi-Fi задерживает не только видео, но и управление при общем соединении; отдельный TCP всё равно даёт video HOL и требует закрывать/пересоздавать соединение при отбрасывании части кадра. UDP с проверкой целостности кадра и восстановлением через PLI проще и даёт предсказуемую задержку. FEC/NACK/ретрансмиссии в v1 не делаем.

## 2. Discovery, UDP 47820

```json
{"v":1,"t":"discover","device_id":"...","name":"Pixel 7","nonce":"...","proto":1}
```

```json
{"v":1,"t":"announce","pc_id":"...","name":"DESKTOP-ABC","link_port":47822,
 "proto":1,"pairing_open":false,"caps":["handoff","monitors","stream","input","files","clipboard"],"nonce":"..."}
```

Android отправляет `discover` на `255.255.255.255:47820` и на directed broadcast каждого подходящего интерфейса. ПК отвечает unicast-ом, копируя `nonce`. Повторные/чужие nonce игнорируются. Пакет не более 1024 байт.

- ПК перебирает реальные up-интерфейсы Ethernet/Wi-Fi с IPv4, не полагается на default route; исключает loopback/tunnel и явно виртуальные WSL/Docker/VPN-адаптеры. При старте может отправить 3 announce с интервалом 250 мс, только по подходящим LAN-интерфейсам.
- Android использует активную Wi-Fi-сеть (`ConnectivityManager`, LinkProperties), перебирает non-loopback IPv4, вычисляет subnet broadcast по префиксу, пропускает cellular/VPN/tun/rmnet. Discovery запускается при открытии приложения, при смене сети и только при disconnected background-сервисе.
- Приватность: discovery раскрывает только имя ПК, порт, версию и признак открытого окна сопряжения.

## 3. TCP control, порт 47822

8-байтовый заголовок кадра:

```text
u32 payload_len   // LE, 0..262144
u8  type          // 1 = JSON; остальные зарезервированы
u8  flags         // 0
u16 channel       // 0
payload           // UTF-8 JSON
```

Каждый JSON имеет конверт `{"v":1,"t":"..."}`. Неизвестные поля игнорируются, неизвестный `t` считается `bad_message`. Максимум JSON-кадра — 256 КиБ. Запись кадра на каждую сторону сериализуется одним writer-ом.

## 4. Pairing и аутентификация

### 4.1 Сопряжение

Окно сопряжения открывается только действием в трее на 90 секунд. Код — 6 цифр, не логируется. Максимум 5 неудачных попыток на окно; затем окно закрывается.

1. ПК при TCP-подключении отправляет:

```json
{"v":1,"t":"hello","pc_id":"...","pc_name":"DESKTOP-ABC","server_nonce":"...","proto":1,"pairing_open":true}
```

2. Неспаренный телефон во время открытого окна:

```json
{"v":1,"t":"pair_request","device_id":"...","device_name":"Pixel 7","client_nonce":"...",
 "code":"123456","app_version":"0.1.0"}
```

3. Успех:

```json
{"v":1,"t":"pair_ok","pc_id":"...","pc_name":"DESKTOP-ABC","device_id":"...",
 "token":"...","proto":1}
```

Телефон сохраняет токен и переподключается уже через `auth`. Ошибки: `pairing_closed`, `pairing_invalid_code`, `pairing_rate_limited`. Сервер после ошибки закрывает соединение. Токен передаётся по TCP без TLS: предполагается доверенная домашняя WPA2/WPA3-сеть.

### 4.2 Аутентификация и доказательство сервера

Токен — 32 случайных байта. HMAC-ключ — декодированные байты токена.

```text
client_msg = "lanlink.auth.client.v1|" + pc_id + "|" + server_nonce + "|" +
             client_nonce + "|" + device_id
client_proof = Base64url(HMAC-SHA256(token, UTF8(client_msg)))
```

Телефон после `hello` отправляет:

```json
{"v":1,"t":"auth","device_id":"...","client_nonce":"...","proof":"...","app_version":"0.1.0"}
```

ПК проверяет пару `device_id`/токен, создаёт `session_id` (16 байт) и отвечает:

```json
{"v":1,"t":"auth_ok","session_id":"...","server_proof":"...","pc_id":"...","heartbeat_ms":25000}
```

```text
server_msg = "lanlink.auth.server.v1|" + pc_id + "|" + server_nonce + "|" +
             client_nonce + "|" + session_id
server_proof = Base64url(HMAC-SHA256(token, UTF8(server_msg)))
```

Телефон обязан проверить `server_proof` до отправки любых данных. Новое успешное подключение того же `device_id` заменяет старое. В v1 один спаренный телефон; повторное сопряжение заменяет прежнюю привязку.

### 4.3 Heartbeat

При активном контроле обе стороны могут отправлять `{"v":1,"t":"ping","id":"..."}` и отвечать `{"v":1,"t":"pong","id":"..."}`. ПК пингует каждые 25 с при отсутствии трафика. Нет данных 70 с — сессия закрывается. Это единственный периодический трафик простаивающего фонового режима.

### 4.4 Батарея телефона

Сразу после `auth_ok` и затем при каждом изменении уровня или статуса зарядки телефон отправляет:

```json
{"v":1,"t":"battery_status","level":84,"charging":true}
```

- `level` — целое `0..100`; `charging` — bool. Невалидное сообщение получает `bad_message`, состояние ПК не меняется.
- ПК хранит последнее значение в памяти. При разрыве TCP оно помечается `offline` и остаётся как последнее известное; при новом подключении телефон присылает свежее.
- При `export_battery_companion=true` (по умолчанию) ПК атомарно обновляет Adaptive Card в
  `%LOCALAPPDATA%\Packages\Microsoft.YourPhone_8wekyb3d8bbwe\LocalState\StartMenu\StartMenuCompanion.json`.
  BatteryHub читает оттуда имя, процент и признак зарядки. Свежее значение пишется сразу, далее не чаще раза в 5 минут по heartbeat; после отключения файл стареет, а BatteryHub перестаёт считать его живым через 3 часа.
- Низкий заряд (`<= 15%`) один раз показывает уведомление в трее; следующее уведомление возможно только после роста выше `25%`.
- Обновление companion-файла локальное и не создаёт сетевого трафика.

## 5. Отложенные задачи: `task` / `task_ack`

ПК хранит в памяти FIFO-очередь задач. Каждая задача живёт 120 секунд; просроченные удаляются лениво, без таймерного потока. Одновременно «в полёте» находится только первая задача: следующая отправляется после `task_ack` или при повторном подключении телефона.

```json
{"v":1,"t":"task","task_id":"...","kind":"handoff","expires_at_ms":1760000000000,
 "payload":{"url":"https://...","open_url":"https://...","title":"...","position_ms":351420}}
```

```json
{"v":1,"t":"task","task_id":"...","kind":"stream_invite","expires_at_ms":1760000000000,
 "payload":{"monitor_id":"\\\\.\\DISPLAY1","monitor_label":"Монитор 1","width":1920,"height":1080}}
```

Телефон подтверждает получение:

```json
{"v":1,"t":"task_ack","task_id":"...","accepted":true}
```

Правила:

- Телефон офлайн → задача остаётся на ПК; расширение получает `status:"queued"`, трей показывает ожидание.
- Телефон подключается → сразу после `auth_ok` ПК отправляет неистёкшую задачу; телефон её ack-ает.
- При online-доставке расширение получает `status:"delivered"`; задача всё равно остаётся до `task_ack` или TTL.
- Для handoff приложение в foreground сразу открывает браузер, в фоне создаёт уведомление; при `stream_invite` открывает просмотрщик или показывает уведомление.
- Закрытие просмотрщика / отказ от stream_invite снимает ожидающую задачу.

## 6. Handoff URL

Расширение отправляет в loopback API:

```json
{"v":1,"url":"https://...","title":"...","position_ms":351420,"video_found":true,"request_id":"..."}
```

Сервер открывает только `http:` и `https:`, максимум 8192 символа, без control-символов. `file:`, `javascript:`, `ms-*`, `data:`, UNC запрещены.

Нормализация таймкода выполняется сервером и кладётся в `open_url`:

- YouTube (`youtube.com`, `youtu.be`): параметр `t` заменяется на целые секунды;
- Vimeo: fragment `t=Ns`;
- прямой HTML5 media URL: media fragment `#t=<секунды>`;
- остальные сайты: исходный URL, `position_ms` передаётся для отображения таймкода в приложении.

Телефон → ПК, после TCP-auth:

```json
{"v":1,"t":"handoff_to_pc","request_id":"...","url":"https://..."}
```

```json
{"v":1,"t":"handoff_result","request_id":"...","ok":true}
```

ПК проверяет URL повторно и открывает его через `ShellExecuteW` в браузере по умолчанию. Ошибка: `url_invalid` / `open_failed`.

### 6.1 Буфер обмена

ПК → телефон, сразу после auth:

```json
{"v":1,"t":"clipboard_text","request_id":"...","source":"pc","text":"..."}
```

Телефон → ПК:

```json
{"v":1,"t":"clipboard_text","request_id":"...","source":"android","text":"..."}
{"v":1,"t":"clipboard_result","request_id":"...","ok":true}
```

- Максимум — 64 КиБ UTF-8. Пустой текст и текст сверх лимита отклоняются (`bad_message` / `payload_too_large`).
- При активном TCP ПК сразу пишет CF_UNICODETEXT и отвечает `clipboard_result`.
- Если телефон офлайн, ПК ставит в FIFO-очередь задачу `kind:"clipboard"` с payload `{"text":"...","source":"pc"}`. Телефон применяет её через `task`, затем `task_ack`.
- Android в foreground пишет буфер напрямую; в фоне дополнительно показывает notification с превью и кнопкой «Скопировать» (ограничение Android 10+ на фоновый доступ к clipboard).
- Телефон → ПК: активное соединение или короткий одноразовый auth-сеанс; после успешной записи ПК отвечает `clipboard_result` с тем же `request_id`.

### 6.2 Файлы

Файлы идут отдельным TCP-каналом 47824. Порт открывается только на время одной передачи; управление и метаданные идут по 47822.

Handshake клиента, который подключается к 47824:

```text
"LNLF" | u8 token_len | token[token_len]
token = Base64url(32 случайных байта)
```

После handshake:

- приёмник читает ровно `size` байт из сокета;
- затем отправляет один статус-байт: `0` OK, `1` size mismatch, `2` I/O error, `3` bad token;
- отправитель читает статус и закрывает соединение.

Телефон → ПК:

```json
{"v":1,"t":"file_offer","direction":"to_pc","request_id":"...","name":"report.pdf",
 "size":123456,"mime":"application/pdf"}
```

```json
{"v":1,"t":"file_ready","request_id":"...","transfer_id":"...","token":"...","port":47824}
```

Если канал занят, ПК отвечает `{"t":"error","code":"file_busy","request_id":"...","retryable":true}`; Android повторяет запрос. ПК принимает файл в `%USERPROFILE%\Downloads\LanLink` (с уникальным именем), проверяет точный размер, после чего отправляет в control:

```json
{"v":1,"t":"file_result","transfer_id":"...","name":"report.pdf","size":123456,"ok":true}
```

ПК → телефон:

```json
{"v":1,"t":"file_offer","direction":"to_phone","transfer_id":"...","token":"...",
 "port":47824,"name":"photo.jpg","size":654321,"mime":"image/jpeg"}
```

Телефон сам подключается к `ip:47824` из активной TCP-сессии, отправляет handshake и читает файл; ПК затем отправляет `file_result`. Android сохраняет в `Downloads/LanLink` через MediaStore, показывает прогресс в notification и открывает файл по нажатию. На Android 10+ разрешение на запись не требуется; на более старых версиях приём файлов недоступен.

Имена нормализуются на обеих сторонах: убираются пути, control-символы и зарезервированные Windows-имена; при совпадении добавляется ` (1)`, ` (2)` и т.д. Максимальный размер одного файла — 4 ГиБ в обе стороны; Android принимает до 20 файлов за один `SEND_MULTIPLE`.

## 7. HTTP API расширения, 127.0.0.1:47821

Сервер слушает только loopback. Проверяется `Host` = `127.0.0.1:47821` или `localhost:47821`.

Поддерживаются оба движка на одном Vanilla JS:

- **Chromium (Chrome/Edge):** стабильный ID `lkkinnknbimnkdlimlglkpclhlpbmdfi` вычислен из RSA-2048 SPKI в поле `key` манифеста. Origin — ровно `chrome-extension://lkkinnknbimnkdlimlglkpclhlpbmdfi`.
- **Zen/Firefox (Gecko):** постоянный `browser_specific_settings.gecko.id` = `lanlink@local.dev`. Origin запроса — `moz-extension://<uuid>`, где UUID уникален для каждого профиля и **не равен** gecko.id.
- `X-LanLink-Extension-Id` должен быть равен одному из этих двух ID. Токен общий для обоих расширений и сохраняется в `storage.local`.

Регистрация токена без ручного ввода:

```http
POST /v1/extension/register
X-LanLink-Extension-Id: <chrome-id | lanlink@local.dev>
Origin: <chrome-extension://... | moz-extension://<uuid> | отсутствует>
Content-Type: application/json

{"v":1,"app_version":"0.1.0","request_id":"..."}
```

Регистрация принимается только с `chrome-extension://` / `moz-extension://` Origin или без Origin. Запрос с обычного web-Origin на register отклоняется, чтобы страница не могла получить токен. Остальные endpoint’ы требуют `Authorization: Bearer <extension-token>`.

```http
POST /v1/handoff/to-phone
Authorization: Bearer ...
X-LanLink-Extension-Id: <chrome-id | lanlink@local.dev>
Content-Type: application/json

{"v":1,"url":"https://...","title":"...","position_ms":351420,"video_found":true,"request_id":"..."}
```

```json
{"ok":true,"status":"delivered","task_id":"...","expires_at_ms":1760000000000}
```

```json
{"ok":true,"status":"queued","task_id":"...","expires_at_ms":1760000000000}
```

### 7.1 CLI ПК

Второй экземпляр `lanlink.exe` пересылает аргументы уже запущенному агенту через loopback. Это нужно для контекстного меню «Отправить на LanLink» и ярлыка в «Отправить» Windows. Такие запросы не имеют `Origin` и обязаны нести локальный заголовок:

```http
POST /v1/files/send
X-LanLink-CLI: 1
Content-Type: application/json

{"paths":["C:\\Users\\me\\Pictures\\a.jpg","C:\\Users\\me\\b.pdf"]}
```

```http
POST /v1/clipboard/to-phone
X-LanLink-CLI: 1
Content-Type: application/json

{"text":"..."}
```

- `files/send` ставит файлы в FIFO-очередь ПК; ответ `{"ok":true,"status":"sent|queued","count":N}`. Файлы отправляются по одному, после подключения телефона.
- `clipboard/to-phone` отвечает `{"ok":true,"status":"delivered"}` или `{"ok":true,"status":"queued"}`.
- Максимум тела CLI — 512 КиБ (JSON-экранирование текста). Без заголовка `X-LanLink-CLI: 1` endpoint отвечает 403; CORS-заголовки для него не выдаются.

Ошибки: `not_paired` (409), `url_invalid` (400), `unauthorized` (401 для неверного Bearer-токена, 403 для неизвестного ID / несовпадения Origin), `payload_too_large` (413), `bad_request` (400). Максимум тела handoff — 16 КиБ.

CORS/PNA:

```http
Access-Control-Allow-Origin: <точный Origin запроса>
Access-Control-Allow-Methods: GET, POST, OPTIONS
Access-Control-Allow-Headers: authorization, content-type, x-lanlink-extension-id
Access-Control-Allow-Private-Network: true
Access-Control-Max-Age: 600
Vary: Origin
```

Правила выдачи CORS:

- `chrome-extension://<chrome-id>` — разрешён точным совпадением.
- `moz-extension://<uuid>` — разрешён при каноническом UUID; фактический запрос должен нести `X-LanLink-Extension-Id: lanlink@local.dev` (preflight значения кастомных заголовков не передаёт).
- Обычный `http(s)://` Origin — только для Gecko. Preflight должен запрашивать `authorization` и `x-lanlink-extension-id`; значение ID в preflight не передаётся и не проверяется. Фактический запрос обязан нести `X-LanLink-Extension-Id: lanlink@local.dev` и валидный Bearer-токен.
- Без `Origin` (host_permissions / curl) запрос обрабатывается, CORS-заголовки не нужны.
- `OPTIONS` возвращает 204, `Access-Control-Allow-Origin: *` запрещён. Чужим Origin заголовки не выдаются.

## 8. Мониторы и управление трансляцией

### 8.1 Список мониторов

```json
{"v":1,"t":"list_monitors","request_id":"..."}
```

```json
{"v":1,"t":"monitors_list","request_id":"...","selected_monitor_id":"\\\\.\\DISPLAY1",
 "monitors":[{"id":"\\\\.\\DISPLAY1","index":1,"label":"Монитор 1","width":1920,"height":1080,
 "x":0,"y":0,"primary":true}]}
```

Меню трея и список телефона используют один и тот же live-список. При `WM_DISPLAYCHANGE` список пересобирается; активная трансляция с исчезнувшим монитором останавливается с ошибкой `monitor_lost`.

### 8.2 Запуск из трея

1. ПК создаёт `task` kind=`stream_invite` для выбранного монитора (live или queued).
2. Телефон открывает `StreamActivity`, биндит UDP-сокет и отправляет:
```json
{"v":1,"t":"stream_ready","task_id":"...","udp_port":50123}
```
3. ПК инициализирует encoder, генерирует новый случайный ненулевой `stream_id` (`u32`) и отправляет:
```json
{"v":1,"t":"stream_start","stream_id":305419896,"monitor_id":"\\\\.\\DISPLAY1",
 "codec":"h264","profile":"baseline","width":1280,"height":720,"fps":30,
 "sps":"...","pps":"...","video_port":47823}
```
`stream_id` из этого JSON побайтово совпадает с полем `stream_id` в 24-байтном заголовке каждого UDP-пакета этого потока.
4. Телефон настраивает MediaCodec и отвечает:
```json
{"v":1,"t":"decoder_ready","stream_id":305419896}
```
5. ПК запускает DXGI capture и отправляет первый IDR.

### 8.3 Запуск с телефона и переключение

```json
{"v":1,"t":"request_stream","request_id":"...","monitor_id":"\\\\.\\DISPLAY1","udp_port":50123}
```

ПК выбирает монитор, обновляет своё меню и сразу отправляет `stream_start`; далее `decoder_ready` и захват. Если уже идёт другая трансляция — ошибка `stream_busy`.

```json
{"v":1,"t":"switch_monitor","request_id":"...","monitor_id":"\\\\.\\DISPLAY2"}
```

ПК останавливает старый capture/encoder, отправляет `stream_stop` с `reason:"monitor_switch"`, инициализирует новый encoder, отправляет новый `stream_start` с новым `stream_id`. Старые UDP-пакеты игнорируются по `stream_id`. Телефон пересоздаёт/переконфигурирует decoder и снова присылает `decoder_ready`.

### 8.4 Остановка

```json
{"v":1,"t":"stream_stop","stream_id":305419896,"reason":"user_tray","keep_viewer":false}
```

Причины: `user_tray`, `viewer_closed`, `monitor_switch`, `phone_disconnected`, `capture_error`, `monitor_lost`, `video_timeout`, `decoder_error`.

При `monitor_switch` `keep_viewer=true`. На остальных причинах телефон закрывает просмотрщик/показывает ошибку. Закрытие `StreamActivity` всегда отправляет `viewer_closed`. Разрыв TCP-сессии немедленно останавливает захват и освобождает encoder.

## 9. Видео, UDP 47823

Заголовок датаграммы — 24 байта:

```text
0  u32 stream_id
4  u32 frame_id
8  u64 pts_us
16 u16 fragment_index
18 u16 fragment_count
20 u16 payload_len
22 u8  flags          // bit0 = keyframe
23 u8  version        // 1
24 payload[payload_len]
```

Полезная нагрузка — H.264 Annex B, нарезанная по 1200 байт. Смещение фрагмента = `fragment_index * 1200`; все фрагменты кроме последнего ровно 1200 байт. Максимальный access unit — 4 МиБ. Максимум 3500 фрагментов.

Сервер шлёт на IP TCP-соединения телефона и UDP-порт, полученный в `stream_ready`/`request_stream`, с source port 47823. Телефон фильтрует source и `stream_id`.

Восстановление:

- Кадр принимается только целиком, иначе отбрасывается; битые данные в MediaCodec не попадают.
- Пакеты могут переставляться внутри кадра; собираем bitmap’ом.
- Кадры декодируются строго по возрастанию `frame_id`. Пропуск номера → `pli`, ожидание IDR; P-кадры до IDR отбрасываются.
- Телефон шлёт не чаще раза в 300 мс:
```json
{"v":1,"t":"pli","stream_id":305419896,"reason":"loss"}
```
- ПК форсирует IDR на следующем закодированном кадре. Если экран статичен, ПК должен получить/закодировать последний доступный кадр как IDR, а не ждать изменения рабочего стола.
- Первый кадр потока — всегда IDR. После первого выведенного кадра телефон шлёт:
```json
{"v":1,"t":"video_started","stream_id":305419896}
```
Если ПК не получил это сообщение за 700 мс, он один раз повторно отправляет стартовый IDR; через 3 с — `stream_stop` `video_timeout`.
- Статичный рабочий стол новых кадров не порождает. Android не должен ждать «следующий буфер»: последний кадр остаётся на SurfaceView. При пересоздании Surface/повороте телефон шлёт `pli`; ПК восстанавливает картинку из последнего захваченного кадра, не включая постоянный поток.
- ПК: H.264, без B-кадров, low-latency режим, CBR, 720p/30, около 4 Мбит/с, GOP 2 с. Периодический IDR плюс IDR по PLI.
- Android: MediaCodec → SurfaceView; `KEY_LOW_LATENCY` включается на API 30+, если кодек его принимает; вывод на Surface сразу, без промежуточного TextureView. Декодер и сетевой приём работают в отдельных потоках.

## 10. Управление мышью

Режим по умолчанию — только просмотр. На старте каждого stream `control_mode=false`.

```json
{"v":1,"t":"control_mode","enabled":true}
```

```json
{"v":1,"t":"input","kind":"move","dx":3,"dy":-1}
{"v":1,"t":"input","kind":"button","button":"left","action":"down"}
{"v":1,"t":"input","kind":"button","button":"left","action":"up"}
{"v":1,"t":"input","kind":"button","button":"right","action":"down"}
{"v":1,"t":"input","kind":"button","button":"right","action":"up"}
{"v":1,"t":"input","kind":"wheel","dx":0,"dy":-120}
```

- Движение относительное; ПК ограничивает dx/dy диапазоном ±4096.
- `button`: строго `left` | `right` (middle зарезервирован и в v1 не отправляется). Tap = left down/up; long-press или two-finger tap = right down/up; double tap = два левых клика; two-finger swipe = wheel (кратно 120).
- Правая кнопка обязательна для полноценного управления: телефон отправляет пару `right` down/up, ПК транслирует её в `SendInput` с `MOUSEEVENTF_RIGHTDOWN`/`MOUSEEVENTF_RIGHTUP`. Контекстное меню Windows должно открываться так же, как от физической мыши.
- ПК применяет `SendInput` только если активен stream и `control_mode=true`; иначе input молча игнорируется.
- `control_mode` сбрасывается при stop/разрыве. Input не ставится в очередь и не персистится.

## 11. Состояния

**TCP link:** `discovering → connecting → hello → authenticating → ready → closed`.
Таймаут hello/auth — 5 с; heartbeat dead — 70 с.

**ПК stream:** `idle → awaiting_viewer → negotiating → streaming → stopping → idle`.
- `awaiting_viewer`: отправлен/поставлен в очередь `stream_invite`.
- `negotiating`: получен `stream_ready`/`request_stream`, ожидается `decoder_ready` (таймаут 8 с).
- `streaming`: capture + encoder + UDP.
- При разрыве TCP, tray stop, viewer_closed или ошибке — немедленный `stopping`.
- Повторный запрос при активном stream → `stream_busy`; переключение только через `switch_monitor`.

**Android:** `no_service` (экономный) / `linked_idle` / `opening_viewer` / `preparing` / `watching` / `control` / `error`.
В фоне уведомление создаётся только LinkService; foreground-открытие допускается лишь когда Activity уже видима.

## 12. Ошибки и таймауты

```json
{"v":1,"t":"error","code":"bad_monitor","message":"Monitor not found","request_id":"...","retryable":false}
```

Основные коды: `unsupported_version`, `bad_message`, `bad_frame`, `hello_timeout`, `auth_timeout`, `unauthorized`, `pairing_closed`, `pairing_invalid_code`, `pairing_rate_limited`, `not_paired`, `unknown_monitor`, `monitor_lost`, `stream_busy`, `stream_not_active`, `video_timeout`, `decoder_error`, `url_invalid`, `open_failed`, `file_busy`, `file_io`, `internal_error`.

| Параметр | Значение |
|---|---|
| Pairing window | 90 с, 5 попыток |
| Pending TTL | 120 с |
| File offer / accept | 120 с |
| Auth timeout | 5 с |
| Heartbeat | 25 с / dead 70 с |
| Decoder ready timeout | 8 с |
| First video frame | повтор IDR через 700 мс, fail через 3 с |
| Incomplete UDP frame | сброс через 150 мс |
| PLI debounce | 300 мс |
| Max control JSON | 256 КиБ |
| Max clipboard | 64 КиБ UTF-8 |
| Max file (both directions) | 4 ГиБ |
| Max video AU | 4 МиБ |
| Video fragment payload | 1200 байт |

## 13. Безопасность

- Соединение и pairing рассчитаны на доверенную локальную сеть; TLS/шифрование видео в v1 отсутствуют. На публичном Wi-Fi не использовать.
- Пароль/токены не пишутся в лог; URL по умолчанию не логируются.
- Loopback HTTP недоступен из LAN; расширение имеет только loopback host permission. Для Chromium Origin проверяется точным ID, для Gecko — канонический `moz-extension://<uuid>` + фиксированный gecko.id; web-Origin допускается только с валидным Bearer-токеном.
- Телефон не принимает произвольные URL из сети: `handoff_to_pc` доступен только после HMAC-auth.
- Файловый порт 47824 принимает только handshake с одноразовым токеном, выданным по уже аутентифицированному control-соединению; токен живёт одну передачу. Приёмник проверяет точный размер и пишет только в Downloads/LanLink.
- Loopback CLI-endpoint’ы требуют локальный заголовок `X-LanLink-CLI: 1`; браузерный запрос с таким заголовком не пройдёт CORS-preflight. Это защита от случайного вызова со страницы, но не от вредоносного локального процесса.
- Ввод мыши — только явно включённый режим, только во время трансляции; нет глобального фонового управления.
