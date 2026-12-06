use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskAssignment {
    pub mount_path: String,
    pub role: String, // "pool", "parity", "cache", or "ignore"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CyanGridSettings {
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub node_role: String, // "node" or "terminal"
    #[serde(default)]
    pub cluster_token: String,
    #[serde(default)]
    pub github_repo: String, // e.g. "YourUser/CyanGrid"
    #[serde(default)]
    pub github_token: String, // Optional PAT (contents:read) for private repos
    pub resource_cap_pct: u8,
    pub task_port: u16,
    pub web_port: u16,
    pub default_cpu_end: u64,
    pub auto_install_rust: bool,
    pub hotkey_combo: String,
    pub pool_mount_path: String,
    pub cache_mount_path: String,
    pub merge_policy: String,
    #[serde(default)]
    pub disks: Vec<DiskAssignment>,
}

impl Default for CyanGridSettings {
    fn default() -> Self {
        Self {
            node_name: String::new(),
            node_role: "node".to_string(),
            cluster_token: String::new(),
            github_repo: String::new(),
            github_token: String::new(),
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
        self.resource_cap_pct = self.resource_cap_pct.clamp(10, 95);
        if self.node_role != "node" && self.node_role != "terminal" {
            self.node_role = "node".to_string();
        }
        if self.pool_mount_path.trim().is_empty() {
            self.pool_mount_path = "/mnt/cyangrid/pool".to_string();
        }
        if self.cache_mount_path.trim().is_empty() {
            self.cache_mount_path = "/mnt/cyangrid/cache".to_string();
        }
        if !["mfs", "epmfs", "ff"].contains(&self.merge_policy.as_str()) {
            self.merge_policy = "mfs".to_string();
        }
        for d in &mut self.disks {
            match d.role.as_str() {
                "pool" | "parity" | "cache" | "ignore" => {}
                _ => d.role = "ignore".to_string(),
            }
        }
        self
    }

    pub fn allowed_cpu_threads(&self, total_cores: usize) -> usize {
        ((total_cores * self.resource_cap_pct as usize) / 100).max(1)
    }

    pub fn allowed_ram_mb(&self, free_ram_mb: u64) -> u64 {
        (free_ram_mb * self.resource_cap_pct as u64) / 100
    }

    pub fn allowed_storage_mb(&self, free_storage_mb: u64) -> u64 {
        (free_storage_mb * self.resource_cap_pct as u64) / 100
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("CYANGRID_CONFIG_PATH") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("cyangrid-config.json")
}

pub fn load_settings() -> CyanGridSettings {
    let path = config_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(parsed) = serde_json::from_str::<CyanGridSettings>(&raw) {
            return parsed.normalized();
        }
    }
    let def = CyanGridSettings::default();
    let _ = save_settings(&def);
    def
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

/// Mounts all disks assigned role "pool" into `pool_mount_path` via mergerfs.
/// Parity and cache disks are strictly excluded.
pub fn mount_mergerfs_pool(settings: &CyanGridSettings) -> Result<String, String> {
    let clean = settings.clone().normalized();
    let branches: Vec<String> = clean
        .disks
        .iter()
        .filter(|d| d.role == "pool" && !d.mount_path.trim().is_empty())
        .map(|d| d.mount_path.trim().to_string())
        .collect();

    if branches.is_empty() {
        return Err("No disks assigned to 'pool' role.".to_string());
    }

    let _ = fs::create_dir_all(&clean.pool_mount_path);
    let _ = Command::new("fusermount3")
        .args(["-u", &clean.pool_mount_path])
        .output();

    let branch_arg = branches.join(":");
    // minfreespace=1G + moveonenospc=true keeps small vintage drives usable without mid-copy errors
    let opts = format!(
        "category.create={},minfreespace=1G,moveonenospc=true,allow_other,use_ino,ignorepponrename=true",
        clean.merge_policy
    );

    let out = Command::new("mergerfs")
        .args(["-o", &opts, &branch_arg, &clean.pool_mount_path])
        .output()
        .map_err(|e| format!("Failed to execute mergerfs: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "mergerfs failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    Ok(format!(
        "Mounted mergerfs pool at {} ({} branch(es), policy={})",
        clean.pool_mount_path,
        branches.len(),
        clean.merge_policy
    ))
}

/// Generates /etc/snapraid.conf from disks assigned "parity" and "pool" roles.
/// Uses blocksize 512 automatically on 32-bit systems to keep RAM usage low.
pub fn write_snapraid_config(settings: &CyanGridSettings) -> Result<String, String> {
    let clean = settings.clone().normalized();

    let parity_disks: Vec<String> = clean
        .disks
        .iter()
        .filter(|d| d.role == "parity" && !d.mount_path.trim().is_empty())
        .map(|d| d.mount_path.trim().trim_end_matches('/').to_string())
        .collect();

    let data_disks: Vec<String> = clean
        .disks
        .iter()
        .filter(|d| d.role == "pool" && !d.mount_path.trim().is_empty())
        .map(|d| d.mount_path.trim().trim_end_matches('/').to_string())
        .collect();

    if parity_disks.is_empty() {
        return Err("No disks assigned to 'parity' role; skipping /etc/snapraid.conf.".to_string());
    }
    if data_disks.is_empty() {
        return Err("No disks assigned to 'pool' role for SnapRAID data.".to_string());
    }

    let mut conf = String::from("# Auto-generated by CyanGrid — Designed by Cyan Tech\n\n");

    #[cfg(target_pointer_width = "32")]
    conf.push_str("blocksize 512\n\n");

    for (idx, p) in parity_disks.iter().enumerate() {
        let _ = fs::create_dir_all(p);
        if idx == 0 {
            conf.push_str(&format!("parity {p}/snapraid.parity\n"));
        } else {
            conf.push_str(&format!("{}-parity {p}/snapraid.{}-parity\n", idx + 1, idx + 1));
        }
    }
    conf.push('\n');

    let _ = fs::create_dir_all("/var/lib/cyangrid");
    conf.push_str("content /var/lib/cyangrid/snapraid.content\n");
    for d in &data_disks {
        let _ = fs::create_dir_all(d);
        conf.push_str(&format!("content {d}/snapraid.content\n"));
    }
    conf.push('\n');

    for (idx, d) in data_disks.iter().enumerate() {
        conf.push_str(&format!("data d{} {d}/\n", idx + 1));
    }
    conf.push('\n');

    conf.push_str("exclude *.unrecoverable\n");
    conf.push_str("exclude /tmp/\n");
    conf.push_str("exclude /lost+found/\n");
    conf.push_str("exclude *.!sync\n");
    conf.push_str("exclude .AppleDouble\n");
    conf.push_str("exclude ._AppleDouble\n");
    conf.push_str("exclude .DS_Store\n");

    fs::write("/etc/snapraid.conf", &conf)
        .map_err(|e| format!("Failed to write /etc/snapraid.conf: {e}"))?;

    Ok(format!(
        "Generated /etc/snapraid.conf ({} parity, {} data disk(s))",
        parity_disks.len(),
        data_disks.len()
    ))
}

/// Runs a SnapRAID command ("sync", "scrub", "status", "diff") on the local node.
pub fn run_snapraid_cmd(action: &str) -> Result<String, String> {
    let allowed = ["sync", "scrub", "status", "diff"];
    if !allowed.contains(&action) {
        return Err(format!("Unsupported SnapRAID action: {action}"));
    }

    let mut args = vec![action];
    if action == "scrub" {
        args.extend(["-p", "10", "-o", "7"]);
    }

    let output = Command::new("snapraid")
        .args(&args)
        .output()
        .map_err(|e| format!("Failed to run snapraid {action}: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        return Err(format!(
            "snapraid {action} failed: {} {}",
            stdout.trim(),
            stderr.trim()
        ));
    }

    Ok(format!("snapraid {action} completed:\n{}", stdout.trim()))
}
