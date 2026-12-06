use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use rand::{Rng as _, RngCore as _};
use serde_json::{json, Value};
use sha2::Sha256;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const PROTO_VERSION: u32 = 1;
pub const MAX_JSON_FRAME: usize = 256 * 1024;
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
const FRAME_TYPE_JSON: u8 = 1;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("socket error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid frame: {0}")]
    Invalid(&'static str),
    #[error("invalid json: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    rand::rng().fill_bytes(&mut bytes);
    bytes
}

pub fn b64_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}

pub fn random_id() -> String {
    b64_encode(&random_bytes(16))
}

pub fn random_token() -> String {
    b64_encode(&random_bytes(32))
}

pub fn pairing_code() -> String {
    format!("{:06}", rand::rng().random_range(0..1_000_000u32))
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn hmac_sha256(key: &[u8], message: &str) -> Vec<u8> {
    let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
        return Vec::new();
    };
    mac.update(message.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

pub fn verify_hmac(key: &[u8], message: &str, proof_b64: &str) -> bool {
    let Some(proof) = b64_decode(proof_b64) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
        return false;
    };
    mac.update(message.as_bytes());
    mac.verify_slice(&proof).is_ok()
}

pub fn valid_nonce(value: &str) -> bool {
    b64_decode(value).is_some_and(|bytes| bytes.len() == 32)
}

pub fn sanitize_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn error_message(
    code: &str,
    message: &str,
    request_id: Option<&str>,
    retryable: bool,
) -> Value {
    json!({
        "v": PROTO_VERSION,
        "t": "error",
        "code": code,
        "message": message,
        "request_id": request_id,
        "retryable": retryable
    })
}

pub fn read_json_frame(stream: &mut TcpStream) -> Result<Option<Value>, FrameError> {
    let Some(header) = read_full_or_eof(stream, 8)? else {
        return Ok(None);
    };
    let payload_len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let frame_type = header[4];
    let flags = header[5];
    let channel = u16::from_le_bytes([header[6], header[7]]);

    if !(1..=MAX_JSON_FRAME).contains(&payload_len) {
        return Err(FrameError::Invalid("bad payload length"));
    }
    if frame_type != FRAME_TYPE_JSON {
        return Err(FrameError::Invalid("unsupported frame type"));
    }
    if flags != 0 || channel != 0 {
        return Err(FrameError::Invalid("reserved frame fields are non-zero"));
    }

    let mut payload = vec![0u8; payload_len];
    stream.read_exact(&mut payload)?;
    let value = serde_json::from_slice(&payload)?;
    Ok(Some(value))
}

pub fn write_json_frame(stream: &mut TcpStream, value: &Value) -> io::Result<()> {
    let payload = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if payload.is_empty() || payload.len() > MAX_JSON_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "json frame is too large",
        ));
    }

    let mut header = [0u8; 8];
    header[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[4] = FRAME_TYPE_JSON;
    stream.write_all(&header)?;
    stream.write_all(&payload)?;
    stream.flush()
}

fn read_full_or_eof(stream: &mut TcpStream, len: usize) -> io::Result<Option<Vec<u8>>> {
    let mut buffer = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        match stream.read(&mut buffer[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated frame header",
                ))
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Some(buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_roundtrip() {
        let key = b"0123456789abcdef0123456789abcdef";
        let proof = b64_encode(&hmac_sha256(key, "hello"));
        assert!(verify_hmac(key, "hello", &proof));
        assert!(!verify_hmac(key, "hello!", &proof));
    }

    #[test]
    fn pairing_code_is_six_digits() {
        let code = pairing_code();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
    }
}
