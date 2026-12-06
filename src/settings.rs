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
    pub location: String,
    #[serde(default)]
    pub node_role: String, // "node", "storage", or "terminal"
    #[serde(default)]
    pub cluster_token: String,
    #[serde(default)]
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
        if !["node", "terminal", "storage"].contains(&self.node_role.as_str()) {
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

pub fn validate_block_device(dev: &str) -> Result<(), String> {
    if !dev.starts_with("/dev/")
        || dev.contains("..")
        || !dev
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_' || c == '-')
    {
        return Err(format!("Invalid block device path: {dev}"));
    }
    Ok(())
}

pub fn validate_disk_mount(mp: &str) -> Result<String, String> {
    let clean = mp.trim().trim_end_matches('/').to_string();
    if !clean.starts_with("/mnt/disks/")
        || clean.contains("..")
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_' || c == '-')
    {
        return Err("Mount path must be a safe path under /mnt/disks/".to_string());
    }
    Ok(clean)
}

pub fn sanitize_label(label: &str) -> String {
    let safe: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(16)
        .collect();
    if safe.is_empty() {
        "cyangrid_disk".to_string()
    } else {
        safe
    }
}

pub fn hdparm_spindown_code(minutes: u16) -> String {
    if minutes == 0 {
        "0".to_string()
    } else if minutes <= 20 {
        ((minutes * 12).clamp(1, 240)).to_string()
    } else {
        "241".to_string()
    }
}

/// Mounts all disks assigned role "pool" into `pool_mount_path` via mergerfs.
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

/// Rebuilds a failed SnapRAID data disk (e.g. "d1") from local parity.
pub fn run_snapraid_fix(disk_name: &str) -> Result<String, String> {
    let clean = disk_name.trim();
    if !clean.starts_with('d') || clean.len() < 2 || !clean[1..].chars().all(|c| c.is_ascii_digit()) {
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

pub fn format_drive_ext4(device: &str, label: &str) -> Result<String, String> {
    validate_block_device(device)?;
    let final_label = sanitize_label(label);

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
    let mp = validate_disk_mount(mount_path)?;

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

    let _ = Command::new("umount").arg(&mp).output();
    Ok(format!(
        "Evacuated {mp} into /mnt/cyangrid/cluster and unmounted safely."
    ))
}

fn output_stdout(out: &std::process::Output) -> Vec<u8> {
    if !out.stdout.is_empty() {
        out.stdout.clone()
    } else {
        out.stderr.clone()
    }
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
    let code = hdparm_spindown_code(minutes);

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
