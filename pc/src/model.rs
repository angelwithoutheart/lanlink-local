use crate::protocol::now_ms;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Clone, Debug, Serialize)]
pub struct MonitorInfo {
    pub id: String,
    pub index: u32,
    pub label: String,
    pub width: i32,
    pub height: i32,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
}

#[derive(Clone, Debug)]
pub struct BatteryState {
    pub level: u8,
    pub charging: bool,
    pub online: bool,
}

#[derive(Clone, Debug)]
pub struct PendingTask {
    pub task_id: String,
    pub kind: String,
    pub expires_at_ms: u64,
    pub payload: Value,
}

impl PendingTask {
    pub fn new(kind: &str, payload: Value) -> Self {
        Self {
            task_id: crate::protocol::random_id(),
            kind: kind.to_string(),
            expires_at_ms: now_ms() + 120_000,
            payload,
        }
    }

    pub fn expired(&self) -> bool {
        self.expires_at_ms <= now_ms()
    }

    pub fn to_message(&self) -> Value {
        json!({
            "v": crate::protocol::PROTO_VERSION,
            "t": "task",
            "task_id": self.task_id,
            "kind": self.kind,
            "expires_at_ms": self.expires_at_ms,
            "payload": self.payload
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Queued,
    Delivered,
}

#[derive(Clone, Debug)]
pub struct UiSnapshot {
    pub paired_name: Option<String>,
    pub phone_online: Option<String>,
    pub pairing_code: Option<String>,
    pub pairing_remaining_secs: Option<u64>,
    pub monitors: Vec<MonitorInfo>,
    pub selected_monitor_id: Option<String>,
    pub battery: Option<BatteryState>,
    pub pending_kind: Option<String>,
    pub stream: crate::stream::Phase,
    pub stream_id: Option<crate::stream::StreamId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_task_expires_lazily() {
        let mut task = PendingTask::new("handoff", serde_json::json!({}));
        assert!(!task.expired());
        task.expires_at_ms = now_ms().saturating_sub(1);
        assert!(task.expired());
    }
}
