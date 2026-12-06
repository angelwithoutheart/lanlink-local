//! File transfer primitives for the on-demand TCP 47824 channel.
//!
//! The port is bound only for the duration of a transfer. The control channel
//! (47822) carries the one-time token, file name, size and MIME type.

use rand::RngCore;
use serde_json::Value;
use socket2::SockRef;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const FILE_PORT: u16 = 47824;
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const FILE_BUFFER: usize = 256 * 1024;
const MAX_TOKEN_LEN: usize = 128;
const HANDSHAKE_MAGIC: &[u8; 4] = b"LNLF";
const STATUS_OK: u8 = 0;
const STATUS_SIZE_MISMATCH: u8 = 1;
const STATUS_IO_ERROR: u8 = 2;
const STATUS_BAD_TOKEN: u8 = 3;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKET_BUFFER: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
    pub mime: String,
}

impl FileMeta {
    pub fn from_path(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        let raw_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string());
        let name = sanitize_file_name(&raw_name);
        let size = metadata.len();
        if size > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "file is larger than 4 GiB",
            ));
        }
        Ok(Self {
            mime: mime_for_name(&name).to_string(),
            name,
            size,
        })
    }

    pub fn from_control(value: &Value) -> Result<Self, String> {
        let raw_name = value
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "file name is required".to_string())?;
        let name = sanitize_file_name(raw_name);
        if name.is_empty() {
            return Err("file name is invalid".to_string());
        }
        let size = value
            .get("size")
            .and_then(Value::as_u64)
            .ok_or_else(|| "file size is required".to_string())?;
        if size > MAX_FILE_BYTES {
            return Err("file is larger than 4 GiB".to_string());
        }
        let raw_mime = value
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let mime = sanitize_mime(raw_mime);
        Ok(Self { name, size, mime })
    }
}

pub fn sanitize_mime(raw: &str) -> String {
    let value: String = raw
        .chars()
        .filter(|character| {
            character.is_ascii()
                && !character.is_ascii_control()
                && !character.is_ascii_whitespace()
                && *character != '"'
                && *character != '\\'
        })
        .take(128)
        .collect();
    if value.contains('/') && !value.is_empty() {
        value
    } else {
        "application/octet-stream".to_string()
    }
}

/// Removes path separators and Windows-reserved characters. The result is a
/// single, safe file name (never a path), at most 180 characters long.
pub fn sanitize_file_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_matches('.');
    let mut cleaned = String::new();
    for character in base.chars() {
        let replacement = if character.is_control()
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            ) {
            '_'
        } else {
            character
        };
        cleaned.push(replacement);
    }
    let cleaned = cleaned.trim().trim_end_matches('.').trim_end();
    if cleaned.is_empty() {
        return "file".to_string();
    }

    let (stem, extension) = split_extension(cleaned);
    let extension = extension.map(|value| value.chars().take(20).collect::<String>());
    let max_stem = extension
        .as_ref()
        .map(|value| 179usize.saturating_sub(value.chars().count() + 1))
        .unwrap_or(179);
    let mut stem = stem.chars().take(max_stem.max(1)).collect::<String>();
    stem = stem.trim().trim_end_matches('.').to_string();
    if stem.is_empty() {
        stem = "file".to_string();
    }
    if is_reserved_name(&stem) {
        stem.insert(0, '_');
    }
    match extension {
        Some(extension) if !extension.is_empty() => format!("{stem}.{extension}"),
        _ => stem,
    }
}

fn split_extension(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => {
            (&name[..index], Some(&name[index + 1..]))
        }
        _ => (name, None),
    }
}

fn is_reserved_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn mime_for_name(name: &str) -> &'static str {
    let extension = name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "txt" | "log" | "md" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "json" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "apk" => "application/vnd.android.package-archive",
        _ => "application/octet-stream",
    }
}

pub fn downloads_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("Downloads").join("LanLink");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn unique_destination(dir: &Path, name: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let safe = sanitize_file_name(name);
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let (stem, extension) = split_extension(&safe);
    for index in 1..=9999 {
        let name = match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not choose a unique file name",
    ))
}

/// Binds 47824 for one transfer. `Ok(None)` means another process or the
/// previous transfer still owns the port; callers may retry.
pub fn try_file_listener() -> Result<Option<TcpListener>, String> {
    match TcpListener::bind(("0.0.0.0", FILE_PORT)) {
        Ok(listener) => {
            listener
                .set_nonblocking(true)
                .map_err(|error| format!("nonblocking listener: {error}"))?;
            Ok(Some(listener))
        }
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => Ok(None),
        Err(error) => Err(format!("bind TCP {FILE_PORT}: {error}")),
    }
}

/// Accepts exactly one connection before `deadline`. The callback lets the
/// caller abort early when the phone disconnects.
pub fn accept_one(
    listener: &TcpListener,
    deadline: Instant,
    mut abort: impl FnMut() -> bool,
) -> Result<Option<TcpStream>, String> {
    loop {
        if Instant::now() >= deadline || abort() {
            return Ok(None);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                stream
                    .set_nonblocking(false)
                    .map_err(|error| format!("blocking stream: {error}"))?;
                tune_stream(&stream)?;
                return Ok(Some(stream));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(format!("accept TCP {FILE_PORT}: {error}")),
        }
    }
}

fn tune_stream(stream: &TcpStream) -> Result<(), String> {
    stream
        .set_nodelay(true)
        .map_err(|error| format!("TCP_NODELAY: {error}"))?;
    stream
        .set_read_timeout(Some(SOCKET_TIMEOUT))
        .map_err(|error| format!("read timeout: {error}"))?;
    stream
        .set_write_timeout(Some(SOCKET_TIMEOUT))
        .map_err(|error| format!("write timeout: {error}"))?;
    let socket = SockRef::from(stream);
    let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
    let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
    Ok(())
}

pub fn new_transfer_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    crate::protocol::b64_encode(&bytes)
}

pub fn read_handshake(stream: &mut TcpStream) -> Result<String, String> {
    let mut magic = [0u8; 4];
    stream
        .read_exact(&mut magic)
        .map_err(|error| format!("read handshake magic: {error}"))?;
    if &magic != HANDSHAKE_MAGIC {
        return Err("invalid file transfer magic".to_string());
    }
    let mut length = [0u8; 1];
    stream
        .read_exact(&mut length)
        .map_err(|error| format!("read handshake length: {error}"))?;
    let length = length[0] as usize;
    if length == 0 || length > MAX_TOKEN_LEN {
        return Err("invalid file transfer token length".to_string());
    }
    let mut token = vec![0u8; length];
    stream
        .read_exact(&mut token)
        .map_err(|error| format!("read handshake token: {error}"))?;
    String::from_utf8(token).map_err(|_| "non-UTF-8 file transfer token".to_string())
}

#[cfg(test)]
pub fn write_handshake(stream: &mut TcpStream, token: &str) -> io::Result<()> {
    if token.is_empty() || token.len() > MAX_TOKEN_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file transfer token",
        ));
    }
    stream.write_all(HANDSHAKE_MAGIC)?;
    stream.write_all(&[token.len() as u8])?;
    stream.write_all(token.as_bytes())
}

pub fn send_file(stream: &mut TcpStream, path: &Path, expected: u64) -> Result<(), String> {
    let mut file = File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut buffer = vec![0u8; FILE_BUFFER];
    let mut sent = 0u64;
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                let _ = write_status(stream, STATUS_IO_ERROR);
                return Err(format!("read {}: {error}", path.display()));
            }
        };
        if let Err(error) = stream.write_all(&buffer[..read]) {
            let _ = write_status(stream, STATUS_IO_ERROR);
            return Err(format!("send {}: {error}", path.display()));
        }
        sent += read as u64;
    }
    if sent != expected {
        let _ = write_status(stream, STATUS_SIZE_MISMATCH);
        return Err(format!(
            "file {} changed while sending: {sent} of {expected} bytes",
            path.display()
        ));
    }
    write_status(stream, STATUS_OK).map_err(|error| format!("send status: {error}"))?;
    let _ = stream.flush();
    Ok(())
}

pub fn receive_file(stream: &mut TcpStream, path: &Path, expected: u64) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("create {}: {error}", path.display()))?;
    let mut buffer = vec![0u8; FILE_BUFFER];
    let mut received = 0u64;
    while received < expected {
        let remaining = (expected - received) as usize;
        let want = remaining.min(buffer.len());
        let read = match stream.read(&mut buffer[..want]) {
            Ok(0) => {
                let _ = fs::remove_file(path);
                let _ = write_status(stream, STATUS_SIZE_MISMATCH);
                return Err(format!(
                    "connection closed after {received} of {expected} bytes"
                ));
            }
            Ok(read) => read,
            Err(error) => {
                let _ = fs::remove_file(path);
                let _ = write_status(stream, STATUS_IO_ERROR);
                return Err(format!("receive {}: {error}", path.display()));
            }
        };
        if let Err(error) = file.write_all(&buffer[..read]) {
            let _ = fs::remove_file(path);
            let _ = write_status(stream, STATUS_IO_ERROR);
            return Err(format!("write {}: {error}", path.display()));
        }
        received += read as u64;
    }
    if let Err(error) = file.sync_all() {
        let _ = fs::remove_file(path);
        let _ = write_status(stream, STATUS_IO_ERROR);
        return Err(format!("fsync {}: {error}", path.display()));
    }
    drop(file);
    if let Err(error) = write_status(stream, STATUS_OK) {
        let _ = fs::remove_file(path);
        return Err(format!("send status: {error}"));
    }
    let _ = stream.flush();
    Ok(())
}

fn write_status(stream: &mut TcpStream, status: u8) -> io::Result<()> {
    stream.write_all(&[status])
}

#[cfg(test)]
pub fn read_status(stream: &mut TcpStream) -> Result<u8, String> {
    let mut status = [0u8; 1];
    stream
        .read_exact(&mut status)
        .map_err(|error| format!("read status: {error}"))?;
    Ok(status[0])
}

pub fn bad_token_status() -> u8 {
    STATUS_BAD_TOKEN
}

pub fn verify_token(expected: &str, actual: &str) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in expected.bytes().zip(actual.bytes()) {
        difference |= left ^ right;
    }
    difference == 0
}

pub fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} ГиБ", value / GIB)
    } else if value >= MIB {
        format!("{:.1} МиБ", value / MIB)
    } else if value >= KIB {
        format!("{:.1} КиБ", value / KIB)
    } else {
        format!("{bytes} Б")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn file_names_are_flat_and_safe() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("a<b>c:d.txt"), "a_b_c_d.txt");
        assert_eq!(sanitize_file_name("  ..name...  "), "name");
        assert_eq!(sanitize_file_name("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_file_name(""), "file");
    }

    #[test]
    fn long_names_keep_their_extension() {
        let name = format!("{}.txt", "a".repeat(400));
        let safe = sanitize_file_name(&name);
        assert!(safe.ends_with(".txt"));
        assert!(safe.chars().count() <= 180);
    }

    #[test]
    fn unique_destination_avoids_existing_files() {
        let dir = std::env::temp_dir().join(format!(
            "lanlink-file-test-{}",
            crate::protocol::random_id()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("report.txt"), b"a").unwrap();
        let path = unique_destination(&dir, "report.txt").unwrap();
        assert_eq!(path.file_name().unwrap(), "report (1).txt");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protocol_roundtrip_and_status() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let token = read_handshake(&mut stream).unwrap();
            assert_eq!(token, "token");
            write_status(&mut stream, STATUS_OK).unwrap();
        });
        let mut stream = TcpStream::connect(address).unwrap();
        write_handshake(&mut stream, "token").unwrap();
        assert_eq!(read_status(&mut stream).unwrap(), STATUS_OK);
        handle.join().unwrap();
    }

    #[test]
    fn port_is_released_after_listener_drops() {
        let first = try_file_listener();
        if !matches!(first, Ok(Some(_))) {
            return;
        }
        drop(first);
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if matches!(try_file_listener(), Ok(Some(_))) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
