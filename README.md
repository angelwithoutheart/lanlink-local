# LanLink Local

Локальная связка **Windows ПК ↔ Android ↔ браузер** без облака и внешних серверов.

LanLink отправляет текущую вкладку с телефона на ПК, сохраняет позицию видео и
закладывает транспорт для локального стриминга экрана по LAN. Связь идёт
напрямую между устройствами; на ПК HTTP API слушает только `127.0.0.1`.

## Компоненты

| Путь | Что это |
|---|---|
| `pc/` | Windows-агент на Rust: трей, discovery, pairing, TCP control, loopback HTTP API, handoff |
| `android/` | Android-клиент на Kotlin: discovery, pairing, Share Intent, управление ПК |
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
gradle :app:assembleDebug
```

Нужен Android SDK и установленный Gradle; wrapper в репозиторий не включён.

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
```

Smoke-тест проверяет Chrome/Zen CORS, preflight, общий токен, handoff,
запросы без `Origin` и отклонение сторонних Origin.

## Документация

- [docs/PROTOCOL.md](docs/PROTOCOL.md) — протокол, pairing, HTTP API и CORS.
- [docs/PC.md](docs/PC.md) — устройство Windows-агента.
- [docs/BROWSERS.md](docs/BROWSERS.md) — установка расширения.
- [docs/DEPENDENCIES.md](docs/DEPENDENCIES.md) — зависимости и бюджет ресурсов.

## Статус

Работают discovery, pairing, handoff URL/позиции видео, управление мониторами и
браузерное расширение. Захват экрана, H.264-кодирование и видео-стриминг пока
развиваются в `pc/src/stream/`.

## Лицензия

MIT — см. [LICENSE](LICENSE).
