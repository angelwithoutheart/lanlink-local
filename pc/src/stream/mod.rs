//! Video pipeline placeholder.
//!
//! Step 3 intentionally ships only the stream state machine and `stream_id`
//! allocation. DXGI Desktop Duplication, Media Foundation H.264 encoding and
//! the UDP/47823 sender will live in this module tree at the final stage.
//! Keeping the controller separate now lets the tray, protocol and tests use
//! one authoritative `stream_id` type without pulling in capture dependencies.

/// UDP port reserved for H.264 video. Not opened until capture is implemented.
pub const VIDEO_PORT: u16 = 47823;

/// Random non-zero `u32`, shared by JSON control messages and the UDP header.
pub type StreamId = u32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// `stream_invite` is queued/delivered; the phone viewer is not ready yet.
    AwaitingViewer,
    // TODO(final stage): Negotiating, Streaming, Stopping.
}

#[derive(Debug, Default)]
pub struct StreamController {
    phase: Phase,
    stream_id: Option<StreamId>,
}

impl StreamController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn stream_id(&self) -> Option<StreamId> {
        self.stream_id
    }

    /// Arms the pipeline stub with a fresh non-zero id.
    pub fn invite(&mut self) -> StreamId {
        let id = new_stream_id();
        self.stream_id = Some(id);
        self.phase = Phase::AwaitingViewer;
        id
    }

    /// Stops any pending/active stream and returns the id that was in use.
    pub fn reset(&mut self) -> Option<StreamId> {
        self.phase = Phase::Idle;
        self.stream_id.take()
    }

    /// A monitor disappeared while a stream was pending/active.
    pub fn monitor_lost(&mut self) -> Option<StreamId> {
        if self.phase == Phase::Idle {
            None
        } else {
            self.reset()
        }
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
    fn invite_allocates_id_and_reset_clears_it() {
        let mut controller = StreamController::new();
        assert_eq!(controller.phase(), Phase::Idle);
        let id = controller.invite();
        assert_ne!(id, 0);
        assert_eq!(controller.phase(), Phase::AwaitingViewer);
        assert_eq!(controller.stream_id(), Some(id));
        assert_eq!(controller.reset(), Some(id));
        assert_eq!(controller.phase(), Phase::Idle);
        assert_eq!(controller.stream_id(), None);
    }

    #[test]
    fn monitor_loss_only_resets_active_stream() {
        let mut controller = StreamController::new();
        assert_eq!(controller.monitor_lost(), None);
        let id = controller.invite();
        assert_eq!(controller.monitor_lost(), Some(id));
        assert_eq!(controller.phase(), Phase::Idle);
    }
}
