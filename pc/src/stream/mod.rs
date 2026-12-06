//! H.264 screen streaming: DXGI Desktop Duplication, Media Foundation,
//! UDP/47823 and mouse injection.
//!
//! The runtime is deliberately split in two layers:
//! - [`manager::StreamRuntime`] is the protocol-facing state machine. It owns
//!   `stream_id`, invites, control-mode gating and the worker thread handle.
//! - [`pipeline`] is the capture/encode/send worker. It never touches the tray
//!   or the TCP writer directly; it only uses its `Sender<serde_json::Value>`
//!   and stop/force-IDR atomics.
//!
//! This keeps link-thread latency low and makes a stalled GPU call unable to
//! deadlock the control connection.

pub mod capture;
pub mod encoder;
pub mod input;
pub mod manager;
pub mod pipeline;
pub mod udp;

pub use manager::{StartError, StreamRuntime};

/// UDP port reserved for H.264 video.
pub const VIDEO_PORT: u16 = 47823;
pub const FPS: u32 = 30;
pub const BITRATE: u32 = 4_000_000;

/// Random non-zero `u32`, shared by JSON control messages and the UDP header.
pub type StreamId = u32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// `stream_invite` is queued/delivered; the phone viewer is not ready yet.
    AwaitingViewer,
    /// `stream_start` is being prepared or `decoder_ready` was not received yet.
    Negotiating,
    /// First frame accepted; capture + encoder + UDP are running.
    Streaming,
    /// Reserved for the short synchronous teardown path.
    Stopping,
}

#[derive(Debug, Default)]
pub struct StreamController {
    phase: Phase,
    stream_id: Option<StreamId>,
}

impl StreamController {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn stream_id(&self) -> Option<StreamId> {
        self.stream_id
    }

    /// Arms the pipeline for an invite. The wire `stream_id` is allocated only
    /// when the viewer is ready, as required by the protocol.
    pub fn invite(&mut self) {
        self.stream_id = None;
        self.phase = Phase::AwaitingViewer;
    }

    pub fn begin(&mut self, stream_id: StreamId) {
        self.stream_id = Some(stream_id);
        self.phase = Phase::Negotiating;
    }

    pub fn decoder_ready(&mut self) {
        if self.stream_id.is_some() {
            self.phase = Phase::Streaming;
        }
    }

    pub fn reset(&mut self) -> Option<StreamId> {
        self.phase = Phase::Idle;
        self.stream_id.take()
    }

    pub fn stop_endpoint(&mut self) {
        self.phase = Phase::Stopping;
    }
}

/// `0` is reserved as "no stream"; never hand it to the wire protocol.
pub fn new_stream_id() -> StreamId {
    loop {
        let id = rand::random::<StreamId>();
        if id != 0 {
            return id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_id_is_never_zero() {
        for _ in 0..1_000 {
            assert_ne!(new_stream_id(), 0);
        }
    }

    #[test]
    fn invite_does_not_allocate_wire_id_until_begin() {
        let mut controller = StreamController::default();
        assert_eq!(controller.phase(), Phase::Idle);
        controller.invite();
        assert_eq!(controller.phase(), Phase::AwaitingViewer);
        assert_eq!(controller.stream_id(), None);
        let id = new_stream_id();
        controller.begin(id);
        assert_eq!(controller.phase(), Phase::Negotiating);
        assert_eq!(controller.stream_id(), Some(id));
        controller.decoder_ready();
        assert_eq!(controller.phase(), Phase::Streaming);
        assert_eq!(controller.reset(), Some(id));
        assert_eq!(controller.phase(), Phase::Idle);
        assert_eq!(controller.stream_id(), None);
    }
}
