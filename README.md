# LanLink Local

Локальная связка **Windows ПК ↔ Android ↔ браузер** без облака и внешних серверов.

LanLink отправляет текущую вкладку с телефона на ПК, сохраняет позицию видео и
закладывает транспорт для локального стриминга экрана по LAN. Связь идёт
напрямую между устройствами; на ПК HTTP API слушает только `127.0.0.1`.

## Компоненты

| Путь | Что это |
|---|---|
| `pc/` | Windows-агент на Rust: трей, discovery, pairing, TCP control, loopback HTTP API, handoff, файлы и буфер обмена |
| `android/` | Android-клиент на Kotlin: discovery, pairing, Share Intent, файлы, clipboard, управление ПК |
| `extension/` | MV3-расширение для Chrome и Zen/Firefox: handoff вкладки и позиции видео |
| `docs/` | протокол, сборка, браузеры, зависимости и бюджет памяти |
| `tools/` | smoke-тест HTTP/CORS и замер idle-памяти |

## Быстрый старт

### Windows-агент

```powershell
cd pc
cargo build --release
cargo test
```

Готовый бинарник: `pc/target/release/lanlink.exe`.

### Браузерное расширение

```powershell
powershell -ExecutionPolicy Bypass -File extension/build.ps1
```

- Chrome/Edge: `chrome://extensions` → «Загрузить распакованное» → `extension/dist-chrome`.
- Zen/Firefox: `about:debugging#/runtime/this-firefox` → «Загрузить временное дополнение» → `extension/dist-zen/manifest.json`.
- Горячая клавиша отправки вкладки: `Alt+Shift+S`.

Подробнее: [docs/BROWSERS.md](docs/BROWSERS.md).

### Android

```powershell
cd android
.\gradlew.bat :app:testDebugUnitTest :app:lintDebug :app:assembleRelease
```

Нужны Android SDK и JDK 17. Gradle wrapper уже в репозитории; путь к SDK задаётся
в `android/local.properties` (`sdk.dir=...`).

## Файлы и буфер обмена

- **ПК → телефон:** меню трея → «Отправить файлы на телефон…», либо
  `lanlink.exe --send "C:\path\file.pdf" "D:\photo.jpg"`. Принятые на Android файлы
  сохраняются в `Download/LanLink` через MediaStore; в уведомлении есть прогресс и
  кнопка открытия. Очередь живёт 120 секунд, размер одного файла — до 4 ГиБ.
- **Телефон → ПК:** «Поделиться» файлом в любом приложении → LanLink (один или
  несколько файлов, до 20 за раз и до 4 ГиБ каждый). ПК складывает их в
  `%USERPROFILE%\Downloads\LanLink`.
- **ПК → телефон (CLI):** `lanlink.exe --clipboard` отправляет текущий текст
  Windows-буфера; при офлайн-телефоне задача ждёт в очереди.
- **Телефон → ПК:** кнопка «Отправить буфер обмена на ПК» в приложении, плитка
  «На ПК» в шторке быстрых настроек или «LanLink» в меню выделенного текста.
- Из трея также доступны «Открыть папку принятых файлов» и «Отправить буфер обмена на телефон».
- Ярлык в `%APPDATA%\Microsoft\Windows\SendTo` (цель — `lanlink.exe`, аргументы —
  `--send`) позволяет отправлять файлы правой кнопкой → «Отправить».
- Приём файлов на Android реализован для Android 10+ (MediaStore Downloads);
  на более старых версиях показывается понятная ошибка.

Подробности протокола: [docs/PROTOCOL.md](docs/PROTOCOL.md).

## Проверки

```powershell
cd pc
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
cd ..
powershell -ExecutionPolicy Bypass -File tools/smoke_http_browsers.ps1
powershell -ExecutionPolicy Bypass -File tools/measure_memory.ps1
cd android
.\gradlew.bat :app:testDebugUnitTest :app:lintDebug
```

Smoke-тест проверяет Chrome/Zen CORS, preflight, общий токен, handoff,
запросы без `Origin` и отклонение сторонних Origin.

## Документация

- [docs/PROTOCOL.md](docs/PROTOCOL.md) — протокол, pairing, HTTP API и CORS.
- [docs/PC.md](docs/PC.md) — устройство Windows-агента.
- [docs/BROWSERS.md](docs/BROWSERS.md) — установка расширения.
- [docs/DEPENDENCIES.md](docs/DEPENDENCIES.md) — зависимости и бюджет ресурсов.

## Статус

Работают discovery, pairing, handoff URL/позиции видео, управление мониторами,
статус батареи телефона в приложении и трее (плюс карточка для BatteryHub),
браузерное расширение, передача файлов в обе стороны и текстовый буфер обмена.

Трансляция экрана ПК → телефон реализована: DXGI Desktop Duplication, Media
Foundation H.264, UDP 47823 с восстановлением по PLI (~90 мс), MediaCodec →
SurfaceView на Android, `WIFI_MODE_FULL_LOW_LATENCY` и управление мышью в
явно включённом режиме. Код находится в `pc/src/stream/` и
`android/.../StreamViewerActivity.kt`.

Файлы и clipboard не идут через видео- или extension-каналы: control-сообщения
идут по TCP 47822, а содержимое файла — по отдельному TCP 47824 с одноразовым
токеном. Это позволяет не раздувать кадры control-протокола и не менять
существующий handoff.

## Лицензия

MIT — см. [LICENSE](LICENSE).
