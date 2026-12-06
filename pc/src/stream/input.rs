//! Mouse input translation. Nothing here decides whether input is allowed:
//! `StreamRuntime` checks the active session and `control_mode` first.

use serde_json::Value;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT,
};

const MAX_DELTA: i64 = 4096;
const MAX_WHEEL: i64 = 1200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Move { dx: i64, dy: i64 },
    Button { right: bool, down: bool },
    Wheel { delta: i64 },
}

pub fn parse(message: &Value) -> Option<MouseAction> {
    match message.get("kind").and_then(Value::as_str)? {
        "move" => Some(MouseAction::Move {
            dx: clamp_delta(message.get("dx").and_then(Value::as_i64).unwrap_or(0)),
            dy: clamp_delta(message.get("dy").and_then(Value::as_i64).unwrap_or(0)),
        }),
        "button" => {
            let right = match message.get("button").and_then(Value::as_str)? {
                "left" => false,
                "right" => true,
                _ => return None,
            };
            let down = match message.get("action").and_then(Value::as_str)? {
                "down" => true,
                "up" => false,
                _ => return None,
            };
            Some(MouseAction::Button { right, down })
        }
        "wheel" => Some(MouseAction::Wheel {
            delta: message
                .get("dy")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(-MAX_WHEEL, MAX_WHEEL),
        }),
        _ => None,
    }
}

pub fn apply(message: &Value) -> Result<(), String> {
    let Some(action) = parse(message) else {
        return Ok(());
    };
    let input = match action {
        MouseAction::Move { dx, dy } => mouse_input(MOUSEEVENTF_MOVE, 0, dx as i32, dy as i32),
        MouseAction::Button { right, down } => {
            let flag = match (right, down) {
                (false, true) => MOUSEEVENTF_LEFTDOWN,
                (false, false) => MOUSEEVENTF_LEFTUP,
                (true, true) => MOUSEEVENTF_RIGHTDOWN,
                (true, false) => MOUSEEVENTF_RIGHTUP,
            };
            mouse_input(flag, 0, 0, 0)
        }
        MouseAction::Wheel { delta } => mouse_input(MOUSEEVENTF_WHEEL, delta as u32 as i32, 0, 0),
    };
    let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    if sent == 1 {
        Ok(())
    } else {
        Err(format!("SendInput failed: {}", unsafe { GetLastError().0 }))
    }
}

fn mouse_input(
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    data: i32,
    dx: i32,
    dy: i32,
) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn clamp_delta(value: i64) -> i64 {
    value.clamp(-MAX_DELTA, MAX_DELTA)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_move_and_clamps() {
        assert_eq!(
            parse(&json!({"kind":"move","dx":5,"dy":-7})),
            Some(MouseAction::Move { dx: 5, dy: -7 })
        );
        assert_eq!(
            parse(&json!({"kind":"move","dx":999999,"dy":-999999})),
            Some(MouseAction::Move {
                dx: MAX_DELTA,
                dy: -MAX_DELTA
            })
        );
    }

    #[test]
    fn parses_buttons_and_rejects_middle() {
        assert_eq!(
            parse(&json!({"kind":"button","button":"left","action":"down"})),
            Some(MouseAction::Button {
                right: false,
                down: true
            })
        );
        assert_eq!(
            parse(&json!({"kind":"button","button":"right","action":"up"})),
            Some(MouseAction::Button {
                right: true,
                down: false
            })
        );
        assert_eq!(
            parse(&json!({"kind":"button","button":"middle","action":"down"})),
            None
        );
    }

    #[test]
    fn parses_wheel_and_clamps() {
        assert_eq!(
            parse(&json!({"kind":"wheel","dx":0,"dy":-120})),
            Some(MouseAction::Wheel { delta: -120 })
        );
        assert_eq!(
            parse(&json!({"kind":"wheel","dy":99999})),
            Some(MouseAction::Wheel { delta: MAX_WHEEL })
        );
        assert_eq!(parse(&json!({"kind":"other"})), None);
        assert_eq!(parse(&json!({})), None);
    }
}
