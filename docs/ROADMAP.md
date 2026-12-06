# LanLink Roadmap

## Этап 1 (текущий): Доводка базы Android, Handoff и фиксы ПК

- Edge-to-edge для `targetSdk 35`: инсеты `systemBars | displayCutout`, читаемый статус-бар.
- Экономный режим: `LinkService` только по явному переключателю «Работать в фоне» (по умолчанию выключен).
  Без сервиса активность держит короткое подключение, пока открыта, и забирает отложенный `task` (TTL 120 с).
- Сеть только через активный Wi-Fi: `ConnectivityManager` + `LinkProperties` + `NetworkCallback`,
  без VPN/tun/cellular и без холостых TCP-реконнектов при отсутствии Wi-Fi. Если non-bypassable VPN
  запрещает `Network.bindSocket`, UDP/TCP-сокеты привязываются к IPv4-адресу Wi-Fi (LAN идёт мимо VPN).
- `ShareActivity` для `ACTION_SEND text/plain`: первый валидный `http/https` URL → `handoff_to_pc`.
- Показ таймкода при Handoff с ПК (`MM:SS` / `HH:MM:SS`).
- Сборка: R8 + shrinkResources, локальная подпись release, Gradle Wrapper, чистый `lintDebug`.
- ПК: атомарная запись `config.json` через `MoveFileExW`, CORS preflight для Gecko page-origin.
- Проверка: `cargo test`, `gradlew :app:lintDebug :app:testDebugUnitTest :app:assembleRelease`,
  установка на realme 12 и проверка запуска по текстовым логам.

## Этап 2: Заряд телефона в трее и Wireless Battery

- Показ уровня заряда подключённого телефона в меню `lanlink.exe`.
- Интеграция с `D:\Wireless Battery\WirelessBattery.exe` через локальный `StartMenuCompanion.json`.
- Обновление состояния без polling-таймера; остановка чтения при отключении телефона.

## Этап 3: Трансляция экрана ПК → Телефон

- DXGI Desktop Duplication + Media Foundation H.264.
- UDP 47823 с 24-байтовым заголовком, сборка кадров и PLI.
- `StreamActivity` + `MediaCodec` → `SurfaceView`, низкая задержка.
- `SendInput` для мыши только при явно включённом режиме управления.

## Этап 4: Файлы и буфер обмена

- Быстрая передача файлов ПК ↔ Телефон.
- Общий буфер обмена.
- Quick Settings Tile для быстрых действий без открытия приложения.

## Этап 5: Камера как сканер документов

- Камера телефона как сканер документов.
- Снимок документа сразу на ПК.
- Минимальная обработка перспективы/контраста без тяжёлых библиотек.
