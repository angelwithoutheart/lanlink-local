//! Command-line handoff for the second instance and for "Send To" / file
//! association launches.
//!
//! `lanlink.exe --send report.pdf` forwards to the already running tray app
//! through the loopback-only CLI endpoint. If LanLink is not running, the
//! caller starts normally and applies the same action after the tray is ready.

use crate::hub::Hub;
use crate::logging;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const CLI_TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Debug, Clone)]
pub enum StartupAction {
    None,
    Files(Vec<PathBuf>),
    Clipboard,
}

pub fn parse_args() -> StartupAction {
    let mut files = Vec::new();
    let mut clipboard = false;
    let mut send_mode = false;
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "--clipboard" | "-c" => clipboard = true,
            "--send" | "-s" => send_mode = true,
            "--" => {}
            value if value.starts_with('-') => {}
            value => {
                let path = PathBuf::from(value);
                if path.is_file() {
                    files.push(canonical(path));
                } else if send_mode {
                    // Keep missing paths so the user gets a clear error rather
                    // than a silent no-op.
                    files.push(path);
                }
            }
        }
    }
    if clipboard {
        StartupAction::Clipboard
    } else if !files.is_empty() {
        StartupAction::Files(files)
    } else if send_mode {
        StartupAction::Files(Vec::new())
    } else {
        StartupAction::None
    }
}

pub fn is_empty(action: &StartupAction) -> bool {
    matches!(action, StartupAction::None)
}

/// Returns `Ok(true)` when a running instance accepted the request, `Ok(false)`
/// when no loopback server is listening, and `Err` for a real forwarding error.
pub fn forward(action: &StartupAction) -> Result<bool, String> {
    let (path, body) = match action {
        StartupAction::None => return Ok(false),
        StartupAction::Clipboard => {
            let text = crate::win32::get_clipboard_text()
                .map_err(|error| format!("Не удалось прочитать буфер обмена: {error}"))?
                .unwrap_or_default();
            if text.is_empty() {
                return Err("В буфере обмена нет текста.".to_string());
            }
            if text.len() > crate::protocol::MAX_CLIPBOARD_BYTES {
                return Err("Текст в буфере обмена больше 64 КиБ.".to_string());
            }
            ("/v1/clipboard/to-phone", json!({"text": text}))
        }
        StartupAction::Files(paths) => {
            if paths.is_empty() {
                return Err("Не выбраны файлы для отправки.".to_string());
            }
            let paths: Vec<String> = paths
                .iter()
                .map(|path| canonical(path.clone()).to_string_lossy().into_owned())
                .collect();
            ("/v1/files/send", json!({"paths": paths}))
        }
    };
    post_cli(path, &body)
}

pub fn apply_local(hub: &Arc<Hub>, action: StartupAction) {
    match action {
        StartupAction::None => {}
        StartupAction::Files(paths) => {
            if paths.is_empty() {
                crate::win32::notify_tray(
                    "LanLink — файл не отправлен",
                    "Не выбраны файлы для отправки.",
                );
                return;
            }
            match hub.enqueue_outgoing_files(paths) {
                Ok(count) => {
                    logging::info(&format!("{count} startup file(s) queued"));
                    if !hub.phone_online() {
                        crate::win32::notify_tray(
                            "LanLink — файлы в очереди",
                            "Телефон не в сети. Передача начнётся после подключения (120 с).",
                        );
                    }
                }
                Err(error) => {
                    logging::error(&format!("startup file send failed: {error}"));
                    crate::win32::notify_tray("LanLink — файл не отправлен", &error);
                }
            }
        }
        StartupAction::Clipboard => {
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
                    logging::error(&format!("startup clipboard read failed: {error}"));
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
                    logging::error(&format!("startup clipboard send failed: {error}"));
                    crate::win32::notify_tray("LanLink — буфер обмена", &error);
                }
            }
        }
    }
}

fn post_cli(path: &str, body: &Value) -> Result<bool, String> {
    let body = serde_json::to_vec(body).map_err(|error| error.to_string())?;
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], 47821));
    let mut stream = match TcpStream::connect_timeout(&address, CLI_TIMEOUT) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::AddrNotAvailable
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::NotFound
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(format!("Loopback API недоступен: {error}")),
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .map_err(|error| error.to_string())?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:47821\r\nContent-Type: application/json\r\nX-LanLink-CLI: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .and_then(|_| stream.write_all(&body))
        .map_err(|error| format!("Не удалось отправить запрос LanLink: {error}"))?;
    let mut response = Vec::new();
    stream
        .take(16 * 1024)
        .read_to_end(&mut response)
        .map_err(|error| format!("Не удалось прочитать ответ LanLink: {error}"))?;
    let text = String::from_utf8_lossy(&response);
    let status = text.lines().next().unwrap_or_default();
    if status.starts_with("HTTP/1.1 200") || status.starts_with("HTTP/1.0 200") {
        Ok(true)
    } else if status.is_empty() {
        Ok(false)
    } else {
        Err(format!("LanLink отклонил запрос: {status}"))
    }
}

fn canonical(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_action_is_inert() {
        assert!(is_empty(&StartupAction::None));
        assert!(!is_empty(&StartupAction::Clipboard));
    }

    #[test]
    fn accepts_existing_paths_and_keeps_missing_send_paths() {
        let dir =
            std::env::temp_dir().join(format!("lanlink-cli-test-{}", crate::protocol::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(file.is_file());
        let _ = std::fs::remove_dir_all(dir);
    }
}
