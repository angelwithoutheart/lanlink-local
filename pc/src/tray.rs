use crate::hub::Hub;
use crate::model::{BatteryState, UiSnapshot};
use crate::stream::Phase;
use crate::window;
use std::sync::Arc;
use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

pub struct TrayApp {
    hub: Arc<Hub>,
    tray: TrayIcon,
}

impl TrayApp {
    pub fn new(hub: Arc<Hub>) -> Result<Self, String> {
        let snapshot = hub.snapshot();
        let menu = build_menu(&snapshot, &hub.pc_name());
        let tooltip = build_tooltip(&snapshot);
        let icon = make_icon().map_err(|error| format!("tray icon: {error}"))?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_guid(crate::win32::TRAY_GUID)
            .with_tooltip(tooltip)
            .with_icon(icon)
            .with_menu_on_left_click(true)
            .build()
            .map_err(|error| format!("tray icon: {error}"))?;
        Ok(Self { hub, tray })
    }

    pub fn rebuild(&self) {
        let snapshot = self.hub.snapshot();
        if !self.hub.pairing_is_open() {
            window::set_pairing_timer(false);
        }
        let menu = build_menu(&snapshot, &self.hub.pc_name());
        self.tray.set_menu(Some(Box::new(menu)));
        let tooltip = build_tooltip(&snapshot);
        crate::win32::set_tray_tooltip(&tooltip);
        if self.hub.take_low_battery_notification() {
            if let Some(battery) = snapshot.battery.as_ref().filter(|battery| battery.online) {
                let name = snapshot.phone_online.as_deref().unwrap_or("телефон");
                crate::logging::info(&format!(
                    "low battery notification shown: {}%",
                    battery.level
                ));
                crate::win32::notify_low_battery(name, battery.level);
            }
        }
    }

    pub fn drain_menu_events(&self) {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if !self.handle_menu_event(&event.id) {
                crate::logging::error(&format!("unknown menu item: {}", event.id.0));
            }
        }
    }

    pub fn on_display_change(&self) {
        let monitors = crate::monitors::enumerate();
        self.hub.set_monitors(monitors);
        self.rebuild();
    }

    pub fn on_timer_tick(&self) {
        if self.hub.expire_pairing() {
            window::set_pairing_timer(false);
        }
        self.rebuild();
    }

    fn handle_menu_event(&self, id: &MenuId) -> bool {
        match id.0.as_str() {
            "pair_open" => {
                self.hub.open_pairing();
                crate::logging::info("pairing window opened");
                window::set_pairing_timer(true);
                self.rebuild();
                true
            }
            "pair_cancel" => {
                self.hub.cancel_pairing();
                window::set_pairing_timer(false);
                self.rebuild();
                true
            }
            "forget_phone" => {
                self.hub.forget_phone();
                window::set_pairing_timer(false);
                crate::logging::info("paired phone removed");
                self.rebuild();
                true
            }
            "send_file" => {
                let hub = Arc::clone(&self.hub);
                std::thread::Builder::new()
                    .name("lanlink-pick-files".to_string())
                    .spawn(move || match crate::win32::pick_files() {
                        Ok(paths) if paths.is_empty() => {}
                        Ok(paths) => {
                            match hub.enqueue_outgoing_files(paths) {
                                Ok(count) => {
                                    crate::logging::info(&format!(
                                        "{count} file(s) queued for the phone"
                                    ));
                                    if !hub.phone_online() {
                                        crate::win32::notify_tray(
                                            "LanLink — файлы в очереди",
                                            "Телефон не в сети. Передача начнётся после подключения (120 с).",
                                        );
                                    }
                                }
                                Err(error) => {
                                    crate::logging::error(&format!(
                                        "file send failed: {error}"
                                    ));
                                    crate::win32::notify_tray(
                                        "LanLink — файл не отправлен",
                                        &error,
                                    );
                                }
                            }
                        }
                        Err(error) => {
                            crate::logging::error(&format!("file picker failed: {error}"));
                            crate::win32::notify_tray("LanLink — файл не выбран", &error);
                        }
                    })
                    .ok();
                self.rebuild();
                true
            }
            "open_downloads" => {
                match crate::file_transfer::downloads_dir() {
                    Ok(dir) => {
                        if let Err(error) = crate::win32::open_path(&dir) {
                            crate::logging::error(&format!("open downloads failed: {error}"));
                            crate::win32::notify_tray("LanLink — папка загрузок", &error);
                        }
                    }
                    Err(error) => {
                        crate::logging::error(&format!("downloads dir failed: {error}"));
                        crate::win32::notify_tray("LanLink — папка загрузок", &error.to_string());
                    }
                }
                true
            }
            "send_clipboard" => {
                let hub = Arc::clone(&self.hub);
                std::thread::Builder::new()
                    .name("lanlink-clipboard-pc".to_string())
                    .spawn(move || {
                        let text = match crate::win32::get_clipboard_text() {
                            Ok(Some(text)) if !text.is_empty() => text,
                            Ok(_) => {
                                crate::win32::notify_tray(
                                    "LanLink — буфер обмена",
                                    "В буфере обмена нет текста.",
                                );
                                return;
                            }
                            Err(error) => {
                                crate::logging::error(&format!("clipboard read failed: {error}"));
                                crate::win32::notify_tray("LanLink — буфер обмена", &error);
                                return;
                            }
                        };
                        match hub.send_clipboard_to_phone(text) {
                            Ok(crate::model::Delivery::Delivered) => crate::win32::notify_tray(
                                "LanLink — буфер обмена",
                                "Текст отправлен на телефон.",
                            ),
                            Ok(crate::model::Delivery::Queued) => crate::win32::notify_tray(
                                "LanLink — буфер обмена",
                                "Телефон не в сети. Текст поставлен в очередь (120 с).",
                            ),
                            Err(error) => {
                                crate::logging::error(&format!("clipboard send failed: {error}"));
                                crate::win32::notify_tray("LanLink — буфер обмена", &error);
                            }
                        }
                    })
                    .ok();
                true
            }
            "stream_toggle" => {
                let phase = self.hub.toggle_stream();
                match phase {
                    Phase::AwaitingViewer => crate::logging::info("stream invite armed"),
                    Phase::Negotiating | Phase::Streaming => crate::logging::info("stream active"),
                    Phase::Stopping => crate::logging::info("stream stopping"),
                    Phase::Idle => crate::logging::info("stream stopped"),
                }
                self.rebuild();
                true
            }
            "quit" => {
                crate::logging::info("shutting down");
                window::quit();
                true
            }
            other => {
                if let Some(monitor_id) = other.strip_prefix("monitor:") {
                    if self.hub.select_monitor(monitor_id) {
                        crate::logging::info(&format!("selected monitor: {monitor_id}"));
                    }
                    self.rebuild();
                    true
                } else {
                    false
                }
            }
        }
    }
}

fn build_menu(snapshot: &UiSnapshot, pc_name: &str) -> Menu {
    let menu = Menu::new();
    let phone_status = match (&snapshot.phone_online, &snapshot.paired_name) {
        (Some(name), _) => format!("Телефон: {name} — подключён"),
        (None, Some(name)) => format!("Телефон: {name} — не в сети"),
        (None, None) => "Телефон не сопряжён".to_string(),
    };
    append_item(
        &menu,
        &MenuItem::with_id("status_phone", phone_status, false, None),
    );
    if let Some(battery) = &snapshot.battery {
        append_item(
            &menu,
            &MenuItem::with_id("status_battery", battery_label(battery), false, None),
        );
    }
    append_item(
        &menu,
        &MenuItem::with_id("status_pc", format!("Компьютер: {pc_name}"), false, None),
    );
    if let Some(kind) = &snapshot.pending_kind {
        append_item(
            &menu,
            &MenuItem::with_id(
                "status_task",
                format!("Ожидает подтверждения: {}", task_label(kind)),
                false,
                None,
            ),
        );
    }
    append_item(&menu, &PredefinedMenuItem::separator());

    if let Some(code) = &snapshot.pairing_code {
        let remaining = snapshot
            .pairing_remaining_secs
            .map(|seconds| format!(" · {seconds} с"))
            .unwrap_or_default();
        append_item(
            &menu,
            &MenuItem::with_id(
                "pair_code",
                format!("Код сопряжения: {code}{remaining}"),
                false,
                None,
            ),
        );
        append_item(
            &menu,
            &MenuItem::with_id("pair_open", "Новый код сопряжения", true, None),
        );
        append_item(
            &menu,
            &MenuItem::with_id("pair_cancel", "Отменить сопряжение", true, None),
        );
    } else {
        append_item(
            &menu,
            &MenuItem::with_id("pair_open", "Открыть окно сопряжения", true, None),
        );
    }
    if snapshot.paired_name.is_some() {
        append_item(
            &menu,
            &MenuItem::with_id("forget_phone", "Забыть телефон", true, None),
        );
    }
    append_item(&menu, &PredefinedMenuItem::separator());
    let paired = snapshot.paired_name.is_some();
    append_item(
        &menu,
        &MenuItem::with_id("send_file", "Отправить файл на телефон…", paired, None),
    );
    append_item(
        &menu,
        &MenuItem::with_id(
            "open_downloads",
            "Открыть папку загрузок LanLink",
            true,
            None,
        ),
    );
    append_item(
        &menu,
        &MenuItem::with_id(
            "send_clipboard",
            "Отправить буфер обмена на телефон",
            paired,
            None,
        ),
    );
    append_item(&menu, &PredefinedMenuItem::separator());

    let monitor_menu = Submenu::new("Мониторы", true);
    if snapshot.monitors.is_empty() {
        append_submenu(
            &monitor_menu,
            &MenuItem::with_id("no_monitors", "Мониторы не найдены", false, None),
        );
    } else {
        for monitor in &snapshot.monitors {
            let checked = snapshot.selected_monitor_id.as_deref() == Some(monitor.id.as_str());
            append_submenu(
                &monitor_menu,
                &CheckMenuItem::with_id(
                    format!("monitor:{}", monitor.id),
                    &monitor.label,
                    true,
                    checked,
                    None,
                ),
            );
        }
    }
    append_item(&menu, &monitor_menu);

    let stream_label = match snapshot.stream {
        Phase::Idle => "Запустить трансляцию",
        Phase::AwaitingViewer => "Остановить приглашение",
        Phase::Negotiating | Phase::Streaming | Phase::Stopping => "Остановить трансляцию",
    };
    append_item(
        &menu,
        &MenuItem::with_id(
            "stream_toggle",
            stream_label,
            snapshot.selected_monitor_id.is_some(),
            None,
        ),
    );
    if snapshot.stream != Phase::Idle {
        let phase_label = match snapshot.stream {
            Phase::AwaitingViewer => "ожидание телефона",
            Phase::Negotiating => "согласование",
            Phase::Streaming => "идёт",
            Phase::Stopping => "остановка",
            Phase::Idle => "",
        };
        let stream_id = snapshot
            .stream_id
            .map(|id| format!(" · #{id}"))
            .unwrap_or_default();
        append_item(
            &menu,
            &MenuItem::with_id(
                "stream_hint",
                format!(
                    "Трансляция: {phase_label}{stream_id} · UDP {}",
                    crate::stream::VIDEO_PORT
                ),
                false,
                None,
            ),
        );
    }
    append_item(&menu, &PredefinedMenuItem::separator());
    append_item(&menu, &MenuItem::with_id("quit", "Выход", true, None));
    menu
}

fn battery_label(battery: &BatteryState) -> String {
    let charge = if battery.charging { " ⚡" } else { "" };
    if battery.online {
        format!("Батарея: {}%{charge}", battery.level)
    } else {
        format!("Батарея: {}%{charge} · не в сети", battery.level)
    }
}

fn build_tooltip(snapshot: &UiSnapshot) -> String {
    if let Some(code) = &snapshot.pairing_code {
        return format!("LanLink · код {code}");
    }
    if let Some(name) = &snapshot.phone_online {
        if let Some(battery) = &snapshot.battery {
            let charge = if battery.charging { " ⚡" } else { "" };
            return format!("LanLink · {name}: {}%{charge}", battery.level);
        }
        return format!("LanLink · {name} подключён");
    }
    if let Some(stream_id) = snapshot.stream_id {
        return format!("LanLink · трансляция #{stream_id}");
    }
    if let Some(name) = &snapshot.paired_name {
        if let Some(battery) = &snapshot.battery {
            let charge = if battery.charging { " ⚡" } else { "" };
            return format!("LanLink · {name}: {}%{charge} (не в сети)", battery.level);
        }
        return format!("LanLink · {name} не в сети");
    }
    "LanLink · телефон не сопряжён".to_string()
}

fn task_label(kind: &str) -> &'static str {
    match kind {
        "handoff" => "передача ссылки",
        "stream_invite" => "приглашение к трансляции",
        "clipboard" => "буфер обмена",
        _ => "задача",
    }
}

fn append_item(menu: &Menu, item: &dyn IsMenuItem) {
    if let Err(error) = menu.append(item) {
        crate::logging::error(&format!("menu append failed: {error}"));
    }
}

fn append_submenu(menu: &Submenu, item: &dyn IsMenuItem) {
    if let Err(error) = menu.append(item) {
        crate::logging::error(&format!("submenu append failed: {error}"));
    }
}

const ICON_SIZE: u32 = 32;
const ICON_RGBA: [u8; (ICON_SIZE * ICON_SIZE * 4) as usize] = build_icon_rgba();

/// Flat 32x32 RGBA tray icon generated at compile time. No `ico`/`image` crate.
const fn build_icon_rgba() -> [u8; (ICON_SIZE * ICON_SIZE * 4) as usize] {
    let mut pixels = [0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
    let mut y = 0u32;
    while y < ICON_SIZE {
        let mut x = 0u32;
        while x < ICON_SIZE {
            let dx = x as i32 - 16;
            let dy = y as i32 - 16;
            if dx * dx + dy * dy <= 14 * 14 {
                let index = ((y * ICON_SIZE + x) * 4) as usize;
                let vertical = x >= 10 && x <= 13 && y >= 8 && y <= 22;
                let horizontal = x >= 10 && x <= 21 && y >= 19 && y <= 22;
                let color = if vertical || horizontal {
                    [255u8, 255, 255, 255]
                } else {
                    [37u8, 99, 235, 255]
                };
                pixels[index] = color[0];
                pixels[index + 1] = color[1];
                pixels[index + 2] = color[2];
                pixels[index + 3] = color[3];
            }
            x += 1;
        }
        y += 1;
    }
    pixels
}

fn make_icon() -> Result<Icon, String> {
    Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(battery: BatteryState, phone_online: Option<&str>) -> UiSnapshot {
        UiSnapshot {
            paired_name: Some("realme 12".to_string()),
            phone_online: phone_online.map(str::to_string),
            pairing_code: None,
            pairing_remaining_secs: None,
            monitors: Vec::new(),
            selected_monitor_id: None,
            battery: Some(battery),
            pending_kind: None,
            stream: Phase::Idle,
            stream_id: None,
        }
    }

    #[test]
    fn live_battery_is_shown_in_menu_and_tooltip() {
        let snapshot = snapshot(
            BatteryState {
                level: 84,
                charging: true,
                online: true,
            },
            Some("realme 12"),
        );
        let tooltip = build_tooltip(&snapshot);
        assert!(tooltip.contains("realme 12: 84%"));
        assert!(tooltip.contains('⚡'));
        assert!(battery_label(snapshot.battery.as_ref().unwrap()).contains("84%"));
    }

    #[test]
    fn disconnected_battery_stays_as_cached_offline_value() {
        let snapshot = snapshot(
            BatteryState {
                level: 84,
                charging: false,
                online: false,
            },
            None,
        );
        let tooltip = build_tooltip(&snapshot);
        assert!(tooltip.contains("realme 12: 84%"));
        assert!(tooltip.contains("(не в сети)"));
        let label = battery_label(snapshot.battery.as_ref().unwrap());
        assert!(label.contains("84%"));
        assert!(label.contains("не в сети"));
    }
}
