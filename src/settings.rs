use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_CONFIG_FILE: &str = "cyangrid-config.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CyanGridSettings {
    pub resource_cap_pct: u8,
    pub task_port: u16,
    pub web_port: u16,
    pub default_cpu_end: u64,
    pub auto_install_rust: bool,
    pub hotkey_combo: String,
}

impl Default for CyanGridSettings {
    fn default() -> Self {
        Self {
            resource_cap_pct: 90,
            task_port: 7421,
            web_port: 7422,
            default_cpu_end: 10_000_000,
            auto_install_rust: true,
            hotkey_combo: "Ctrl+Alt+S (or F2)".to_string(),
        }
    }
}

impl CyanGridSettings {
    pub fn normalized(mut self) -> Self {
        if self.resource_cap_pct < 10 {
            self.resource_cap_pct = 10;
        } else if self.resource_cap_pct > 95 {
            self.resource_cap_pct = 95;
        }
        if self.task_port == 0 {
            self.task_port = 7421;
        }
        if self.web_port == 0 {
            self.web_port = 7422;
        }
        if self.default_cpu_end == 0 {
            self.default_cpu_end = 10_000_000;
        }
        if self.hotkey_combo.trim().is_empty() {
            self.hotkey_combo = "Ctrl+Alt+S (or F2)".to_string();
        }
        self
    }

    pub fn allowed_cpu_threads(&self, total_cores: usize) -> usize {
        let cores = total_cores.max(1);
        let pct = self.resource_cap_pct as usize;
        ((cores * pct) / 100).max(1)
    }

    pub fn allowed_ram_mb(&self, free_ram_mb: u64) -> u64 {
        (free_ram_mb.saturating_mul(self.resource_cap_pct as u64)) / 100
    }

    pub fn allowed_storage_mb(&self, free_storage_mb: u64) -> u64 {
        (free_storage_mb.saturating_mul(self.resource_cap_pct as u64)) / 100
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(custom) = std::env::var("CYANGRID_CONFIG_PATH") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    PathBuf::from(DEFAULT_CONFIG_FILE)
}

pub fn load_settings() -> CyanGridSettings {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str::<CyanGridSettings>(&raw)
            .unwrap_or_default()
            .normalized(),
        Err(_) => {
            let defaults = CyanGridSettings::default();
            let _ = save_settings(&defaults);
            defaults
        }
    }
}

pub fn save_settings(settings: &CyanGridSettings) -> Result<(), String> {
    let clean = settings.clone().normalized();
    let path = config_path();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let json = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("Failed to serialize settings: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}
