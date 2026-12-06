use crate::protocol::{random_id, random_token};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairedPhone {
    pub device_id: String,
    pub device_name: String,
    pub token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "config_version")]
    pub version: u32,
    #[serde(default)]
    pub pc_id: String,
    #[serde(default)]
    pub pc_name: String,
    #[serde(default)]
    pub paired: Option<PairedPhone>,
    #[serde(default)]
    pub extension_token: String,
    /// Last registered extension ID; Chrome and Gecko IDs are both accepted.
    #[serde(default)]
    pub extension_id: Option<String>,
    #[serde(default)]
    pub selected_monitor_id: Option<String>,
    /// Publish the phone battery to the StartMenuCompanion card read by BatteryHub.
    #[serde(default = "export_battery_companion_default")]
    pub export_battery_companion: bool,
}

fn config_version() -> u32 {
    1
}

fn export_battery_companion_default() -> bool {
    true
}

impl Config {
    fn fresh() -> Self {
        let pc_name = std::env::var("COMPUTERNAME")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "Windows PC".to_string());
        Self {
            version: 1,
            pc_id: random_id(),
            pc_name,
            paired: None,
            extension_token: random_token(),
            extension_id: None,
            selected_monitor_id: None,
            export_battery_companion: true,
        }
    }

    fn normalize(&mut self) -> bool {
        let mut changed = false;
        if self.version == 0 {
            self.version = 1;
            changed = true;
        }
        if self.pc_id.trim().is_empty() {
            self.pc_id = random_id();
            changed = true;
        }
        if self.pc_name.trim().is_empty() {
            self.pc_name = "Windows PC".to_string();
            changed = true;
        }
        if self.extension_token.trim().is_empty() {
            self.extension_token = random_token();
            changed = true;
        }
        changed
    }
}

pub fn app_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("LanLink");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join("config.json")
}

pub fn load_or_create(dir: &Path) -> io::Result<Config> {
    let path = config_path(dir);
    let mut config = match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<Config>(&bytes) {
            Ok(config) => config,
            Err(error) => {
                crate::logging::error(&format!("config parse failed: {error}"));
                let backup = dir.join(format!("config.bad.{}.json", unix_seconds()));
                let _ = fs::rename(&path, backup);
                Config::fresh()
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Config::fresh(),
        Err(error) => return Err(error),
    };

    let changed = config.normalize();
    save(dir, &config)?;
    if changed {
        crate::logging::info("config normalized and saved");
    }
    Ok(config)
}

pub fn save(dir: &Path, config: &Config) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = config_path(dir);
    let tmp = dir.join("config.json.tmp");
    let data = serde_json::to_vec_pretty(config)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&data)?;
        file.sync_all()?;
    }

    // Не удаляем config.json перед заменой: MoveFileExW атомарно заменяет
    // существующий файл. При сбое старый конфиг остаётся целым.
    let source = wide_path(&tmp);
    let destination = wide_path(&path);
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| io::Error::other(format!("MoveFileExW failed: {error}")))
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_fills_missing_values() {
        let mut config = Config {
            version: 0,
            pc_id: String::new(),
            pc_name: String::new(),
            paired: None,
            extension_token: String::new(),
            extension_id: None,
            selected_monitor_id: None,
            export_battery_companion: true,
        };
        assert!(config.normalize());
        assert_eq!(config.version, 1);
        assert!(!config.pc_id.is_empty());
        assert!(!config.extension_token.is_empty());
    }

    #[test]
    fn battery_export_defaults_to_enabled_for_old_configs() {
        let config: Config = serde_json::from_str(
            r#"{"version":1,"pc_id":"pc","pc_name":"PC","paired":null,
                "extension_token":"token","extension_id":null,"selected_monitor_id":null}"#,
        )
        .unwrap();
        assert!(config.export_battery_companion);
    }

    #[test]
    fn save_atomically_replaces_existing_config() {
        let dir = std::env::temp_dir().join(format!(
            "lanlink-config-test-{}-{}",
            std::process::id(),
            unix_seconds()
        ));
        let mut config = Config::fresh();
        save(&dir, &config).unwrap();
        config.pc_name = "Updated PC".to_string();
        save(&dir, &config).unwrap();

        let bytes = fs::read(config_path(&dir)).unwrap();
        let loaded: Config = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(loaded.pc_name, "Updated PC");
        assert!(!dir.join("config.json.tmp").exists());
        let _ = fs::remove_dir_all(dir);
    }
}
