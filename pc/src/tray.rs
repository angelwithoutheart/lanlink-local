use crate::hub::Hub;
use crate::model::UiSnapshot;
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
        let _ = self.tray.set_tooltip(Some(tooltip));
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
            "stream_toggle" => {
                let phase = self.hub.toggle_stream_stub();
                match phase {
                    Phase::AwaitingViewer => crate::logging::info("stream stub armed"),
                    Phase::Idle => crate::logging::info("stream stub stopped"),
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
        Phase::Idle => "Запустить трансляцию (заглушка)",
        Phase::AwaitingViewer => "Остановить трансляцию (заглушка)",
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
        let stream_id = snapshot
            .stream_id
            .map(|id| format!(" · stream_id {id}"))
            .unwrap_or_default();
        append_item(
            &menu,
            &MenuItem::with_id(
                "stream_hint",
                format!(
                    "Видеоконвейер ещё не реализован · UDP {}{stream_id}",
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

fn build_tooltip(snapshot: &UiSnapshot) -> String {
    if let Some(code) = &snapshot.pairing_code {
        return format!("LanLink · код {code}");
    }
    if let Some(name) = &snapshot.phone_online {
        return format!("LanLink · {name} подключён");
    }
    if let Some(stream_id) = snapshot.stream_id {
        return format!("LanLink · трансляция-заглушка #{stream_id}");
    }
    if let Some(name) = &snapshot.paired_name {
        return format!("LanLink · {name} не в сети");
    }
    "LanLink · телефон не сопряжён".to_string()
}

fn task_label(kind: &str) -> &'static str {
    match kind {
        "handoff" => "передача ссылки",
        "stream_invite" => "приглашение к трансляции",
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
