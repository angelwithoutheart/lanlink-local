use crate::handoff;
use crate::hub::{AuthError, AuthSuccess, Hub, PairError, PhoneConn};
use crate::protocol::{self, FrameError};
use crate::window;
use crossbeam_channel::{after, bounded, select, Sender};
use serde_json::{json, Value};
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const TCP_PORT: u16 = 47822;
const HEARTBEAT_MS: u64 = 25_000;
const DEAD_AFTER: Duration = Duration::from_secs(70);

pub fn spawn(hub: Arc<Hub>) -> io::Result<()> {
    spawn_on(hub, TCP_PORT)
}

fn spawn_on(hub: Arc<Hub>, port: u16) -> io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", port))?;
    thread::Builder::new()
        .name("lanlink-tcp".to_string())
        .spawn(move || accept_loop(listener, hub))
        .map(|_| ())
        .map_err(io::Error::other)
}

fn accept_loop(listener: TcpListener, hub: Arc<Hub>) {
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                let hub = Arc::clone(&hub);
                let _ = thread::Builder::new()
                    .name("lanlink-phone".to_string())
                    .spawn(move || {
                        if let Err(error) = handle_connection(stream, hub) {
                            crate::logging::error(&format!("phone connection failed: {error}"));
                        }
                    });
            }
            Err(error) => {
                crate::logging::error(&format!("tcp accept failed: {error}"));
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

fn handle_connection(mut stream: TcpStream, hub: Arc<Hub>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let server_nonce = protocol::b64_encode(&protocol::random_bytes(32));
    let hello = json!({
        "v": protocol::PROTO_VERSION,
        "t": "hello",
        "pc_id": hub.pc_id(),
        "pc_name": hub.pc_name(),
        "server_nonce": server_nonce,
        "proto": protocol::PROTO_VERSION,
        "pairing_open": hub.pairing_is_open(),
        "caps": ["handoff", "monitors", "stream", "input", "files", "clipboard"]
    });
    protocol::write_json_frame(&mut stream, &hello)?;

    let message = match protocol::read_json_frame(&mut stream) {
        Ok(Some(value)) => value,
        Ok(None) => return Ok(()),
        Err(error) => {
            send_direct_error(
                &mut stream,
                "bad_frame",
                "Could not read protocol frame",
                None,
                false,
            );
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                error.to_string(),
            ));
        }
    };

    if message.get("v").and_then(Value::as_u64) != Some(protocol::PROTO_VERSION as u64) {
        send_direct_error(
            &mut stream,
            "bad_message",
            "Unsupported protocol version",
            None,
            false,
        );
        return Ok(());
    }

    match message.get("t").and_then(Value::as_str).unwrap_or_default() {
        "pair_request" => {
            handle_pair_request(&mut stream, &hub, &message, &server_nonce)?;
            Ok(())
        }
        "auth" => {
            let auth = match authenticate(&hub, &message, &server_nonce) {
                Ok(auth) => auth,
                Err(_) => {
                    thread::sleep(Duration::from_millis(250));
                    send_direct_error(
                        &mut stream,
                        "unauthorized",
                        "Authentication failed",
                        None,
                        false,
                    );
                    return Ok(());
                }
            };
            let auth_ok = json!({
                "v": protocol::PROTO_VERSION,
                "t": "auth_ok",
                "session_id": auth.session_id,
                "server_proof": auth.server_proof,
                "pc_id": auth.pc_id,
                "heartbeat_ms": HEARTBEAT_MS
            });
            protocol::write_json_frame(&mut stream, &auth_ok)?;
            crate::logging::info(&format!("phone authenticated on {}", auth.pc_name));
            run_authenticated(stream, &hub, auth)
        }
        _ => {
            send_direct_error(
                &mut stream,
                "bad_message",
                "Expected pair_request or auth",
                None,
                false,
            );
            Ok(())
        }
    }
}

fn authenticate(hub: &Hub, message: &Value, server_nonce: &str) -> Result<AuthSuccess, AuthError> {
    let device_id = string_field(message, "device_id").ok_or(AuthError::Unauthorized)?;
    let client_nonce = string_field(message, "client_nonce").ok_or(AuthError::Unauthorized)?;
    let proof = string_field(message, "proof").ok_or(AuthError::Unauthorized)?;
    if !valid_device_id(device_id) || !protocol::valid_nonce(client_nonce) {
        return Err(AuthError::Unauthorized);
    }
    hub.authenticate(device_id, client_nonce, proof, server_nonce)
}

fn handle_pair_request(
    stream: &mut TcpStream,
    hub: &Hub,
    message: &Value,
    _server_nonce: &str,
) -> io::Result<()> {
    let Some(device_id) = string_field(message, "device_id") else {
        send_direct_error(stream, "bad_message", "device_id is required", None, false);
        return Ok(());
    };
    let Some(name) = string_field(message, "device_name") else {
        send_direct_error(
            stream,
            "bad_message",
            "device_name is required",
            None,
            false,
        );
        return Ok(());
    };
    let Some(code) = string_field(message, "code") else {
        send_direct_error(stream, "bad_message", "code is required", None, false);
        return Ok(());
    };
    if !valid_device_id(device_id) || code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        send_direct_error(
            stream,
            "bad_message",
            "Invalid pairing request",
            None,
            false,
        );
        return Ok(());
    }
    let device_name = protocol::sanitize_text(name, 80);
    if device_name.is_empty() {
        send_direct_error(stream, "bad_message", "Invalid device name", None, false);
        return Ok(());
    }

    match hub.try_pair(code, device_id, &device_name) {
        Ok(token) => {
            let response = json!({
                "v": protocol::PROTO_VERSION,
                "t": "pair_ok",
                "pc_id": hub.pc_id(),
                "pc_name": hub.pc_name(),
                "device_id": device_id,
                "token": token,
                "proto": protocol::PROTO_VERSION
            });
            protocol::write_json_frame(stream, &response)?;
            crate::logging::info("phone paired successfully");
            window::wake_ui();
        }
        Err(error) => {
            let (retryable, text) = match &error {
                PairError::Closed => (false, "Pairing window is closed"),
                PairError::InvalidCode => (true, "Pairing code is invalid"),
                PairError::RateLimited => (false, "Too many pairing attempts"),
                PairError::Storage => (false, "Could not save pairing state"),
            };
            send_direct_error(stream, error.code(), text, None, retryable);
            if !matches!(error, PairError::InvalidCode) {
                crate::logging::error(&format!("pairing failed: {error}"));
            }
        }
    }
    Ok(())
}

fn run_authenticated(mut stream: TcpStream, hub: &Arc<Hub>, auth: AuthSuccess) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(80)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let writer_stream = stream.try_clone()?;
    let (tx, rx) = bounded::<Value>(64);
    let writer = thread::Builder::new()
        .name("lanlink-phone-writer".to_string())
        .spawn(move || {
            let mut writer_stream = writer_stream;
            while let Ok(message) = rx.recv() {
                if protocol::write_json_frame(&mut writer_stream, &message).is_err() {
                    break;
                }
            }
            let _ = writer_stream.shutdown(Shutdown::Both);
        })
        .map_err(io::Error::other)?;

    let conn_id = protocol::random_id();
    let phone_ip = stream.peer_addr().map_err(io::Error::other)?.ip();
    let shutdown_socket = stream.try_clone()?;
    hub.attach_phone(PhoneConn::new(
        conn_id.clone(),
        auth.device_name.clone(),
        tx.clone(),
        shutdown_socket,
    ));
    hub.start_outgoing_files();

    let last_rx = Arc::new(Mutex::new(Instant::now()));
    let (stop_tx, stop_rx) = bounded::<()>(1);
    let heartbeat_tx = tx.clone();
    let heartbeat_last_rx = Arc::clone(&last_rx);
    let heartbeat_hub = Arc::clone(hub);
    let heartbeat_socket = stream.try_clone()?;
    let heartbeat = thread::Builder::new()
        .name("lanlink-phone-heartbeat".to_string())
        .spawn(move || loop {
            select! {
                recv(stop_rx) -> _ => break,
                recv(after(Duration::from_millis(HEARTBEAT_MS))) -> _ => {
                    let idle = heartbeat_last_rx
                        .lock()
                        .map(|instant| instant.elapsed())
                        .unwrap_or_default();
                    if idle >= DEAD_AFTER {
                        let _ = heartbeat_socket.shutdown(Shutdown::Both);
                        break;
                    }
                    let ping = json!({
                        "v": protocol::PROTO_VERSION,
                        "t": "ping",
                        "id": protocol::random_id()
                    });
                    if heartbeat_tx.try_send(ping).is_err() {
                        let _ = heartbeat_socket.shutdown(Shutdown::Both);
                        break;
                    }
                    let _ = heartbeat_hub.refresh_battery_companion(false);
                }
            }
        })
        .map_err(io::Error::other)?;

    loop {
        match protocol::read_json_frame(&mut stream) {
            Ok(Some(message)) => {
                if let Ok(mut last) = last_rx.lock() {
                    *last = Instant::now();
                }
                if message.get("v").and_then(Value::as_u64) != Some(protocol::PROTO_VERSION as u64)
                {
                    send_error(
                        &tx,
                        "bad_message",
                        "Unsupported protocol version",
                        request_id(&message),
                        false,
                    );
                    break;
                }
                handle_authenticated_message(hub, &tx, &message, phone_ip);
            }
            Ok(None) => break,
            Err(FrameError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                break;
            }
            Err(FrameError::Io(error)) => {
                crate::logging::error(&format!("phone read failed: {error}"));
                break;
            }
            Err(error) => {
                send_error(&tx, "bad_frame", "Invalid protocol frame", None, false);
                crate::logging::error(&format!("phone frame rejected: {error}"));
                break;
            }
        }
    }

    let _ = stop_tx.try_send(());
    let _ = stream.shutdown(Shutdown::Both);
    hub.detach_phone(&conn_id);
    drop(tx);
    let _ = heartbeat.join();
    let _ = writer.join();
    crate::logging::info("phone disconnected");
    Ok(())
}

fn handle_authenticated_message(
    hub: &Arc<Hub>,
    tx: &Sender<Value>,
    message: &Value,
    phone_ip: std::net::IpAddr,
) {
    let message_type = message.get("t").and_then(Value::as_str).unwrap_or_default();
    match message_type {
        "ping" => {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            let _ = tx.try_send(json!({
                "v": protocol::PROTO_VERSION,
                "t": "pong",
                "id": id
            }));
        }
        "pong" => {}
        "task_ack" => {
            if let Some(task_id) = string_field(message, "task_id") {
                let accepted = message
                    .get("accepted")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                hub.ack_task(task_id);
                crate::logging::info(if accepted {
                    "phone acknowledged task"
                } else {
                    "phone rejected task"
                });
            }
        }
        "battery_status" => {
            let Some((level, charging)) = battery_status(message) else {
                send_error(
                    tx,
                    "bad_message",
                    "Battery level must be 0..100 and charging must be a boolean",
                    request_id(message),
                    false,
                );
                return;
            };
            hub.set_battery(level, charging);
            crate::logging::info(&format!(
                "phone battery {level}%{}",
                if charging { " (charging)" } else { "" }
            ));
        }
        "list_monitors" => {
            let monitors = hub.monitors();
            let selected = hub.selected_monitor_id();
            let _ = tx.try_send(json!({
                "v": protocol::PROTO_VERSION,
                "t": "monitors_list",
                "request_id": request_id(message),
                "selected_monitor_id": selected,
                "monitors": monitors
            }));
        }
        "handoff_to_pc" => {
            let request_id = request_id(message);
            let Some(url) = string_field(message, "url") else {
                send_error(tx, "url_invalid", "URL is required", request_id, false);
                return;
            };
            if handoff::normalize_url(url, None).is_err() {
                send_error(tx, "url_invalid", "URL is not allowed", request_id, false);
                return;
            }
            match handoff::open_url(url) {
                Ok(()) => {
                    let _ = tx.try_send(json!({
                        "v": protocol::PROTO_VERSION,
                        "t": "handoff_result",
                        "request_id": request_id,
                        "ok": true
                    }));
                    crate::logging::info("phone handoff opened on PC");
                }
                Err(error) => {
                    crate::logging::error(&format!("ShellExecuteW handoff failed: {error}"));
                    send_error(tx, "open_failed", "Could not open URL", request_id, true);
                }
            }
        }
        "request_stream" => {
            let request_id = request_id(message);
            let Some(monitor_id) = string_field(message, "monitor_id") else {
                send_error(
                    tx,
                    "bad_message",
                    "monitor_id is required",
                    request_id,
                    false,
                );
                return;
            };
            let Some(udp_port) = udp_port_field(message) else {
                send_error(tx, "bad_message", "udp_port is invalid", request_id, false);
                return;
            };
            match hub.request_stream(monitor_id, phone_ip, udp_port, tx.clone()) {
                Ok(stream_id) => crate::logging::info(&format!(
                    "phone started stream {stream_id} on {monitor_id}"
                )),
                Err(error) => stream_error(tx, error, request_id),
            }
        }
        "switch_monitor" => {
            let request_id = request_id(message);
            let Some(monitor_id) = string_field(message, "monitor_id") else {
                send_error(
                    tx,
                    "bad_message",
                    "monitor_id is required",
                    request_id,
                    false,
                );
                return;
            };
            match hub.switch_monitor(monitor_id, phone_ip, tx.clone()) {
                Ok(_) => {}
                Err(error) => stream_error(tx, error, request_id),
            }
        }
        "stream_ready" => {
            let request_id = request_id(message);
            let task_id = string_field(message, "task_id");
            let Some(udp_port) = udp_port_field(message) else {
                send_error(tx, "bad_message", "udp_port is invalid", request_id, false);
                return;
            };
            match hub.stream_ready(task_id, phone_ip, udp_port, tx.clone()) {
                Ok(_) => {}
                Err(error) => stream_error(tx, error, request_id),
            }
        }
        "decoder_ready" => {
            let Some(stream_id) = u32_field(message, "stream_id") else {
                send_error(
                    tx,
                    "bad_message",
                    "stream_id is required",
                    request_id(message),
                    false,
                );
                return;
            };
            if hub.decoder_ready(stream_id).is_err() {
                send_error(
                    tx,
                    "stream_not_active",
                    "No active stream with this id",
                    request_id(message),
                    false,
                );
            }
        }
        "control_mode" => {
            let Some(enabled) = message.get("enabled").and_then(Value::as_bool) else {
                send_error(
                    tx,
                    "bad_message",
                    "enabled must be a boolean",
                    request_id(message),
                    false,
                );
                return;
            };
            if !hub.set_control_mode(enabled) {
                send_error(
                    tx,
                    "stream_not_active",
                    "No active stream",
                    request_id(message),
                    false,
                );
            } else {
                crate::logging::info(&format!(
                    "phone {} control mode",
                    if enabled { "enabled" } else { "disabled" }
                ));
            }
        }
        "stream_stop" => {
            let reason = message
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default();
            crate::logging::info(&format!("phone stopped viewer: {reason}"));
            if hub.phone_viewer_closed() {
                crate::logging::info("stream stopped because the viewer closed");
            }
        }
        "pli" => {
            if let Some(stream_id) = u32_field(message, "stream_id") {
                if hub.request_keyframe(stream_id).is_ok() {
                    crate::logging::info(&format!(
                        "phone requested keyframe for stream {stream_id}"
                    ));
                }
            }
        }
        "video_started" => {
            if let Some(stream_id) = u32_field(message, "stream_id") {
                hub.video_started(stream_id);
                crate::logging::info(&format!(
                    "phone displayed the first frame of stream {stream_id}"
                ));
            }
        }
        "clipboard_text" => {
            let request_id = request_id(message);
            let Some(text) = string_field(message, "text") else {
                send_error(
                    tx,
                    "bad_message",
                    "Clipboard text is required",
                    request_id,
                    false,
                );
                return;
            };
            if text.is_empty() {
                send_error(
                    tx,
                    "bad_message",
                    "Clipboard text is empty",
                    request_id,
                    false,
                );
                return;
            }
            if text.len() > protocol::MAX_CLIPBOARD_BYTES {
                send_error(
                    tx,
                    "payload_too_large",
                    "Clipboard text exceeds 64 KiB",
                    request_id,
                    false,
                );
                return;
            }
            let ok = match crate::win32::set_clipboard_text(text) {
                Ok(()) => {
                    crate::logging::info(&format!(
                        "phone clipboard copied to PC ({} bytes)",
                        text.len()
                    ));
                    true
                }
                Err(error) => {
                    crate::logging::error(&format!("clipboard write failed: {error}"));
                    false
                }
            };
            let _ = tx.try_send(json!({
                "v": protocol::PROTO_VERSION,
                "t": "clipboard_result",
                "request_id": request_id,
                "ok": ok
            }));
        }
        "file_offer" => {
            let request_id = request_id(message);
            let direction = message
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("to_pc");
            if direction != "to_pc" {
                send_error(
                    tx,
                    "bad_message",
                    "Only to_pc file offers are accepted",
                    request_id,
                    false,
                );
                return;
            }
            let meta = match crate::file_transfer::FileMeta::from_control(message) {
                Ok(meta) => meta,
                Err(error) => {
                    send_error(tx, "bad_message", &error, request_id, false);
                    return;
                }
            };
            crate::logging::info(&format!(
                "phone offers file: {} ({})",
                meta.name,
                crate::file_transfer::format_size(meta.size)
            ));
            if let Err(error) =
                hub.start_upload_from_phone(meta, request_id.map(ToString::to_string), tx)
            {
                crate::logging::error(&format!("file upload setup failed: {error}"));
            }
        }
        "file_result" => {
            let transfer_id = message
                .get("transfer_id")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let ok = message.get("ok").and_then(Value::as_bool).unwrap_or(false);
            crate::logging::info(&format!(
                "phone reported file transfer {transfer_id}: {}",
                if ok { "ok" } else { "failed" }
            ));
        }
        "input" => {
            if matches!(
                message.get("kind").and_then(Value::as_str),
                Some("button" | "wheel")
            ) {
                crate::logging::info(&format!("input command: {message}"));
            }
            if let Err(error) = hub.apply_input(message) {
                crate::logging::info(&format!("input ignored: {error}"));
            }
        }
        "error" => {
            if let Some(code) = message.get("code").and_then(Value::as_str) {
                crate::logging::error(&format!("phone reported error: {code}"));
            }
        }
        _ => {
            send_error(
                tx,
                "bad_message",
                "Unknown message type",
                request_id(message),
                false,
            );
        }
    }
}

fn send_error(
    tx: &Sender<Value>,
    code: &str,
    message: &str,
    request_id: Option<&str>,
    retryable: bool,
) {
    let _ = tx.try_send(protocol::error_message(
        code, message, request_id, retryable,
    ));
}

fn stream_error(tx: &Sender<Value>, error: crate::stream::StartError, request_id: Option<&str>) {
    use crate::stream::StartError;
    let (code, message) = match error {
        StartError::Busy => ("stream_busy", "Another stream is already active"),
        StartError::NotActive => ("stream_not_active", "No active stream"),
        StartError::UnknownMonitor => ("unknown_monitor", "Monitor is not available"),
        StartError::InvalidTask => ("bad_message", "stream_ready task_id does not match"),
        StartError::InvalidPort => ("bad_message", "udp_port is invalid"),
    };
    send_error(tx, code, message, request_id, false);
}

fn udp_port_field(value: &Value) -> Option<u16> {
    value
        .get("udp_port")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
}

fn u32_field(value: &Value, name: &str) -> Option<u32> {
    value
        .get(name)
        .and_then(Value::as_u64)
        .and_then(|number| u32::try_from(number).ok())
}

fn send_direct_error(
    stream: &mut TcpStream,
    code: &str,
    message: &str,
    request_id: Option<&str>,
    retryable: bool,
) {
    let value = protocol::error_message(code, message, request_id, retryable);
    let _ = protocol::write_json_frame(stream, &value);
}

fn battery_status(value: &Value) -> Option<(u8, bool)> {
    let level = value.get("level")?.as_u64()?;
    let charging = value.get("charging")?.as_bool()?;
    if level > 100 {
        return None;
    }
    Some((level as u8, charging))
}

fn request_id(value: &Value) -> Option<&str> {
    value
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn string_field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

fn valid_device_id(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::PendingTask;
    use std::fs;

    fn read_message(stream: &mut TcpStream) -> Value {
        match protocol::read_json_frame(stream) {
            Ok(Some(value)) => value,
            Ok(None) => panic!("connection closed while waiting for a message"),
            Err(error) => panic!("frame read failed: {error}"),
        }
    }

    fn connect(port: u16) -> TcpStream {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to test server");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
    }

    #[test]
    fn pairing_auth_and_task_delivery() {
        let dir = std::env::temp_dir().join(format!("lanlink-test-{}", protocol::random_id()));
        let config = Config {
            version: 1,
            pc_id: "test-pc".to_string(),
            pc_name: "Test PC".to_string(),
            paired: None,
            extension_token: protocol::random_token(),
            extension_id: None,
            selected_monitor_id: None,
            export_battery_companion: false,
        };
        let hub = Arc::new(Hub::new(config, dir.clone()));
        let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        spawn_on(Arc::clone(&hub), port).unwrap();

        let code = hub.open_pairing();
        let device_id = protocol::b64_encode(&protocol::random_bytes(16));

        let mut stream = connect(port);
        let hello = read_message(&mut stream);
        assert_eq!(hello["t"], "hello");
        assert!(hello["pairing_open"].as_bool().unwrap());
        protocol::write_json_frame(
            &mut stream,
            &json!({
                "v": 1,
                "t": "pair_request",
                "code": code,
                "device_id": device_id,
                "device_name": "Test Phone"
            }),
        )
        .unwrap();
        let paired = read_message(&mut stream);
        assert_eq!(paired["t"], "pair_ok");
        let token = paired["token"].as_str().unwrap().to_string();
        drop(stream);

        let token_bytes = protocol::b64_decode(&token).unwrap();
        let mut stream = connect(port);
        let hello = read_message(&mut stream);
        let server_nonce = hello["server_nonce"].as_str().unwrap().to_string();
        let client_nonce = protocol::b64_encode(&protocol::random_bytes(32));
        let client_message =
            format!("lanlink.auth.client.v1|test-pc|{server_nonce}|{client_nonce}|{device_id}");
        let proof = protocol::b64_encode(&protocol::hmac_sha256(&token_bytes, &client_message));
        protocol::write_json_frame(
            &mut stream,
            &json!({
                "v": 1,
                "t": "auth",
                "device_id": device_id,
                "client_nonce": client_nonce,
                "proof": proof,
                "app_version": "test"
            }),
        )
        .unwrap();
        let auth_ok = read_message(&mut stream);
        assert_eq!(auth_ok["t"], "auth_ok");
        let session_id = auth_ok["session_id"].as_str().unwrap();
        let server_message =
            format!("lanlink.auth.server.v1|test-pc|{server_nonce}|{client_nonce}|{session_id}");
        assert!(protocol::verify_hmac(
            &token_bytes,
            &server_message,
            auth_ok["server_proof"].as_str().unwrap()
        ));
        for _ in 0..50 {
            if hub.snapshot().phone_online.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(hub.snapshot().phone_online.is_some());

        protocol::write_json_frame(
            &mut stream,
            &json!({"v": 1, "t": "battery_status", "level": 54, "charging": true}),
        )
        .unwrap();
        for _ in 0..50 {
            if hub.snapshot().battery.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let battery = hub.snapshot().battery.expect("battery state");
        assert_eq!(battery.level, 54);
        assert!(battery.charging);
        assert!(battery.online);

        protocol::write_json_frame(
            &mut stream,
            &json!({"v": 1, "t": "list_monitors", "request_id": "m1"}),
        )
        .unwrap();
        let monitors = read_message(&mut stream);
        assert_eq!(monitors["t"], "monitors_list");
        assert_eq!(monitors["request_id"], "m1");

        let task = PendingTask::new(
            "handoff",
            json!({"url": "https://example.com", "open_url": "https://example.com"}),
        );
        let task_id = task.task_id.clone();
        assert_eq!(
            hub.queue_task(task).unwrap(),
            crate::model::Delivery::Delivered
        );
        let delivered = read_message(&mut stream);
        assert_eq!(delivered["t"], "task");
        assert_eq!(delivered["task_id"], task_id);
        protocol::write_json_frame(
            &mut stream,
            &json!({"v": 1, "t": "task_ack", "task_id": task_id, "accepted": true}),
        )
        .unwrap();
        for _ in 0..50 {
            if hub.snapshot().pending_kind.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(hub.snapshot().pending_kind.is_none());

        drop(stream);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn validates_battery_status_fields() {
        assert_eq!(
            battery_status(&json!({"level": 0, "charging": false})),
            Some((0, false))
        );
        assert_eq!(
            battery_status(&json!({"level": 100, "charging": true})),
            Some((100, true))
        );
        assert_eq!(
            battery_status(&json!({"level": 101, "charging": true})),
            None
        );
        assert_eq!(
            battery_status(&json!({"level": -1, "charging": true})),
            None
        );
        assert_eq!(battery_status(&json!({"level": 50})), None);
        assert_eq!(
            battery_status(&json!({"level": "50", "charging": true})),
            None
        );
    }
}
