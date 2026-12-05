# Загрузка расширения LanLink

1. Соберите папки и пакеты: `powershell -ExecutionPolicy Bypass -File extension/build.ps1`.
2. **Chrome / Edge:** откройте `chrome://extensions` (или `edge://extensions`), включите «Режим разработчика» → «Загрузить распакованное» → `extension/dist-chrome`.
3. **Zen Browser:** откройте `about:debugging#/runtime/this-firefox` → «Загрузить временное дополнение» → выберите `extension/dist-zen/manifest.json` (или собранный `extension/lanlink-zen.xpi`).
4. Постоянная установка `.xpi` в Zen/Firefox требует подписи Mozilla; для разработки используйте временную загрузку через `about:debugging`.
5. Клик по иконке или `Alt+Shift+S` отправляет вкладку; порт и токен — в настройках расширения (`options.html`).
