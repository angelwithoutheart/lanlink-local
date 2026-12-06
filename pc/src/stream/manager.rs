//! Protocol-facing stream state machine and worker ownership.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crossbeam_channel::Sender;
use serde_json::{json, Value};

use crate::model::MonitorInfo;
use crate::protocol::PROTO_VERSION;

use super::{new_stream_id, pipeline, Phase, StreamController, StreamId, VIDEO_PORT};

#[derive(Clone, Debug)]
struct Invite {
    monitor: MonitorInfo,
    task_id: Option<String>,
}

struct Session {
    stream_id: StreamId,
    monitor: MonitorInfo,
    udp_port: u16,
    stop: Arc<AtomicBool>,
    decoder_ready: Arc<AtomicBool>,
    force_idr: Arc<AtomicBool>,
    video_started: Arc<AtomicBool>,
    control: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    sender: Sender<Value>,
    join: Option<JoinHandle<()>>,
}

impl Session {
    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct Inner {
    controller: StreamController,
    session: Option<Session>,
    invite: Option<Invite>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    Busy,
    NotActive,
    InvalidTask,
    InvalidPort,
    UnknownMonitor,
}

pub struct StreamRuntime {
    inner: Mutex<Inner>,
}

impl Default for StreamRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamRuntime {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn phase(&self) -> Phase {
        let Ok(mut inner) = self.inner.lock() else {
            return Phase::Idle;
        };
        reap_locked(&mut inner);
        inner.controller.phase()
    }

    pub fn snapshot(&self) -> (Phase, Option<StreamId>) {
        let Ok(mut inner) = self.inner.lock() else {
            return (Phase::Idle, None);
        };
        reap_locked(&mut inner);
        (inner.controller.phase(), inner.controller.stream_id())
    }

    pub fn is_active(&self) -> bool {
        self.phase() != Phase::Idle
    }

    pub fn active_monitor_id(&self) -> Option<String> {
        let Ok(mut inner) = self.inner.lock() else {
            return None;
        };
        reap_locked(&mut inner);
        inner
            .session
            .as_ref()
            .map(|session| session.monitor.id.clone())
            .or_else(|| {
                inner
                    .invite
                    .as_ref()
                    .map(|invite| invite.monitor.id.clone())
            })
    }

    /// Tray path: remembers which monitor the invite refers to. The actual
    /// `stream_start` is deferred until the phone sends `stream_ready`.
    pub fn invite(&self, monitor: MonitorInfo, task_id: Option<String>) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        reap_locked(&mut inner);
        if inner.session.is_some() || inner.controller.phase() != Phase::Idle {
            return false;
        }
        inner.controller.invite();
        inner.invite = Some(Invite { monitor, task_id });
        true
    }

    pub fn cancel_invite(&self) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if inner.controller.phase() == Phase::AwaitingViewer {
            inner.controller.reset();
            inner.invite = None;
        }
    }

    /// Phone path: starts a stream immediately. The worker owns capture and
    /// sends `stream_start` itself after the encoder exposes SPS/PPS.
    pub fn request_stream(
        &self,
        monitor: MonitorInfo,
        phone_ip: IpAddr,
        udp_port: u16,
        sender: Sender<Value>,
    ) -> Result<StreamId, StartError> {
        if udp_port == 0 {
            return Err(StartError::InvalidPort);
        }
        let Ok(mut inner) = self.inner.lock() else {
            return Err(StartError::Busy);
        };
        reap_locked(&mut inner);
        if inner.session.is_some() || inner.controller.phase() != Phase::Idle {
            return Err(StartError::Busy);
        }
        inner.invite = None;
        Ok(start_locked(
            &mut inner, monitor, phone_ip, udp_port, sender,
        ))
    }

    /// `stream_ready` from an invite initiated in the tray.
    pub fn stream_ready(
        &self,
        task_id: Option<&str>,
        phone_ip: IpAddr,
        udp_port: u16,
        sender: Sender<Value>,
    ) -> Result<StreamId, StartError> {
        if udp_port == 0 {
            return Err(StartError::InvalidPort);
        }
        let Ok(mut inner) = self.inner.lock() else {
            return Err(StartError::Busy);
        };
        reap_locked(&mut inner);
        let Some(invite) = inner.invite.as_ref() else {
            return Err(StartError::NotActive);
        };
        if let (Some(expected), actual) = (invite.task_id.as_deref(), task_id) {
            if Some(expected) != actual {
                return Err(StartError::InvalidTask);
            }
        }
        let invite = inner.invite.take().expect("checked above");
        Ok(start_locked(
            &mut inner,
            invite.monitor,
            phone_ip,
            udp_port,
            sender,
        ))
    }

    /// Stops the current worker and immediately starts another monitor with a
    /// fresh stream_id. The phone reuses its UDP socket, so the previous port
    /// is carried over and keep_viewer=true is sent on the old stream.
    pub fn switch_monitor(
        &self,
        monitor: MonitorInfo,
        phone_ip: IpAddr,
        sender: Sender<Value>,
    ) -> Result<StreamId, StartError> {
        let udp_port = {
            let Ok(mut inner) = self.inner.lock() else {
                return Err(StartError::Busy);
            };
            reap_locked(&mut inner);
            let Some(session) = inner.session.as_ref() else {
                return Err(StartError::NotActive);
            };
            if session.stream_id == 0 {
                return Err(StartError::NotActive);
            }
            session.udp_port
        };
        let _ = self.stop("monitor_switch", true);
        self.request_stream(monitor, phone_ip, udp_port, sender)
    }

    pub fn decoder_ready(&self, stream_id: StreamId) -> Result<(), StartError> {
        let Ok(mut inner) = self.inner.lock() else {
            return Err(StartError::NotActive);
        };
        reap_locked(&mut inner);
        let Some(session) = inner.session.as_ref() else {
            return Err(StartError::NotActive);
        };
        if session.stream_id != stream_id {
            return Err(StartError::NotActive);
        }
        session.decoder_ready.store(true, Ordering::Release);
        inner.controller.decoder_ready();
        Ok(())
    }

    pub fn video_started(&self, stream_id: StreamId) {
        if let Ok(mut inner) = self.inner.lock() {
            reap_locked(&mut inner);
            if let Some(session) = inner.session.as_ref().filter(|s| s.stream_id == stream_id) {
                session.video_started.store(true, Ordering::Release);
            }
        }
    }

    pub fn request_keyframe(&self, stream_id: StreamId) -> Result<(), StartError> {
        let Ok(mut inner) = self.inner.lock() else {
            return Err(StartError::NotActive);
        };
        reap_locked(&mut inner);
        let Some(session) = inner.session.as_ref() else {
            return Err(StartError::NotActive);
        };
        if session.stream_id != stream_id {
            return Err(StartError::NotActive);
        }
        session.force_idr.store(true, Ordering::Release);
        Ok(())
    }

    pub fn set_control_mode(&self, enabled: bool) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        reap_locked(&mut inner);
        let Some(session) = inner.session.as_ref() else {
            return false;
        };
        session.control.store(enabled, Ordering::Release);
        true
    }

    pub fn apply_input(&self, message: &Value) -> Result<(), String> {
        let ControlState { allowed, stream_id } = {
            let Ok(mut inner) = self.inner.lock() else {
                return Err("stream is not active".to_string());
            };
            reap_locked(&mut inner);
            match inner.session.as_ref() {
                Some(session) => ControlState {
                    allowed: session.is_running() && session.control.load(Ordering::Acquire),
                    stream_id: session.stream_id,
                },
                None => ControlState {
                    allowed: false,
                    stream_id: 0,
                },
            }
        };
        if !allowed {
            return Err(format!("control mode is disabled for stream {stream_id}"));
        }
        super::input::apply(message)
    }

    /// Stops invites and workers. Returns true if anything was active.
    pub fn stop(&self, reason: &str, keep_viewer: bool) -> bool {
        let (session, had_invite) = {
            let Ok(mut inner) = self.inner.lock() else {
                return false;
            };
            let had_invite = inner.invite.take().is_some();
            let session = inner.session.take();
            inner.controller.stop_endpoint();
            inner.controller.reset();
            (session, had_invite)
        };
        let Some(session) = session else {
            return had_invite;
        };
        session.stop.store(true, Ordering::Release);
        session.control.store(false, Ordering::Release);
        let _ = session.sender.try_send(json!({
            "v": PROTO_VERSION,
            "t": "stream_stop",
            "stream_id": session.stream_id,
            "reason": reason,
            "keep_viewer": keep_viewer
        }));
        if let Some(join) = session.join {
            let _ = join.join();
        }
        true
    }

    pub fn monitor_lost(&self) -> bool {
        self.stop("monitor_lost", false)
    }

    pub fn phone_disconnected(&self) -> bool {
        self.stop("phone_disconnected", false)
    }
}

struct ControlState {
    allowed: bool,
    stream_id: StreamId,
}

fn start_locked(
    inner: &mut Inner,
    monitor: MonitorInfo,
    phone_ip: IpAddr,
    udp_port: u16,
    sender: Sender<Value>,
) -> StreamId {
    let stream_id = new_stream_id();
    let stop = Arc::new(AtomicBool::new(false));
    let decoder_ready = Arc::new(AtomicBool::new(false));
    let force_idr = Arc::new(AtomicBool::new(false));
    let video_started = Arc::new(AtomicBool::new(false));
    let control = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicBool::new(true));
    inner.controller.begin(stream_id);

    let join = pipeline::spawn(pipeline::SessionConfig {
        stream_id,
        monitor: monitor.clone(),
        phone_ip,
        udp_port,
        sender: sender.clone(),
        stop: Arc::clone(&stop),
        decoder_ready: Arc::clone(&decoder_ready),
        force_idr: Arc::clone(&force_idr),
        video_started: Arc::clone(&video_started),
        running: Arc::clone(&running),
    });
    inner.session = Some(Session {
        stream_id,
        monitor,
        udp_port,
        stop,
        decoder_ready,
        force_idr,
        video_started,
        control,
        running,
        sender,
        join: Some(join),
    });
    stream_id
}

/// Reaps a worker that exited on its own (phone timeout, capture loss, etc.).
/// It may send its own stream_stop/error before this point; the runtime only
/// clears the slot so a new request is not rejected as busy forever.
fn reap_locked(inner: &mut Inner) {
    let dead = inner
        .session
        .as_ref()
        .is_some_and(|session| !session.is_running());
    if dead {
        if let Some(session) = inner.session.take() {
            if let Some(join) = session.join {
                let _ = join.join();
            }
            inner.controller.reset();
        }
    }
}

pub const _VIDEO_PORT: u16 = VIDEO_PORT;

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor() -> MonitorInfo {
        MonitorInfo {
            id: "\\\\.\\DISPLAY1".to_string(),
            index: 1,
            label: "Monitor 1".to_string(),
            width: 1920,
            height: 1080,
            x: 0,
            y: 0,
            primary: true,
        }
    }

    #[test]
    fn invite_transitions_to_awaiting_without_id() {
        let runtime = StreamRuntime::new();
        assert!(runtime.invite(monitor(), Some("task".into())));
        assert_eq!(runtime.snapshot(), (Phase::AwaitingViewer, None));
        assert!(runtime.stop("test", false));
        assert_eq!(runtime.phase(), Phase::Idle);
    }

    #[test]
    fn missing_stream_never_accepts_decoder_ready() {
        let runtime = StreamRuntime::new();
        assert_eq!(runtime.decoder_ready(123), Err(StartError::NotActive));
        assert!(!runtime.set_control_mode(true));
    }
}
