use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

pub const DEFAULT_CONFIG_FILE: &str = "cyangrid-config.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskAssignment {
    pub mount_path: String,
    pub role: String, // "pool", "cache", or "ignore"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CyanGridSettings {
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub node_role: String, // "node" (headless) or "terminal" (desktop)
    #[serde(default)]
    pub cluster_token: String,
    pub resource_cap_pct: u8,
    pub task_port: u16,
    pub web_port: u16,
    pub default_cpu_end: u64,
    pub auto_install_rust: bool,
    pub hotkey_combo: String,
    pub pool_mount_path: String,
    pub cache_mount_path: String,
    pub merge_policy: String,
    pub disks: Vec<DiskAssignment>,
}

impl Default for CyanGridSettings {
    fn default() -> Self {
        Self {
            node_name: String::new(),
            node_role: "node".to_string(),
            cluster_token: String::new(),
            resource_cap_pct: 90,
            task_port: 7421,
            web_port: 7422,
            default_cpu_end: 10_000_000,
            auto_install_rust: true,
            hotkey_combo: "Ctrl+Alt+S (or F2)".to_string(),
            pool_mount_path: "/mnt/cyangrid/pool".to_string(),
            cache_mount_path: "/mnt/cyangrid/cache".to_string(),
            merge_policy: "mfs".to_string(),
            disks: Vec::new(),
        }
    }
}

impl CyanGridSettings {
    pub fn normalized(mut self) -> Self {
        if self.node_role != "node" && self.node_role != "terminal" {
            self.node_role = "node".to_string();
        }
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
        if self.pool_mount_path.trim().is_empty() {
            self.pool_mount_path = "/mnt/cyangrid/pool".to_string();
        }
        if self.cache_mount_path.trim().is_empty() {
            self.cache_mount_path = "/mnt/cyangrid/cache".to_string();
        }
        if self.merge_policy.trim().is_empty() {
            self.merge_policy = "mfs".to_string();
        }
        for d in &mut self.disks {
            match d.role.as_str() {
                "pool" | "cache" | "ignore" => {}
                _ => d.role = "ignore".to_string(),
            }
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

pub fn mount_mergerfs_pool(settings: &CyanGridSettings) -> Result<String, String> {
    let clean = settings.clone().normalized();
    let pool_branches: Vec<String> = clean
        .disks
        .iter()
        .filter(|d| d.role == "pool" && !d.mount_path.trim().is_empty())
        .map(|d| d.mount_path.trim().to_string())
        .collect();

    if pool_branches.is_empty() {
        return Err("No disks assigned to 'pool' role yet.".to_string());
    }

    for branch in &pool_branches {
        let _ = fs::create_dir_all(branch);
    }
    let _ = fs::create_dir_all(&clean.pool_mount_path);
    let _ = fs::create_dir_all(&clean.cache_mount_path);

    let _ = Command::new("fusermount3")
        .args(["-u", &clean.pool_mount_path])
        .status();

    let branches_arg = pool_branches.join(":");
    let opts = format!("category.create={},allow_other", clean.merge_policy);

    let output = Command::new("mergerfs")
        .args(["-o", &opts, &branches_arg, &clean.pool_mount_path])
        .output()
        .map_err(|e| format!("Failed to execute mergerfs (install mergerfs + fuse3): {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("mergerfs mount failed: {}", stderr.trim()));
    }

    Ok(format!(
        "Mounted mergerfs pool ({}) -> {} [policy={}]",
        branches_arg, clean.pool_mount_path, clean.merge_policy
    ))
}
