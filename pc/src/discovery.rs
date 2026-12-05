use crate::hub::Hub;
use crate::netif;
use crate::protocol;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const DISCOVERY_PORT: u16 = 47820;
const DISCOVERY_BIND: &str = "0.0.0.0:47820";

pub fn spawn(hub: Arc<Hub>) -> io::Result<()> {
    let socket = UdpSocket::bind(DISCOVERY_BIND)?;
    socket.set_broadcast(true)?;
    let announce_socket = socket.try_clone()?;
    let announce_hub = Arc::clone(&hub);
    thread::Builder::new()
        .name("lanlink-discovery-announce".to_string())
        .spawn(move || startup_announce(&announce_socket, &announce_hub))
        .map_err(io::Error::other)?;
    thread::Builder::new()
        .name("lanlink-discovery".to_string())
        .spawn(move || receive_loop(socket, hub))
        .map_err(io::Error::other)?;
    crate::logging::info("UDP discovery listening on 47820");
    Ok(())
}

fn receive_loop(socket: UdpSocket, hub: Arc<Hub>) {
    let mut buffer = [0u8; 2048];
    let mut rates = HashMap::<IpAddr, Instant>::new();
    loop {
        let (read, sender) = match socket.recv_from(&mut buffer) {
            Ok(value) => value,
            Err(error) => {
                crate::logging::error(&format!("discovery receive failed: {error}"));
                continue;
            }
        };
        if read > 1024 {
            continue;
        }
        let now = Instant::now();
        if rates.len() > 256 {
            rates.retain(|_, last| now.duration_since(*last) < Duration::from_secs(60));
        }
        if let Some(last) = rates.get(&sender.ip()) {
            if now.duration_since(*last) < Duration::from_millis(250) {
                continue;
            }
        }
        rates.insert(sender.ip(), now);

        let Ok(message) = serde_json::from_slice::<Value>(&buffer[..read]) else {
            continue;
        };
        if message.get("t").and_then(Value::as_str) != Some("discover") {
            continue;
        }
        if message.get("v").and_then(Value::as_u64) != Some(protocol::PROTO_VERSION as u64) {
            continue;
        }
        let Some(nonce) = message.get("nonce").and_then(Value::as_str) else {
            continue;
        };
        if nonce.is_empty() || nonce.len() > 64 {
            continue;
        }

        let response = announce_value(&hub, nonce);
        if let Ok(bytes) = serde_json::to_vec(&response) {
            let _ = socket.send_to(&bytes, sender);
        }
    }
}

fn startup_announce(socket: &UdpSocket, hub: &Hub) {
    let nonce = protocol::b64_encode(&protocol::random_bytes(16));
    let response = announce_value(hub, &nonce);
    let Ok(bytes) = serde_json::to_vec(&response) else {
        return;
    };
    let interfaces = netif::lan_interfaces();
    for round in 0..3 {
        let mut sent = false;
        for interface in &interfaces {
            let target = SocketAddr::from((interface.broadcast, DISCOVERY_PORT));
            sent |= socket.send_to(&bytes, target).is_ok();
        }
        if !sent || interfaces.is_empty() {
            let _ = socket.send_to(
                &bytes,
                SocketAddr::from(([255, 255, 255, 255], DISCOVERY_PORT)),
            );
        }
        if round < 2 {
            thread::sleep(Duration::from_millis(250));
        }
    }
    crate::logging::info(&format!(
        "discovery startup announce on {} LAN interface(s)",
        interfaces.len()
    ));
}

fn announce_value(hub: &Hub, nonce: &str) -> Value {
    json!({
        "v": protocol::PROTO_VERSION,
        "t": "announce",
        "pc_id": hub.pc_id(),
        "name": hub.pc_name(),
        "pc_name": hub.pc_name(),
        "nonce": nonce,
        "link_port": crate::link::TCP_PORT,
        "pairing_open": hub.pairing_is_open(),
        "proto": protocol::PROTO_VERSION,
        "caps": ["handoff", "monitors"]
    })
}
