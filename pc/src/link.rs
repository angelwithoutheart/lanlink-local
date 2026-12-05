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
                        if let Err(error) = handle_connection(stream, &hub) {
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

fn handle_connection(mut stream: TcpStream, hub: &Hub) -> io::Result<()> {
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
        "caps": ["handoff", "monitors"]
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
            handle_pair_request(&mut stream, hub, &message, &server_nonce)?;
            Ok(())
        }
        "auth" => {
            let auth = match authenticate(hub, &message, &server_nonce) {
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
            run_authenticated(stream, hub, auth)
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

fn run_authenticated(mut stream: TcpStream, hub: &Hub, auth: AuthSuccess) -> io::Result<()> {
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
    let shutdown_socket = stream.try_clone()?;
    hub.attach_phone(PhoneConn::new(
        conn_id.clone(),
        auth.device_name.clone(),
        tx.clone(),
        shutdown_socket,
    ));

    let last_rx = Arc::new(Mutex::new(Instant::now()));
    let (stop_tx, stop_rx) = bounded::<()>(1);
    let heartbeat_tx = tx.clone();
    let heartbeat_last_rx = Arc::clone(&last_rx);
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
                handle_authenticated_message(hub, &tx, &message);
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

fn handle_authenticated_message(hub: &Hub, tx: &Sender<Value>, message: &Value) {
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
            send_error(
                tx,
                "internal_error",
                "Video pipeline is not available in this build",
                request_id(message),
                false,
            );
        }
        "switch_monitor" => {
            send_error(
                tx,
                "stream_not_active",
                "No active stream",
                request_id(message),
                false,
            );
        }
        "stream_ready" | "decoder_ready" | "control_mode" => {
            send_error(
                tx,
                "stream_not_active",
                "No active stream",
                request_id(message),
                false,
            );
        }
        "stream_stop" => {
            let reason = message
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !reason.is_empty() {
                crate::logging::info(&format!("phone stopped viewer: {reason}"));
            }
        }
        "pli" | "video_started" | "input" => {}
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
}
