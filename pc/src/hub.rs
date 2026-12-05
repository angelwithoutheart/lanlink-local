use crate::browser_ext;
use crate::config::{self, Config, PairedPhone};
use crate::model::{Delivery, MonitorInfo, PendingTask, UiSnapshot};
use crate::protocol::{self, b64_decode, random_id, random_token};
use crate::stream::{Phase, StreamController, StreamId};
use crate::window;
use crossbeam_channel::Sender;
use serde_json::Value;
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use thiserror::Error;

const PAIRING_TTL: Duration = Duration::from_secs(90);
const MAX_PAIR_ATTEMPTS: u8 = 5;

pub struct PhoneConn {
    pub conn_id: String,
    pub device_name: String,
    sender: Sender<Value>,
    shutdown: TcpStream,
}

impl PhoneConn {
    pub fn new(
        conn_id: String,
        device_name: String,
        sender: Sender<Value>,
        shutdown: TcpStream,
    ) -> Self {
        Self {
            conn_id,
            device_name,
            sender,
            shutdown,
        }
    }

    fn send(&self, value: Value) -> bool {
        self.sender.try_send(value).is_ok()
    }

    fn close(&self) {
        let _ = self.shutdown.shutdown(Shutdown::Both);
    }
}

struct PairingState {
    open: bool,
    code: String,
    expires_at: Instant,
    attempts: u8,
}

impl Default for PairingState {
    fn default() -> Self {
        Self {
            open: false,
            code: String::new(),
            expires_at: Instant::now(),
            attempts: 0,
        }
    }
}

struct Core {
    pairing: PairingState,
    phone: Option<PhoneConn>,
    pending: Option<PendingTask>,
    monitors: Vec<MonitorInfo>,
    stream: StreamController,
}

pub struct Hub {
    config: Mutex<Config>,
    core: Mutex<Core>,
    dir: PathBuf,
}

#[derive(Debug, Error)]
pub enum PairError {
    #[error("pairing window is closed")]
    Closed,
    #[error("pairing code is invalid")]
    InvalidCode,
    #[error("too many pairing attempts")]
    RateLimited,
    #[error("could not save pairing state")]
    Storage,
}

impl PairError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Closed => "pairing_closed",
            Self::InvalidCode => "pairing_invalid_code",
            Self::RateLimited => "pairing_rate_limited",
            Self::Storage => "internal_error",
        }
    }
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("unauthorized")]
    Unauthorized,
}

#[derive(Debug)]
pub struct AuthSuccess {
    pub session_id: String,
    pub server_proof: String,
    pub pc_id: String,
    pub pc_name: String,
    pub device_name: String,
}

#[derive(Debug, Error)]
pub enum QueueError {
    #[error("no paired phone")]
    NotPaired,
}

#[derive(Debug, Error)]
pub enum ExtensionError {
    #[error("invalid extension id")]
    InvalidId,
    #[error("could not save extension state")]
    Storage,
}

impl Hub {
    pub fn new(config: Config, dir: PathBuf) -> Self {
        Self {
            config: Mutex::new(config),
            core: Mutex::new(Core {
                pairing: PairingState::default(),
                phone: None,
                pending: None,
                monitors: Vec::new(),
                stream: StreamController::new(),
            }),
            dir,
        }
    }

    pub fn pc_id(&self) -> String {
        self.config
            .lock()
            .map(|c| c.pc_id.clone())
            .unwrap_or_default()
    }

    pub fn pc_name(&self) -> String {
        self.config
            .lock()
            .map(|c| c.pc_name.clone())
            .unwrap_or_else(|_| "Windows PC".to_string())
    }

    pub fn is_paired(&self) -> bool {
        self.config
            .lock()
            .map(|c| c.paired.is_some())
            .unwrap_or(false)
    }

    pub fn open_pairing(&self) -> String {
        let code = protocol::pairing_code();
        if let Ok(mut core) = self.core.lock() {
            core.pairing = PairingState {
                open: true,
                code: code.clone(),
                expires_at: Instant::now() + PAIRING_TTL,
                attempts: 0,
            };
        }
        window::wake_ui();
        code
    }

    pub fn cancel_pairing(&self) {
        let changed = self
            .core
            .lock()
            .map(|mut core| {
                let changed = core.pairing.open;
                core.pairing.open = false;
                core.pairing.code.clear();
                changed
            })
            .unwrap_or(false);
        if changed {
            window::wake_ui();
        }
    }

    pub fn expire_pairing(&self) -> bool {
        let changed = self
            .core
            .lock()
            .map(|mut core| {
                if core.pairing.open && Instant::now() >= core.pairing.expires_at {
                    core.pairing.open = false;
                    core.pairing.code.clear();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if changed {
            window::wake_ui();
        }
        changed
    }

    pub fn pairing_is_open(&self) -> bool {
        self.core
            .lock()
            .map(|core| core.pairing.open && Instant::now() < core.pairing.expires_at)
            .unwrap_or(false)
    }

    pub fn try_pair(
        &self,
        code: &str,
        device_id: &str,
        device_name: &str,
    ) -> Result<String, PairError> {
        let mut core = self.core.lock().map_err(|_| PairError::Storage)?;
        if !core.pairing.open || Instant::now() >= core.pairing.expires_at {
            core.pairing.open = false;
            core.pairing.code.clear();
            return Err(PairError::Closed);
        }
        if core.pairing.code != code {
            core.pairing.attempts = core.pairing.attempts.saturating_add(1);
            if core.pairing.attempts >= MAX_PAIR_ATTEMPTS {
                core.pairing.open = false;
                core.pairing.code.clear();
                return Err(PairError::RateLimited);
            }
            return Err(PairError::InvalidCode);
        }

        core.pairing.open = false;
        core.pairing.code.clear();
        drop(core);

        let token = random_token();
        let paired = PairedPhone {
            device_id: device_id.to_string(),
            device_name: device_name.to_string(),
            token,
        };

        let mut config = self.config.lock().map_err(|_| PairError::Storage)?;
        let mut candidate = config.clone();
        candidate.paired = Some(paired.clone());
        if config::save(&self.dir, &candidate).is_err() {
            return Err(PairError::Storage);
        }
        *config = candidate;
        drop(config);
        window::wake_ui();
        Ok(paired.token)
    }

    pub fn authenticate(
        &self,
        device_id: &str,
        client_nonce: &str,
        proof: &str,
        server_nonce: &str,
    ) -> Result<AuthSuccess, AuthError> {
        let config = self
            .config
            .lock()
            .map_err(|_| AuthError::Unauthorized)?
            .clone();
        let paired = config.paired.as_ref().ok_or(AuthError::Unauthorized)?;
        if paired.device_id != device_id {
            return Err(AuthError::Unauthorized);
        }
        let token = b64_decode(&paired.token).ok_or(AuthError::Unauthorized)?;
        let message = format!(
            "lanlink.auth.client.v1|{}|{}|{}|{}",
            config.pc_id, server_nonce, client_nonce, device_id
        );
        if !protocol::verify_hmac(&token, &message, proof) {
            return Err(AuthError::Unauthorized);
        }

        let session_id = random_id();
        let server_message = format!(
            "lanlink.auth.server.v1|{}|{}|{}|{}",
            config.pc_id, server_nonce, client_nonce, session_id
        );
        let server_proof = protocol::b64_encode(&protocol::hmac_sha256(&token, &server_message));
        Ok(AuthSuccess {
            session_id,
            server_proof,
            pc_id: config.pc_id,
            pc_name: config.pc_name,
            device_name: paired.device_name.clone(),
        })
    }

    pub fn attach_phone(&self, phone: PhoneConn) {
        let mut core = match self.core.lock() {
            Ok(core) => core,
            Err(_) => return,
        };
        if let Some(previous) = core.phone.take() {
            previous.close();
        }
        let conn_id = phone.conn_id.clone();
        core.phone = Some(phone);
        let pending = core
            .pending
            .as_ref()
            .filter(|task| !task.expired())
            .map(|task| task.to_message());
        if let Some(message) = pending {
            let sent = core.phone.as_ref().is_some_and(|p| p.send(message));
            if !sent {
                if let Some(phone) = core.phone.take() {
                    phone.close();
                }
                let _ = conn_id;
            }
        }
        drop(core);
        window::wake_ui();
    }

    pub fn detach_phone(&self, conn_id: &str) {
        let changed = self
            .core
            .lock()
            .map(|mut core| {
                let matches = core
                    .phone
                    .as_ref()
                    .is_some_and(|phone| phone.conn_id == conn_id);
                if matches {
                    core.phone.take();
                    core.stream.reset();
                }
                matches
            })
            .unwrap_or(false);
        if changed {
            window::wake_ui();
        }
    }

    pub fn queue_task(&self, task: PendingTask) -> Result<Delivery, QueueError> {
        if !self.is_paired() {
            return Err(QueueError::NotPaired);
        }
        let mut core = self.core.lock().map_err(|_| QueueError::NotPaired)?;
        core.pending = Some(task.clone());
        let message = task.to_message();
        let mut delivered = false;
        if let Some(phone) = core.phone.as_ref() {
            delivered = phone.send(message);
        }
        if !delivered && core.phone.is_some() {
            if let Some(phone) = core.phone.take() {
                phone.close();
            }
        }
        drop(core);
        window::wake_ui();
        Ok(if delivered {
            Delivery::Delivered
        } else {
            Delivery::Queued
        })
    }

    pub fn ack_task(&self, task_id: &str) {
        let changed = self
            .core
            .lock()
            .map(|mut core| {
                let matches = core
                    .pending
                    .as_ref()
                    .is_some_and(|task| task.task_id == task_id);
                if matches {
                    core.pending.take();
                }
                matches
            })
            .unwrap_or(false);
        if changed {
            window::wake_ui();
        }
    }

    pub fn forget_phone(&self) {
        {
            if let Ok(mut core) = self.core.lock() {
                if let Some(phone) = core.phone.take() {
                    phone.close();
                }
                core.pending = None;
                core.stream.reset();
                core.pairing.open = false;
                core.pairing.code.clear();
            }
        }
        let _ = self.config.lock().map(|mut config| {
            config.paired = None;
            let _ = config::save(&self.dir, &config);
        });
        window::wake_ui();
    }

    pub fn register_extension(&self, extension_id: &str) -> Result<String, ExtensionError> {
        if !browser_ext::allowed_extension_id(extension_id) {
            return Err(ExtensionError::InvalidId);
        }
        let mut config = self.config.lock().map_err(|_| ExtensionError::Storage)?;
        let mut candidate = config.clone();
        candidate.extension_id = Some(extension_id.to_string());
        if config::save(&self.dir, &candidate).is_err() {
            return Err(ExtensionError::Storage);
        }
        let token = candidate.extension_token.clone();
        *config = candidate;
        Ok(token)
    }

    pub fn extension_token_matches(&self, token: &str) -> bool {
        self.config
            .lock()
            .map(|config| constant_time_eq(config.extension_token.as_bytes(), token.as_bytes()))
            .unwrap_or(false)
    }

    pub fn set_monitors(&self, monitors: Vec<MonitorInfo>) {
        let previous = self
            .config
            .lock()
            .map(|config| config.selected_monitor_id.clone())
            .unwrap_or(None);
        let selected = choose_monitor(&monitors, previous.as_deref());
        if let Ok(mut core) = self.core.lock() {
            if core.stream.phase() != Phase::Idle && selected.as_deref() != previous.as_deref() {
                if let Some(stream_id) = core.stream.monitor_lost() {
                    crate::logging::error(&format!(
                        "monitor lost during stream {stream_id}; capture stub stopped"
                    ));
                }
            }
            core.monitors = monitors;
        }
        if previous != selected {
            let mut saved = false;
            if let Ok(mut config) = self.config.lock() {
                config.selected_monitor_id = selected;
                saved = config::save(&self.dir, &config).is_ok();
            }
            if !saved {
                crate::logging::error("could not persist selected monitor");
            }
        }
        window::wake_ui();
    }

    pub fn monitors(&self) -> Vec<MonitorInfo> {
        self.core
            .lock()
            .map(|core| core.monitors.clone())
            .unwrap_or_default()
    }

    pub fn selected_monitor_id(&self) -> Option<String> {
        self.config
            .lock()
            .ok()
            .and_then(|config| config.selected_monitor_id.clone())
    }

    pub fn select_monitor(&self, monitor_id: &str) -> bool {
        let exists = self
            .core
            .lock()
            .map(|core| core.monitors.iter().any(|monitor| monitor.id == monitor_id))
            .unwrap_or(false);
        if !exists {
            return false;
        }
        if let Ok(mut config) = self.config.lock() {
            config.selected_monitor_id = Some(monitor_id.to_string());
            if config::save(&self.dir, &config).is_err() {
                crate::logging::error("could not persist selected monitor");
            }
        }
        window::wake_ui();
        true
    }

    pub fn toggle_stream_stub(&self) -> Phase {
        let mut transition: Option<(&str, StreamId)> = None;
        let phase = if let Ok(mut core) = self.core.lock() {
            if core.stream.phase() == Phase::Idle {
                let stream_id = core.stream.invite();
                transition = Some(("armed", stream_id));
                core.stream.phase()
            } else {
                if let Some(stream_id) = core.stream.reset() {
                    transition = Some(("stopped", stream_id));
                }
                core.stream.phase()
            }
        } else {
            Phase::Idle
        };
        if let Some((action, stream_id)) = transition {
            crate::logging::info(&format!("stream stub {action}: stream_id={stream_id}"));
        }
        window::wake_ui();
        phase
    }

    pub fn snapshot(&self) -> UiSnapshot {
        let config = self.config.lock().map(|config| config.clone()).ok();
        let core = self.core.lock().ok();
        let pairing_code = core.as_ref().and_then(|core| {
            if core.pairing.open && Instant::now() < core.pairing.expires_at {
                Some(core.pairing.code.clone())
            } else {
                None
            }
        });
        let pairing_remaining_secs = core.as_ref().and_then(|core| {
            if core.pairing.open {
                let remaining = core
                    .pairing
                    .expires_at
                    .saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    None
                } else {
                    Some((remaining.as_millis() as u64).div_ceil(1000))
                }
            } else {
                None
            }
        });
        let phone_online = core
            .as_ref()
            .and_then(|core| core.phone.as_ref())
            .map(|phone| phone.device_name.clone());
        let pending_kind = core.as_ref().and_then(|core| {
            core.pending
                .as_ref()
                .filter(|task| !task.expired())
                .map(|task| task.kind.clone())
        });
        UiSnapshot {
            paired_name: config
                .as_ref()
                .and_then(|config| config.paired.as_ref())
                .map(|phone| phone.device_name.clone()),
            phone_online,
            pairing_code,
            pairing_remaining_secs,
            monitors: core
                .as_ref()
                .map(|core| core.monitors.clone())
                .unwrap_or_default(),
            selected_monitor_id: config
                .as_ref()
                .and_then(|config| config.selected_monitor_id.clone()),
            pending_kind,
            stream: core
                .as_ref()
                .map(|core| core.stream.phase())
                .unwrap_or(Phase::Idle),
            stream_id: core.as_ref().and_then(|core| core.stream.stream_id()),
        }
    }
}

fn choose_monitor(monitors: &[MonitorInfo], current: Option<&str>) -> Option<String> {
    if let Some(current) = current {
        if monitors.iter().any(|monitor| monitor.id == current) {
            return Some(current.to_string());
        }
    }
    monitors
        .iter()
        .find(|monitor| monitor.primary)
        .or_else(|| monitors.first())
        .map(|monitor| monitor.id.clone())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: &str, primary: bool) -> MonitorInfo {
        MonitorInfo {
            id: id.to_string(),
            index: 1,
            label: id.to_string(),
            width: 1920,
            height: 1080,
            x: 0,
            y: 0,
            primary,
        }
    }

    #[test]
    fn chooses_valid_selection_or_primary() {
        let monitors = vec![monitor("a", false), monitor("b", true)];
        assert_eq!(choose_monitor(&monitors, Some("a")), Some("a".to_string()));
        assert_eq!(
            choose_monitor(&monitors, Some("missing")),
            Some("b".to_string())
        );
        assert_eq!(choose_monitor(&[], None), None);
    }

    #[test]
    fn validates_known_extension_ids() {
        assert!(browser_ext::allowed_extension_id(
            browser_ext::CHROME_EXTENSION_ID
        ));
        assert!(browser_ext::allowed_extension_id(
            browser_ext::GECKO_EXTENSION_ID
        ));
        assert!(!browser_ext::allowed_extension_id(
            "abcdefghijklmnopabcdefghijklmnop"
        ));
        assert!(!browser_ext::allowed_extension_id("short"));
    }

    #[test]
    fn display_change_stops_stream_when_selected_monitor_disappears() {
        let dir = std::env::temp_dir().join(format!("lanlink-test-{}", random_id()));
        let hub = Hub::new(
            Config {
                version: 1,
                pc_id: "test-pc".to_string(),
                pc_name: "Test PC".to_string(),
                paired: None,
                extension_token: random_token(),
                extension_id: None,
                selected_monitor_id: None,
            },
            dir.clone(),
        );
        hub.set_monitors(vec![monitor("a", true), monitor("b", false)]);
        assert!(hub.select_monitor("b"));
        assert_eq!(hub.toggle_stream_stub(), Phase::AwaitingViewer);
        assert!(hub.snapshot().stream_id.is_some());

        hub.set_monitors(vec![monitor("a", true)]);

        let snapshot = hub.snapshot();
        assert_eq!(snapshot.stream, Phase::Idle);
        assert_eq!(snapshot.stream_id, None);
        assert_eq!(snapshot.selected_monitor_id.as_deref(), Some("a"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
