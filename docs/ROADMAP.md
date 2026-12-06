# LanLink Roadmap

## Этап 1 (готов): Доводка базы Android, Handoff и фиксы ПК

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

## Этап 2 (готов): Заряд телефона в трее и Wireless Battery

- Показ уровня заряда подключённого телефона в меню `lanlink.exe`.
- Интеграция с `D:\Wireless Battery\WirelessBattery.exe` через локальный `StartMenuCompanion.json`.
- Обновление состояния без polling-таймера; остановка чтения при отключении телефона.

## Этап 3 (готов): Трансляция экрана ПК → Телефон

- DXGI Desktop Duplication + Media Foundation H.264.
- UDP 47823 с 24-байтовым заголовком, сборка кадров и PLI.
- `StreamActivity` + `MediaCodec` → `SurfaceView`, низкая задержка.
- `SendInput` для мыши только при явно включённом режиме управления.

## Этап 4 (готов): Файлы и буфер обмена

- Быстрая передача файлов ПК ↔ Телефон: до 20 файлов и 4 ГиБ за раз.
- `ShareActivity` заранее открывает дескрипторы файлов, поэтому передача продолжается
  после закрытия активности и отзыва URI-разрешения.
- Фоновый `FileUploadService` с `dataSync`, прогрессом, итоговым уведомлением и toast.
- Буфер обмена в обе стороны: кнопка в приложении, `ACTION_PROCESS_TEXT`, Quick Settings Tile.
- Уведомление с действием «Скопировать» для текста, полученного с ПК.

## Этап 5 (следующий): Камера как сканер документов

- Камера телефона как сканер документов.
- Снимок документа сразу на ПК.
- Минимальная обработка перспективы/контраста без тяжёлых библиотек.
