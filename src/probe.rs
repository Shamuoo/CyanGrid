use crate::manifest::{DriveInfo, GpuCaps, NodeManifest};
use crate::settings::load_settings;
use std::collections::HashMap;
use std::net::UdpSocket;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use sysinfo::{Disks, System};
use uuid::Uuid;

static DRIVE_CACHE: OnceLock<Mutex<(Instant, Vec<DriveInfo>)>> = OnceLock::new();

pub fn detect_local_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

pub fn probe_eth_ifaces() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == "lo" {
                continue;
            }
            let oper = std::fs::read_to_string(format!("/sys/class/net/{name}/operstate"))
                .unwrap_or_default()
                .trim()
                .to_string();
            out.push(format!("{name}({oper})"));
        }
    }
    out
}

pub fn probe_gpus() -> Vec<GpuCaps> {
    let instance = wgpu::Instance::default();
    let mut gpus = Vec::new();
    let mut seen = Vec::new();

    for adapter in instance.enumerate_adapters(wgpu::Backends::all()) {
        let info = adapter.get_info();
        let key = format!("{}:{:?}", info.name, info.backend);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        gpus.push(GpuCaps {
            present: true,
            name: info.name,
            backend: format!("{:?}", info.backend),
        });
    }

    gpus
}

fn probe_smart_health(device: &str) -> (String, Option<i32>, Option<u64>, Option<u64>, bool) {
    let output = match Command::new("smartctl")
        .args(["--json", "-a", "-n", "standby", device])
        .output()
    {
        Ok(o) => o,
        Err(_) => return ("unknown".to_string(), None, None, None, false),
    };

    let json: serde_json::Value = match serde_json::from_slice(&output.stdout) {
        Ok(v) => v,
        Err(_) => return ("unknown".to_string(), None, None, None, false),
    };

    let temp_c = json
        .get("temperature")
        .and_then(|t| t.get("current"))
        .and_then(|v| v.as_i64())
        .map(|v| v as i32);

    let power_on_hours = json
        .get("power_on_time")
        .and_then(|p| p.get("hours"))
        .and_then(|v| v.as_u64());

    let passed = json
        .get("smart_status")
        .and_then(|s| s.get("passed"))
        .and_then(|v| v.as_bool());

    let mut health = match passed {
        Some(true) => "healthy".to_string(),
        Some(false) => "failing".to_string(),
        None => "unknown".to_string(),
    };

    let mut reallocated: Option<u64> = None;
    let mut bad_sectors = false;

    if let Some(table) = json
        .get("ata_smart_attributes")
        .and_then(|a| a.get("table"))
        .and_then(|t| t.as_array())
    {
        for attr in table {
            let id = attr.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let raw = attr
                .get("raw")
                .and_then(|r| r.get("value"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if id == 5 {
                reallocated = Some(raw);
            }
            if (id == 5 || id == 197 || id == 198) && raw > 0 {
                bad_sectors = true;
            }
        }
    }

    if health == "healthy" && (bad_sectors || temp_c.unwrap_or(0) >= 48) {
        health = "warning".to_string();
    }

    let aging = bad_sectors || power_on_hours.unwrap_or(0) >= 40_000;
    (health, temp_c, power_on_hours, reallocated, aging)
}

/// Probes all physical block devices via lsblk + smartctl (cached 60s).
pub fn collect_drives_cached() -> Vec<DriveInfo> {
    let cache = DRIVE_CACHE.get_or_init(|| {
        Mutex::new((Instant::now() - Duration::from_secs(120), Vec::new()))
    });

    if let Ok(guard) = cache.lock() {
        if guard.0.elapsed() < Duration::from_secs(60) {
            return guard.1.clone();
        }
    }

    let settings = load_settings();
    let role_map: HashMap<String, String> = settings
        .disks
        .iter()
        .map(|d| (d.mount_path.trim().to_string(), d.role.clone()))
        .collect();

    let disks_usage = Disks::new_with_refreshed_list();
    let mut usage_map: HashMap<String, u8> = HashMap::new();
    for d in disks_usage.list() {
        let total = d.total_space();
        if total > 0 {
            let used = total.saturating_sub(d.available_space());
            let pct = ((used as f64 / total as f64) * 100.0).round() as u8;
            usage_map.insert(d.mount_point().to_string_lossy().to_string(), pct.min(100));
        }
    }

    let mut result = Vec::new();
    if let Ok(out) = Command::new("lsblk")
        .args(["-J", "-b", "-o", "NAME,SIZE,MODEL,MOUNTPOINT,TYPE"])
        .output()
    {
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
            if let Some(devs) = json.get("blockdevices").and_then(|b| b.as_array()) {
                for dev in devs {
                    if dev.get("type").and_then(|t| t.as_str()) != Some("disk") {
                        continue;
                    }
                    let name = dev.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    if name.is_empty() || name.starts_with("loop") || name.starts_with("ram") {
                        continue;
                    }
                    let device = format!("/dev/{name}");
                    let size_bytes = dev.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
                    let size_gb = size_bytes / 1_000_000_000;
                    let model = dev
                        .get("model")
                        .and_then(|m| m.as_str())
                        .unwrap_or("Unknown Drive")
                        .trim()
                        .to_string();

                    let mut mount_path = dev
                        .get("mountpoint")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .to_string();
                    if mount_path.is_empty() {
                        if let Some(children) = dev.get("children").and_then(|c| c.as_array()) {
                            for ch in children {
                                if let Some(mp) = ch.get("mountpoint").and_then(|m| m.as_str()) {
                                    if !mp.is_empty() && mp != "[SWAP]" {
                                        mount_path = mp.to_string();
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    let role = role_map
                        .get(&mount_path)
                        .cloned()
                        .unwrap_or_else(|| "ignore".to_string());
                    let used_pct = usage_map.get(&mount_path).copied().unwrap_or(0);
                    let (health, temp_c, power_on_hours, reallocated_sectors, aging) =
                        probe_smart_health(&device);

                    result.push(DriveInfo {
                        device,
                        model,
                        size_gb,
                        used_pct,
                        mount_path,
                        role,
                        health,
                        temp_c,
                        power_on_hours,
                        reallocated_sectors,
                        aging,
                    });
                }
            }
        }
    }

    if let Ok(mut guard) = cache.lock() {
        *guard = (Instant::now(), result.clone());
    }
    result
}

pub fn collect_manifest(port: u16) -> NodeManifest {
    let mut sys = System::new_all();
    sys.refresh_all();

    let disks = Disks::new_with_refreshed_list();
    let mut storage_free_bytes: u64 = 0;
    let mut storage_total_bytes: u64 = 0;
    for d in disks.list() {
        if d.total_space() > 0 {
            storage_free_bytes += d.available_space();
            storage_total_bytes += d.total_space();
        }
    }

    let settings = load_settings();
    let ip = detect_local_ip();
    let gpus = probe_gpus();
    let primary_gpu = gpus.first().cloned().unwrap_or(GpuCaps {
        present: false,
        name: "None".to_string(),
        backend: "CPU-Only".to_string(),
    });

    let node_id = if !settings.node_name.trim().is_empty() {
        settings.node_name.trim().to_string()
    } else {
        format!("cyan-{}", &Uuid::new_v4().to_string()[..8])
    };

    NodeManifest {
        node_id,
        addr: format!("{ip}:{port}"),
        arch: std::env::consts::ARCH.to_string(),
        cpu_cores: sys.cpus().len().max(1),
        ram_free_mb: sys.available_memory() / 1024 / 1024,
        storage_free_mb: storage_free_bytes / 1024 / 1024,
        gpu: primary_gpu,
        gpus,
        cpu_usage_pct: sys.global_cpu_usage(),
        ram_total_mb: sys.total_memory() / 1024 / 1024,
        storage_total_mb: storage_total_bytes / 1024 / 1024,
        uptime_secs: System::uptime(),
        link_type: "local".to_string(),
        rtt_ms: Some(0),
        eth_ifaces: probe_eth_ifaces(),
        node_role: settings.node_role,
        drives: collect_drives_cached(),
        location: settings.location,
        draining: false,
    }
}

pub fn refresh_manifest_live(manifest: &mut NodeManifest) {
    let mut sys = System::new_all();
    sys.refresh_cpu_usage();
    sys.refresh_memory();

    let disks = Disks::new_with_refreshed_list();
    let mut storage_free_bytes: u64 = 0;
    let mut storage_total_bytes: u64 = 0;
    for d in disks.list() {
        if d.total_space() > 0 {
            storage_free_bytes += d.available_space();
            storage_total_bytes += d.total_space();
        }
    }

    let settings = load_settings();
    manifest.cpu_usage_pct = sys.global_cpu_usage();
    manifest.ram_free_mb = sys.available_memory() / 1024 / 1024;
    manifest.ram_total_mb = sys.total_memory() / 1024 / 1024;
    manifest.storage_free_mb = storage_free_bytes / 1024 / 1024;
    manifest.storage_total_mb = storage_total_bytes / 1024 / 1024;
    manifest.uptime_secs = System::uptime();
    manifest.eth_ifaces = probe_eth_ifaces();
    manifest.node_role = settings.node_role;
    manifest.drives = collect_drives_cached();
    manifest.location = settings.location;
}
