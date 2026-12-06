use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskAssignment {
    pub mount_path: String,
    pub role: String, // "pool", "parity", "cache", "ignore"
}

fn default_github_repo() -> String {
    "Shamuoo/CyanGrid".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CyanGridSettings {
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub node_role: String, // "node", "terminal", "storage"
    #[serde(default)]
    pub cluster_token: String,
    #[serde(default = "default_github_repo")]
    pub github_repo: String,
    #[serde(default)]
    pub github_token: String,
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
            location: String::new(),
            node_role: "node".to_string(),
            cluster_token: String::new(),
            github_repo: default_github_repo(),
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
        if self.pool_mount_path.trim().is_empty() {
            self.pool_mount_path = "/mnt/cyangrid/pool".to_string();
        }
        if self.cache_mount_path.trim().is_empty() {
            self.cache_mount_path = "/mnt/cyangrid/cache".to_string();
        }
        if self.merge_policy.trim().is_empty() {
            self.merge_policy = "mfs".to_string();
        }
        if self.github_repo.trim().is_empty() {
            self.github_repo = default_github_repo();
        }
        if !["node", "terminal", "storage"].contains(&self.node_role.as_str()) {
            self.node_role = "node".to_string();
        }
        self
    }

    pub fn allowed_cpu_threads(&self, total_cores: usize) -> usize {
        let cap = self.resource_cap_pct.clamp(10, 95) as usize;
        ((total_cores.max(1) * cap) / 100).max(1)
    }

    pub fn allowed_ram_mb(&self, free_ram_mb: u64) -> u64 {
        (free_ram_mb * self.resource_cap_pct.clamp(10, 95) as u64) / 100
    }

    pub fn allowed_storage_mb(&self, free_storage_mb: u64) -> u64 {
        (free_storage_mb * self.resource_cap_pct.clamp(10, 95) as u64) / 100
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("CYANGRID_CONFIG_PATH") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let etc_path = PathBuf::from("/etc/cyangrid/cyangrid-config.json");
    if etc_path.exists() {
        return etc_path;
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

pub fn save_settings(cfg: &CyanGridSettings) -> Result<(), String> {
    let clean = cfg.clone().normalized();
    let path = config_path();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create config directory: {e}"))?;
        }
    }
    let json = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("Failed to serialize settings: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

pub fn mount_mergerfs_pool(cfg: &CyanGridSettings) -> Result<String, String> {
    let pool_branches: Vec<String> = cfg
        .disks
        .iter()
        .filter(|d| d.role == "pool" && !d.mount_path.trim().is_empty())
        .map(|d| d.mount_path.trim().to_string())
        .collect();

    if pool_branches.is_empty() {
        return Err("No disks assigned to role 'pool'".to_string());
    }

    let _ = fs::create_dir_all(&cfg.pool_mount_path);
    let _ = Command::new("fusermount3")
        .args(["-u", &cfg.pool_mount_path])
        .output();

    let branches_arg = pool_branches.join(":");
    let opts = format!(
        "category.create={},allow_other,use_ino,minfreespace=1G,moveonenospc=true",
        cfg.merge_policy
    );

    let out = Command::new("mergerfs")
        .args(["-o", &opts, &branches_arg, &cfg.pool_mount_path])
        .output()
        .map_err(|e| format!("Failed to run mergerfs: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "mergerfs failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    Ok(format!(
        "Mounted mergerfs pool ({} disk(s)) at {}",
        pool_branches.len(),
        cfg.pool_mount_path
    ))
}

pub fn write_snapraid_config(cfg: &CyanGridSettings) -> Result<String, String> {
    let parity_disks: Vec<String> = cfg
        .disks
        .iter()
        .filter(|d| d.role == "parity" && !d.mount_path.trim().is_empty())
        .map(|d| d.mount_path.trim().trim_end_matches('/').to_string())
        .collect();

    let data_disks: Vec<String> = cfg
        .disks
        .iter()
        .filter(|d| d.role == "pool" && !d.mount_path.trim().is_empty())
        .map(|d| d.mount_path.trim().trim_end_matches('/').to_string())
        .collect();

    if parity_disks.is_empty() || data_disks.is_empty() {
        return Err("SnapRAID requires at least 1 parity disk and 1 pool disk".to_string());
    }

    let mut conf = String::from("# Auto-generated by CyanGrid\n");
    for (idx, p) in parity_disks.iter().enumerate() {
        if idx == 0 {
            conf.push_str(&format!("parity {p}/snapraid.parity\n"));
        } else {
            conf.push_str(&format!("{}-parity {p}/snapraid.{}-parity\n", idx + 1, idx + 1));
        }
    }

    conf.push_str("content /var/lib/cyangrid/snapraid.content\n");
    for (idx, d) in data_disks.iter().enumerate() {
        conf.push_str(&format!("content {d}/snapraid.content\n"));
        conf.push_str(&format!("data d{} {d}/\n", idx + 1));
    }

    // Use larger 512 KiB blocksize on 32-bit nodes to stay well within low RAM limits
    if cfg!(target_pointer_width = "32") {
        conf.push_str("blocksize 512\n");
    }

    conf.push_str("exclude *.unrecoverable\nexclude /tmp/\nexclude /lost+found/\nexclude .RecycleBin/\n");

    let _ = fs::create_dir_all("/var/lib/cyangrid");
    fs::write("/etc/snapraid.conf", conf)
        .map_err(|e| format!("Failed to write /etc/snapraid.conf: {e}"))?;

    Ok(format!(
        "Wrote /etc/snapraid.conf ({} parity, {} data)",
        parity_disks.len(),
        data_disks.len()
    ))
}

pub fn run_snapraid_cmd(subcmd: &str) -> Result<String, String> {
    if !["sync", "status", "scrub", "diff"].contains(&subcmd) {
        return Err(format!("Unsupported snapraid command: {subcmd}"));
    }
    let out = Command::new("snapraid")
        .arg(subcmd)
        .output()
        .map_err(|e| format!("Failed to run snapraid {subcmd}: {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!(
            "snapraid {subcmd} failed: {} {}",
            stdout.trim(),
            stderr.trim()
        ));
    }
    Ok(stdout.trim().to_string())
}

pub fn run_snapraid_fix(disk_name: &str) -> Result<String, String> {
    let clean = disk_name.trim();
    if !clean.starts_with('d') || !clean[1..].chars().all(|c| c.is_ascii_digit()) {
        return Err("Disk name must be a SnapRAID data ID like 'd1' or 'd2'".to_string());
    }

    let _ = fs::create_dir_all("/var/lib/cyangrid");
    let out = Command::new("snapraid")
        .args(["-d", clean, "-l", "/var/lib/cyangrid/fix.log", "fix"])
        .output()
        .map_err(|e| format!("Failed to run snapraid fix: {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!(
            "snapraid fix {clean} failed: {} {}",
            stdout.trim(),
            stderr.trim()
        ));
    }
    Ok(format!("snapraid fix {clean} completed:\n{}", stdout.trim()))
}

fn validate_block_device(dev: &str) -> Result<(), String> {
    if !dev.starts_with("/dev/") || dev.contains("..") || dev.contains(' ') {
        return Err(format!("Invalid block device path: {dev}"));
    }
    Ok(())
}

fn output_stdout(out: &std::process::Output) -> Vec<u8> {
    if !out.stdout.is_empty() {
        out.stdout.clone()
    } else {
        out.stderr.clone()
    }
}

pub fn format_drive_ext4(device: &str, label: &str) -> Result<String, String> {
    validate_block_device(device)?;
    let safe_label: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(16)
        .collect();
    let final_label = if safe_label.is_empty() {
        "cyangrid_disk".to_string()
    } else {
        safe_label
    };

    let out = Command::new("mkfs.ext4")
        .args(["-F", "-L", &final_label, device])
        .output()
        .map_err(|e| format!("Failed to run mkfs.ext4: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "mkfs.ext4 failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let _ = Command::new("/usr/local/bin/cyangrid-automount").output();
    Ok(format!(
        "Formatted {device} as ext4 (label={final_label}) and mounted under /mnt/disks/"
    ))
}

pub fn evacuate_drive(mount_path: &str) -> Result<String, String> {
    let mp = mount_path.trim().trim_end_matches('/');
    if !mp.starts_with("/mnt/disks/") {
        return Err("Evacuate only allows drives mounted under /mnt/disks/".to_string());
    }

    let out = Command::new("rsync")
        .args([
            "-aHAX",
            "--remove-source-files",
            &format!("{mp}/"),
            "/mnt/cyangrid/cluster/",
        ])
        .output()
        .map_err(|e| format!("Failed to run rsync evacuation: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "Evacuation rsync failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let _ = Command::new("umount").arg(mp).output();
    Ok(format!(
        "Evacuated {mp} into /mnt/cyangrid/cluster and unmounted safely."
    ))
}

pub fn run_smart_test(device: &str, mode: &str) -> Result<String, String> {
    validate_block_device(device)?;
    if mode != "short" && mode != "long" {
        return Err("SMART test mode must be 'short' or 'long'".to_string());
    }
    let out = Command::new("smartctl")
        .args(["-t", mode, device])
        .output()
        .map_err(|e| format!("Failed to run smartctl: {e}"))?;

    let raw = output_stdout(&out);
    let stdout = String::from_utf8_lossy(&raw);
    Ok(format!(
        "Started SMART {mode} test on {device}:\n{}",
        stdout.trim()
    ))
}

pub fn set_disk_spindown(device: &str, minutes: u16) -> Result<String, String> {
    validate_block_device(device)?;
    let code = if minutes == 0 {
        "0".to_string()
    } else if minutes <= 20 {
        ((minutes * 12).clamp(1, 240)).to_string()
    } else {
        "241".to_string()
    };

    let out = Command::new("hdparm")
        .args(["-S", &code, device])
        .output()
        .map_err(|e| format!("Failed to run hdparm: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "hdparm failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(format!(
        "Set idle spin-down on {device} to {minutes} min (hdparm -S {code})"
    ))
}
