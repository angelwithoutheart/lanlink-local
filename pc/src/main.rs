#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod battery_companion;
mod browser_ext;
mod config;
mod discovery;
mod handoff;
mod http_api;
mod hub;
mod link;
mod logging;
mod model;
mod monitors;
mod netif;
mod protocol;
mod stream;
mod tray;
mod win32;
mod window;

use crate::hub::Hub;
use crate::tray::TrayApp;
use crate::window::HiddenWindow;
use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    // Must run before any window/display call: monitors, future DXGI capture
    // and SendInput then use physical pixels at 125-200% Windows scaling.
    let dpi_result = win32::set_dpi_awareness();

    let dir = match config::app_dir() {
        Ok(dir) => dir,
        Err(error) => {
            win32::fatal_message(&format!(
                "Не удалось создать каталог конфигурации LanLink:\n{error}"
            ));
            return;
        }
    };
    logging::init(&dir.join("lanlink.log"));
    if let Err(error) = dpi_result {
        logging::error(&format!("DPI awareness setup failed: {error}"));
    }

    let _instance = match win32::SingleInstance::acquire("Local\\LanLink.SingleInstance.v1") {
        Ok(Some(instance)) => instance,
        Ok(None) => {
            logging::error("another LanLink instance is already running");
            win32::fatal_message("LanLink уже запущен. Проверьте значок в системном трее.");
            return;
        }
        Err(error) => {
            logging::error(&format!("single-instance mutex failed: {error}"));
            return;
        }
    };

    if let Err(error) = run(dir.clone()) {
        logging::error(&format!("fatal startup error: {error}"));
        win32::fatal_message(&format!(
            "Не удалось запустить LanLink:\n{error}\n\nЛог: {}",
            dir.join("lanlink.log").display()
        ));
    }
}

fn run(dir: PathBuf) -> Result<(), String> {
    let config = config::load_or_create(&dir)
        .map_err(|error| format!("Не удалось прочитать конфигурацию: {error}"))?;
    let pc_name = config.pc_name.clone();
    logging::info(&format!("LanLink starting for {pc_name}"));

    let hidden_window =
        HiddenWindow::create().map_err(|error| format!("Не удалось создать окно: {error}"))?;
    let hub = Arc::new(Hub::new(config, dir));
    let monitors = monitors::enumerate();
    logging::info(&format!("found {} display(s)", monitors.len()));
    hub.set_monitors(monitors);

    let tray = TrayApp::new(Arc::clone(&hub))?;
    link::spawn(Arc::clone(&hub)).map_err(|error| format!("TCP 47822: {error}"))?;
    discovery::spawn(Arc::clone(&hub)).map_err(|error| format!("UDP 47820: {error}"))?;
    http_api::spawn(Arc::clone(&hub)).map_err(|error| format!("HTTP 47821: {error}"))?;
    tray.rebuild();

    logging::info("LanLink ready");
    while HiddenWindow::pump_one() {
        if window::take_display_changed() {
            tray.on_display_change();
        }
        if window::take_timer_tick() {
            tray.on_timer_tick();
        }
        if window::take_ui_wake() {
            tray.rebuild();
        }
        tray.drain_menu_events();
    }

    logging::info("message loop stopped");
    drop(tray);
    drop(hidden_window);
    Ok(())
}
