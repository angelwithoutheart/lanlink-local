use serde_json::{json, Value};
use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

/// Writes the Adaptive Card that BatteryHub reads from Phone Link's Start Menu folder.
/// The card keeps only the phone name, percentage and charging state; no account data
/// or link is added.
pub fn export(device_name: &str, level: u8, charging: bool) -> io::Result<PathBuf> {
    if level > 100 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "battery level must be 0..=100",
        ));
    }
    let path = companion_path()?;
    write_to(&path, device_name, level, charging)?;
    Ok(path)
}

fn companion_path() -> io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not available"))?;
    Ok(PathBuf::from(base)
        .join("Packages")
        .join("Microsoft.YourPhone_8wekyb3d8bbwe")
        .join("LocalState")
        .join("StartMenu")
        .join("StartMenuCompanion.json"))
}

fn card(device_name: &str, level: u8, charging: bool) -> Value {
    let name = crate::protocol::sanitize_text(device_name, 80);
    let name = if name.is_empty() {
        "Android"
    } else {
        name.as_str()
    };
    let tooltip = if charging {
        format!("Battery {level}% remaining, charging")
    } else {
        format!("Battery {level}% remaining")
    };
    json!({
        "type": "AdaptiveCard",
        "version": "1.5",
        "speak": format!("{name} - Connected to your PC"),
        "body": [
            {"type": "TextBlock", "text": name},
            {"type": "TextBlock", "text": format!("{level}%"), "tooltip": tooltip}
        ]
    })
}

fn write_to(path: &Path, device_name: &str, level: u8, charging: bool) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec(&card(device_name, level, charging))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let temp = path.with_extension("json.lanlink.tmp");
    {
        let mut file = fs::File::create(&temp)?;
        file.write_all(&data)?;
        file.sync_all()?;
    }

    let source = wide_path(&temp);
    let destination = wide_path(path);
    let result = unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(io::Error::other(format!("MoveFileExW failed: {error}")));
    }
    Ok(())
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_has_batteryhub_fields() {
        let card = card("RMX3871", 84, true);
        assert_eq!(card["speak"], "RMX3871 - Connected to your PC");
        assert_eq!(card["body"][0]["text"], "RMX3871");
        assert_eq!(card["body"][1]["text"], "84%");
        assert_eq!(
            card["body"][1]["tooltip"],
            "Battery 84% remaining, charging"
        );
    }

    #[test]
    fn card_marks_discharging_phone() {
        let card = card("Phone", 12, false);
        assert_eq!(card["body"][1]["tooltip"], "Battery 12% remaining");
    }

    #[test]
    fn write_replaces_file_without_bom() {
        let dir = std::env::temp_dir().join(format!(
            "lanlink-companion-test-{}-{}",
            std::process::id(),
            crate::protocol::random_id()
        ));
        let path = dir.join("StartMenuCompanion.json");
        write_to(&path, "First", 20, false).unwrap();
        write_to(&path, "Second", 30, true).unwrap();

        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["body"][0]["text"], "Second");
        assert_eq!(value["body"][1]["text"], "30%");
        assert!(!path.with_extension("json.lanlink.tmp").exists());
        let _ = fs::remove_dir_all(dir);
    }
}
