use crate::battery_companion;
use crate::browser_ext;
use crate::config::{self, Config, PairedPhone};
use crate::file_transfer::{self, FileMeta};
use crate::logging;
use crate::model::{BatteryState, Delivery, MonitorInfo, PendingTask, UiSnapshot};
use crate::protocol::{self, b64_decode, random_id, random_token};
use crate::stream::{Phase, StartError, StreamId, StreamRuntime};
use crate::window;
use crossbeam_channel::Sender;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;

const PAIRING_TTL: Duration = Duration::from_secs(90);
const MAX_PAIR_ATTEMPTS: u8 = 5;
const BATTERY_EXPORT_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LOW_BATTERY_PERCENT: u8 = 15;
const LOW_BATTERY_REARM_PERCENT: u8 = 25;
const FILE_QUEUE_TTL: Duration = Duration::from_secs(120);
const FILE_ACCEPT_TIMEOUT: Duration = Duration::from_secs(120);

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
    pending: VecDeque<PendingTask>,
    inflight_task: Option<String>,
    monitors: Vec<MonitorInfo>,
    battery: Option<BatteryState>,
    battery_exported_at: Option<Instant>,
    low_battery_armed: bool,
    low_battery_pending: bool,
}

struct OutgoingFile {
    path: PathBuf,
    meta: FileMeta,
    expires_at: Instant,
}

struct FileQueue {
    jobs: VecDeque<OutgoingFile>,
    worker_active: bool,
}

pub struct Hub {
    config: Mutex<Config>,
    core: Mutex<Core>,
    stream: StreamRuntime,
    file_queue: Mutex<FileQueue>,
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
                pending: VecDeque::new(),
                inflight_task: None,
                monitors: Vec::new(),
                battery: None,
                battery_exported_at: None,
                low_battery_armed: true,
                low_battery_pending: false,
            }),
            stream: StreamRuntime::new(),
            file_queue: Mutex::new(FileQueue {
                jobs: VecDeque::new(),
                worker_active: false,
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
        core.battery = None;
        core.battery_exported_at = None;
        core.low_battery_armed = true;
        core.low_battery_pending = false;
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
        if let Some(battery) = core.battery.as_mut() {
            battery.online = false;
        }
        core.phone = Some(phone);
        core.inflight_task = None;
        send_pending_front(&mut core);
        drop(core);
        window::wake_ui();
    }

    /// True while an authenticated phone control connection is active.
    pub fn phone_online(&self) -> bool {
        self.core
            .lock()
            .map(|core| core.phone.is_some())
            .unwrap_or(false)
    }

    /// Sends a control message to the currently connected phone.
    pub fn send_to_phone(&self, message: Value) -> bool {
        self.core
            .lock()
            .ok()
            .and_then(|core| core.phone.as_ref().map(|phone| phone.send(message)))
            .unwrap_or(false)
    }

    pub fn detach_phone(&self, conn_id: &str) {
        let (changed, cached_level) = self
            .core
            .lock()
            .map(|mut core| {
                let matches = core
                    .phone
                    .as_ref()
                    .is_some_and(|phone| phone.conn_id == conn_id);
                let mut cached_level = None;
                if matches {
                    core.phone.take();
                    core.inflight_task = None;
                    if let Some(battery) = core.battery.as_mut() {
                        battery.online = false;
                        cached_level = Some(battery.level);
                    }
                }
                (matches, cached_level)
            })
            .unwrap_or((false, None));
        if changed {
            if self.stream.phone_disconnected() {
                logging::info("stream stopped because the phone disconnected");
            }
            if let Some(level) = cached_level {
                logging::info(&format!("phone disconnected; cached battery {level}%"));
            }
            window::wake_ui();
        }
    }

    pub fn set_battery(&self, level: u8, charging: bool) {
        if level > 100 {
            return;
        }
        {
            let Ok(mut core) = self.core.lock() else {
                return;
            };
            let battery = core.battery.get_or_insert(BatteryState {
                level,
                charging,
                online: true,
            });
            battery.level = level;
            battery.charging = charging;
            battery.online = true;
            if level > LOW_BATTERY_REARM_PERCENT {
                core.low_battery_armed = true;
            } else if level <= LOW_BATTERY_PERCENT && !charging && core.low_battery_armed {
                core.low_battery_armed = false;
                core.low_battery_pending = true;
                crate::logging::info(&format!("low phone battery: {level}%"));
            }
        }
        let _ = self.refresh_battery_companion(true);
        window::wake_ui();
    }

    pub fn take_low_battery_notification(&self) -> bool {
        self.core
            .lock()
            .map(|mut core| std::mem::take(&mut core.low_battery_pending))
            .unwrap_or(false)
    }

    /// Rewrites the BatteryHub card on a fresh battery reading, and at most every
    /// five minutes from the active session heartbeat.
    pub fn refresh_battery_companion(&self, force: bool) -> bool {
        let (enabled, paired_name) = match self.config.lock() {
            Ok(config) => (
                config.export_battery_companion,
                config
                    .paired
                    .as_ref()
                    .map(|phone| phone.device_name.clone()),
            ),
            Err(_) => return false,
        };
        if !enabled {
            return false;
        }

        let now = Instant::now();
        let (name, level, charging) = {
            let Ok(core) = self.core.lock() else {
                return false;
            };
            let Some(battery) = core.battery.as_ref().filter(|battery| battery.online) else {
                return false;
            };
            if !force
                && core
                    .battery_exported_at
                    .is_some_and(|at| now.duration_since(at) < BATTERY_EXPORT_INTERVAL)
            {
                return false;
            }
            let Some(name) = core
                .phone
                .as_ref()
                .map(|phone| phone.device_name.clone())
                .or(paired_name)
            else {
                return false;
            };
            (name, battery.level, battery.charging)
        };

        let result = battery_companion::export(&name, level, charging);
        if let Ok(mut core) = self.core.lock() {
            // Back off for five minutes even after a sharing violation; a locked
            // destination must not turn the heartbeat into a log flood.
            core.battery_exported_at = Some(now);
        }
        match result {
            Ok(_) => true,
            Err(error) => {
                crate::logging::error(&format!("battery companion export failed: {error}"));
                false
            }
        }
    }

    pub fn queue_task(&self, task: PendingTask) -> Result<Delivery, QueueError> {
        if !self.is_paired() {
            return Err(QueueError::NotPaired);
        }
        let mut core = self.core.lock().map_err(|_| QueueError::NotPaired)?;
        while core.pending.front().is_some_and(PendingTask::expired) {
            core.pending.pop_front();
        }
        core.pending.push_back(task);
        let delivered = send_pending_front(&mut core);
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
                    .inflight_task
                    .as_deref()
                    .is_some_and(|inflight| inflight == task_id);
                if !matches {
                    return false;
                }
                core.inflight_task = None;
                if core
                    .pending
                    .front()
                    .is_some_and(|task| task.task_id == task_id)
                {
                    core.pending.pop_front();
                } else {
                    core.pending.retain(|task| task.task_id != task_id);
                }
                send_pending_front(&mut core);
                true
            })
            .unwrap_or(false);
        if changed {
            window::wake_ui();
        }
    }

    /// Sends the current clipboard text to the connected phone, or queues a
    /// 120-second `clipboard` task when the phone is offline.
    pub fn send_clipboard_to_phone(self: &Arc<Self>, text: String) -> Result<Delivery, String> {
        if text.is_empty() {
            return Err("clipboard is empty".to_string());
        }
        if text.len() > protocol::MAX_CLIPBOARD_BYTES {
            return Err(format!(
                "clipboard is {} bytes; limit is {} bytes",
                text.len(),
                protocol::MAX_CLIPBOARD_BYTES
            ));
        }
        if !self.is_paired() {
            return Err("no phone is paired".to_string());
        }
        let request_id = random_id();
        let message = json!({
            "v": protocol::PROTO_VERSION,
            "t": "clipboard_text",
            "request_id": request_id,
            "source": "pc",
            "text": text
        });
        if self.send_to_phone(message) {
            return Ok(Delivery::Delivered);
        }
        let task = PendingTask::new(
            "clipboard",
            json!({
                "text": text,
                "source": "pc"
            }),
        );
        self.queue_task(task)
            .map_err(|_| "could not queue clipboard task".to_string())
    }

    /// Adds files to the outgoing queue. The transfer worker starts immediately
    /// when the phone is connected and otherwise waits for the next attach.
    pub fn enqueue_outgoing_files(self: &Arc<Self>, paths: Vec<PathBuf>) -> Result<usize, String> {
        if !self.is_paired() {
            return Err("no phone is paired".to_string());
        }
        let mut jobs = VecDeque::new();
        let now = Instant::now();
        let mut last_error = None;
        for path in paths {
            match FileMeta::from_path(&path) {
                Ok(meta) => jobs.push_back(OutgoingFile {
                    path,
                    meta,
                    expires_at: now + FILE_QUEUE_TTL,
                }),
                Err(error) => {
                    logging::error(&format!("file skipped ({}): {error}", path.display()));
                    last_error = Some(error);
                }
            }
        }
        if jobs.is_empty() {
            return Err(last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "no readable files selected".to_string()));
        }
        let count = jobs.len();
        {
            let mut queue = self
                .file_queue
                .lock()
                .map_err(|_| "file queue is unavailable".to_string())?;
            queue.jobs.extend(jobs);
        }
        self.start_outgoing_files();
        Ok(count)
    }

    pub(crate) fn start_outgoing_files(self: &Arc<Self>) {
        let online = self.phone_online();
        let start = {
            let Ok(mut queue) = self.file_queue.lock() else {
                return;
            };
            if queue.worker_active || queue.jobs.is_empty() || !online {
                false
            } else {
                queue.worker_active = true;
                true
            }
        };
        if !start {
            return;
        }
        let hub = Arc::clone(self);
        if let Err(error) = thread::Builder::new()
            .name("lanlink-file-out".to_string())
            .spawn(move || hub.run_file_queue())
        {
            if let Ok(mut queue) = self.file_queue.lock() {
                queue.worker_active = false;
            }
            logging::error(&format!("file worker spawn failed: {error}"));
        }
    }

    fn run_file_queue(self: Arc<Self>) {
        loop {
            if !self.phone_online() {
                break;
            }
            let job = {
                let Ok(mut queue) = self.file_queue.lock() else {
                    break;
                };
                loop {
                    match queue.jobs.front() {
                        Some(job) if job.expires_at <= Instant::now() => {
                            queue.jobs.pop_front();
                        }
                        Some(_) => break,
                        None => break,
                    }
                }
                queue.jobs.pop_front()
            };
            let Some(job) = job else {
                break;
            };
            self.offer_download(job);
        }

        let online = self.phone_online();
        let restart = {
            let Ok(mut queue) = self.file_queue.lock() else {
                return;
            };
            queue.worker_active = false;
            !queue.jobs.is_empty() && online
        };
        if restart {
            self.start_outgoing_files();
        }
    }

    fn offer_download(&self, job: OutgoingFile) {
        let deadline = job.expires_at.min(Instant::now() + FILE_ACCEPT_TIMEOUT);
        let listener = loop {
            if !self.phone_online() || Instant::now() >= deadline {
                self.requeue_outgoing_file(job);
                return;
            }
            match file_transfer::try_file_listener() {
                Ok(Some(listener)) => break listener,
                Ok(None) => thread::sleep(Duration::from_millis(150)),
                Err(error) => {
                    logging::error(&format!("file listener unavailable: {error}"));
                    self.requeue_outgoing_file(job);
                    return;
                }
            }
        };

        let token = file_transfer::new_transfer_token();
        let transfer_id = random_id();
        let offer = json!({
            "v": protocol::PROTO_VERSION,
            "t": "file_offer",
            "direction": "to_phone",
            "transfer_id": transfer_id,
            "token": token,
            "port": file_transfer::FILE_PORT,
            "name": job.meta.name,
            "size": job.meta.size,
            "mime": job.meta.mime
        });
        if !self.send_to_phone(offer) {
            self.requeue_outgoing_file(job);
            return;
        }
        logging::info(&format!(
            "offering file to phone: {} ({})",
            job.meta.name,
            file_transfer::format_size(job.meta.size)
        ));

        let stream = match file_transfer::accept_one(&listener, deadline, || !self.phone_online()) {
            Ok(Some(stream)) => stream,
            Ok(None) => {
                logging::info(&format!("file offer expired: {}", job.meta.name));
                self.send_file_result(&transfer_id, &job.meta, false);
                return;
            }
            Err(error) => {
                logging::error(&format!("file accept failed: {error}"));
                self.send_file_result(&transfer_id, &job.meta, false);
                return;
            }
        };
        let mut stream = stream;
        match file_transfer::read_handshake(&mut stream) {
            Ok(actual) if file_transfer::verify_token(&token, &actual) => {}
            Ok(_) => {
                logging::error("file offer rejected a wrong token");
                let _ = stream.write_all(&[file_transfer::bad_token_status()]);
                self.send_file_result(&transfer_id, &job.meta, false);
                return;
            }
            Err(error) => {
                logging::error(&format!("file handshake failed: {error}"));
                self.send_file_result(&transfer_id, &job.meta, false);
                return;
            }
        }

        let started = Instant::now();
        match file_transfer::send_file(&mut stream, &job.path, job.meta.size) {
            Ok(()) => {
                let elapsed = started.elapsed();
                logging::info(&format!(
                    "file sent to phone: {} ({}) in {:.2}s",
                    job.meta.name,
                    file_transfer::format_size(job.meta.size),
                    elapsed.as_secs_f64()
                ));
                crate::win32::notify_tray(
                    "LanLink — файл отправлен",
                    &format!(
                        "{} · {}",
                        job.meta.name,
                        file_transfer::format_size(job.meta.size)
                    ),
                );
                self.send_file_result(&transfer_id, &job.meta, true);
            }
            Err(error) => {
                logging::error(&format!("file send failed: {error}"));
                self.send_file_result(&transfer_id, &job.meta, false);
            }
        }
    }

    fn requeue_outgoing_file(&self, job: OutgoingFile) {
        if job.expires_at <= Instant::now() {
            return;
        }
        if let Ok(mut queue) = self.file_queue.lock() {
            queue.jobs.push_front(job);
        }
    }

    fn send_file_result(&self, transfer_id: &str, meta: &FileMeta, ok: bool) {
        let _ = self.send_to_phone(json!({
            "v": protocol::PROTO_VERSION,
            "t": "file_result",
            "transfer_id": transfer_id,
            "name": meta.name,
            "size": meta.size,
            "ok": ok
        }));
    }

    /// Binds TCP 47824 synchronously so the phone receives `file_ready` only
    /// after the port is ready. The actual upload runs on a worker thread.
    pub fn start_upload_from_phone(
        self: &Arc<Self>,
        meta: FileMeta,
        request_id: Option<String>,
        tx: &Sender<Value>,
    ) -> Result<(), String> {
        let listener = match file_transfer::try_file_listener() {
            Ok(Some(listener)) => listener,
            Ok(None) => {
                let _ = tx.try_send(protocol::error_message(
                    "file_busy",
                    "Another file transfer is active",
                    request_id.as_deref(),
                    true,
                ));
                return Ok(());
            }
            Err(error) => {
                let _ = tx.try_send(protocol::error_message(
                    "internal_error",
                    &error,
                    request_id.as_deref(),
                    false,
                ));
                return Ok(());
            }
        };
        let token = file_transfer::new_transfer_token();
        let transfer_id = random_id();
        let ready = json!({
            "v": protocol::PROTO_VERSION,
            "t": "file_ready",
            "request_id": request_id,
            "transfer_id": transfer_id,
            "token": token,
            "port": file_transfer::FILE_PORT
        });
        if tx.try_send(ready).is_err() {
            return Err("phone control channel is closed".to_string());
        }

        let hub = Arc::clone(self);
        let meta_for_thread = meta.clone();
        let _ = thread::Builder::new()
            .name("lanlink-file-in".to_string())
            .spawn(move || {
                let deadline = Instant::now() + FILE_ACCEPT_TIMEOUT;
                let stream = match file_transfer::accept_one(&listener, deadline, || false) {
                    Ok(Some(stream)) => stream,
                    Ok(None) => {
                        logging::info("incoming file offer expired");
                        hub.send_file_result(&transfer_id, &meta_for_thread, false);
                        return;
                    }
                    Err(error) => {
                        logging::error(&format!("incoming file accept failed: {error}"));
                        hub.send_file_result(&transfer_id, &meta_for_thread, false);
                        return;
                    }
                };
                let mut stream = stream;
                match file_transfer::read_handshake(&mut stream) {
                    Ok(actual) if file_transfer::verify_token(&token, &actual) => {}
                    Ok(_) => {
                        logging::error("incoming file rejected a wrong token");
                        let _ = stream.write_all(&[file_transfer::bad_token_status()]);
                        hub.send_file_result(&transfer_id, &meta_for_thread, false);
                        return;
                    }
                    Err(error) => {
                        logging::error(&format!("incoming file handshake failed: {error}"));
                        hub.send_file_result(&transfer_id, &meta_for_thread, false);
                        return;
                    }
                }

                let dir = match file_transfer::downloads_dir() {
                    Ok(dir) => dir,
                    Err(error) => {
                        logging::error(&format!("downloads directory failed: {error}"));
                        hub.send_file_result(&transfer_id, &meta_for_thread, false);
                        return;
                    }
                };
                let path = match file_transfer::unique_destination(&dir, &meta_for_thread.name) {
                    Ok(path) => path,
                    Err(error) => {
                        logging::error(&format!("destination failed: {error}"));
                        hub.send_file_result(&transfer_id, &meta_for_thread, false);
                        return;
                    }
                };
                let started = Instant::now();
                match file_transfer::receive_file(&mut stream, &path, meta_for_thread.size) {
                    Ok(()) => {
                        let elapsed = started.elapsed();
                        logging::info(&format!(
                            "file received from phone: {} ({}) in {:.2}s",
                            path.display(),
                            file_transfer::format_size(meta_for_thread.size),
                            elapsed.as_secs_f64()
                        ));
                        crate::win32::notify_tray(
                            "LanLink — файл получен",
                            &format!(
                                "{} · {}",
                                meta_for_thread.name,
                                file_transfer::format_size(meta_for_thread.size)
                            ),
                        );
                        hub.send_file_result(&transfer_id, &meta_for_thread, true);
                    }
                    Err(error) => {
                        logging::error(&format!("file receive failed: {error}"));
                        hub.send_file_result(&transfer_id, &meta_for_thread, false);
                    }
                }
            });
        Ok(())
    }

    pub fn forget_phone(&self) {
        {
            if let Ok(mut core) = self.core.lock() {
                if let Some(phone) = core.phone.take() {
                    phone.close();
                }
                core.pending.clear();
                core.inflight_task = None;
                core.battery = None;
                core.battery_exported_at = None;
                core.low_battery_armed = true;
                core.low_battery_pending = false;
                core.pairing.open = false;
                core.pairing.code.clear();
            }
        }
        self.stream.phone_disconnected();
        if let Ok(mut queue) = self.file_queue.lock() {
            queue.jobs.clear();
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
        let active = self.stream.active_monitor_id();
        if let Some(active_id) = active
            .as_deref()
            .filter(|active_id| !monitors.iter().any(|monitor| monitor.id == *active_id))
        {
            if self.stream.monitor_lost() {
                logging::error(&format!(
                    "monitor {active_id} lost during stream; capture stopped"
                ));
            }
        }
        if let Ok(mut core) = self.core.lock() {
            core.monitors = monitors;
        }
        if previous != selected {
            let mut saved = false;
            if let Ok(mut config) = self.config.lock() {
                config.selected_monitor_id = selected;
                saved = config::save(&self.dir, &config).is_ok();
            }
            if !saved {
                logging::error("could not persist selected monitor");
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

    pub fn toggle_stream(&self) -> Phase {
        if self.stream.is_active() {
            if self.stream.stop("user_tray", false) {
                logging::info("stream stopped from tray");
            }
            window::wake_ui();
            return self.stream.phase();
        }
        let Some(monitor_id) = self.selected_monitor_id() else {
            logging::error("no monitor selected for stream invite");
            return Phase::Idle;
        };
        let Some(monitor) = self.monitor_by_id(&monitor_id) else {
            logging::error("selected monitor is not available");
            return Phase::Idle;
        };
        let task = PendingTask::new(
            "stream_invite",
            json!({
                "monitor_id": monitor.id,
                "monitor_label": monitor.label,
                "width": monitor.width,
                "height": monitor.height
            }),
        );
        let task_id = task.task_id.clone();
        if !self.stream.invite(monitor, Some(task_id)) {
            return self.stream.phase();
        }
        match self.queue_task(task) {
            Ok(Delivery::Delivered) => logging::info("stream invite delivered to phone"),
            Ok(Delivery::Queued) => logging::info("stream invite queued for phone"),
            Err(error) => {
                logging::error(&format!("could not queue stream invite: {error}"));
                self.stream.cancel_invite();
            }
        }
        window::wake_ui();
        self.stream.phase()
    }

    fn monitor_by_id(&self, monitor_id: &str) -> Option<MonitorInfo> {
        self.core.lock().ok().and_then(|core| {
            core.monitors
                .iter()
                .find(|monitor| monitor.id == monitor_id)
                .cloned()
        })
    }

    pub fn request_stream(
        &self,
        monitor_id: &str,
        phone_ip: std::net::IpAddr,
        udp_port: u16,
        sender: Sender<Value>,
    ) -> Result<StreamId, StartError> {
        if self.stream.is_active() {
            return Err(StartError::Busy);
        }
        let monitor = self
            .monitor_by_id(monitor_id)
            .ok_or(StartError::UnknownMonitor)?;
        let stream_id = self
            .stream
            .request_stream(monitor, phone_ip, udp_port, sender)?;
        self.select_monitor(monitor_id);
        logging::info(&format!(
            "phone initiated stream {stream_id} on {monitor_id}"
        ));
        Ok(stream_id)
    }

    pub fn stream_ready(
        &self,
        task_id: Option<&str>,
        phone_ip: std::net::IpAddr,
        udp_port: u16,
        sender: Sender<Value>,
    ) -> Result<StreamId, StartError> {
        let stream_id = self
            .stream
            .stream_ready(task_id, phone_ip, udp_port, sender)?;
        logging::info(&format!("phone ready for invited stream {stream_id}"));
        Ok(stream_id)
    }

    pub fn switch_monitor(
        &self,
        monitor_id: &str,
        phone_ip: std::net::IpAddr,
        sender: Sender<Value>,
    ) -> Result<StreamId, StartError> {
        let monitor = self
            .monitor_by_id(monitor_id)
            .ok_or(StartError::UnknownMonitor)?;
        let stream_id = self.stream.switch_monitor(monitor, phone_ip, sender)?;
        self.select_monitor(monitor_id);
        logging::info(&format!(
            "stream switched to {monitor_id} with stream {stream_id}"
        ));
        Ok(stream_id)
    }

    pub fn decoder_ready(&self, stream_id: StreamId) -> Result<(), StartError> {
        self.stream.decoder_ready(stream_id)
    }

    pub fn video_started(&self, stream_id: StreamId) {
        self.stream.video_started(stream_id);
    }

    pub fn request_keyframe(&self, stream_id: StreamId) -> Result<(), StartError> {
        self.stream.request_keyframe(stream_id)
    }

    pub fn set_control_mode(&self, enabled: bool) -> bool {
        self.stream.set_control_mode(enabled)
    }

    pub fn apply_input(&self, message: &Value) -> Result<(), String> {
        self.stream.apply_input(message)
    }

    pub fn phone_viewer_closed(&self) -> bool {
        self.stream.stop("viewer_closed", false)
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
                .front()
                .filter(|task| !task.expired())
                .map(|task| task.kind.clone())
        });
        let (stream, stream_id) = self.stream.snapshot();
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
            battery: core.as_ref().and_then(|core| core.battery.clone()),
            pending_kind,
            stream,
            stream_id,
        }
    }
}

fn send_pending_front(core: &mut Core) -> bool {
    if core.inflight_task.is_some() {
        return false;
    }
    loop {
        let Some(task) = core.pending.front() else {
            return false;
        };
        if task.expired() {
            core.pending.pop_front();
            continue;
        }
        let task_id = task.task_id.clone();
        let message = task.to_message();
        if let Some(phone) = core.phone.as_ref() {
            if phone.send(message) {
                core.inflight_task = Some(task_id);
                return true;
            }
            if let Some(phone) = core.phone.take() {
                phone.close();
            }
        }
        return false;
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
    fn low_battery_notification_latches_and_rearms() {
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
                export_battery_companion: false,
            },
            dir.clone(),
        );

        hub.set_battery(80, false);
        assert!(!hub.take_low_battery_notification());
        hub.set_battery(14, false);
        assert_eq!(hub.snapshot().battery.as_ref().map(|b| b.level), Some(14));
        assert!(hub.take_low_battery_notification());
        hub.set_battery(12, false);
        assert!(!hub.take_low_battery_notification());
        hub.set_battery(30, false);
        assert!(!hub.take_low_battery_notification());
        hub.set_battery(15, true);
        assert!(!hub.take_low_battery_notification());
        hub.set_battery(15, false);
        assert!(hub.take_low_battery_notification());
        assert!(!hub.take_low_battery_notification());

        hub.set_battery(101, false);
        assert_eq!(hub.snapshot().battery.as_ref().map(|b| b.level), Some(15));
        let _ = std::fs::remove_dir_all(dir);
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
                export_battery_companion: false,
            },
            dir.clone(),
        );
        hub.set_monitors(vec![monitor("a", true), monitor("b", false)]);
        assert!(hub.select_monitor("b"));
        assert!(hub.stream.invite(monitor("b", false), None));
        assert_eq!(hub.snapshot().stream, Phase::AwaitingViewer);

        hub.set_monitors(vec![monitor("a", true)]);

        let snapshot = hub.snapshot();
        assert_eq!(snapshot.stream, Phase::Idle);
        assert_eq!(snapshot.stream_id, None);
        assert_eq!(snapshot.selected_monitor_id.as_deref(), Some("a"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
