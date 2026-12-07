use crate::manifest::{ComputeTask, JobRecord, NodeManifest, TaskKind};
use crate::settings::{
    load_settings, mount_mergerfs_pool, run_snapraid_cmd, save_settings, write_snapraid_config,
    CyanGridSettings,
};
use crate::worker::{
    execute_task_local, fetch_peer_manifest, pick_least_busy_node, send_task_to_peer,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

#[derive(Deserialize)]
struct TaskRequest {
    kind: String,
    target: String, // "weighted", "auto", "all"
    cmd: Option<String>,
    work_dir: Option<String>,
    end: Option<u64>,
}

#[derive(Deserialize)]
struct PowerRequest {
    target_addr: String,
    action: String, // "reboot", "shutdown", "forget"
    node_id: Option<String>,
}

#[derive(Deserialize)]
struct DrainRequest {
    target_addr: String,
    drain: bool,
}

#[derive(Deserialize)]
struct DockerActionRequest {
    target_addr: String,
    container: String,
    action: String, // "start", "stop", "restart", "logs", "rm"
}

#[derive(Deserialize)]
struct DockerDeployRequest {
    target_addr: String,
    template: String,
}

#[derive(Deserialize)]
struct PluginInstallRequest {
    target_addr: String,
    plugin_id: Option<String>,
    custom_url: Option<String>,
}

#[derive(Deserialize)]
struct PluginUninstallRequest {
    target_addr: String,
    plugin_id: String,
}

#[derive(Deserialize)]
struct RemoteDriveActionRequest {
    target_addr: String,
    device: String, // e.g. "/dev/sda"
    action: String, // "smart-short", "smart-long", "spindown"
}

#[derive(Deserialize)]
struct DriveLifecycleRequest {
    target_addr: String,
    action: String, // "format", "evacuate", "rebuild", "balance"
    arg1: Option<String>,
    arg2: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WolNode {
    node_id: String,
    mac: String,
    last_ip: String,
}

#[derive(Deserialize)]
struct WolWakeRequest {
    mac: String,
}

#[derive(Serialize)]
struct FileEntry {
    name: String,
    rel_path: String,
    is_dir: bool,
    size_bytes: u64,
}

fn push_log(logs: &Arc<Mutex<Vec<String>>>, msg: String) {
    if let Ok(mut g) = logs.lock() {
        g.push(msg);
        if g.len() > 80 {
            let excess = g.len() - 80;
            g.drain(0..excess);
        }
    }
}

fn is_safe_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn is_safe_url(u: &str) -> bool {
    (u.starts_with("https://") || u.starts_with("http://"))
        && u.len() <= 512
        && !u.chars().any(|c| {
            c.is_whitespace()
                || matches!(c, ';' | '&' | '|' | '`' | '$' | '\'' | '"' | '<' | '>' | '\\')
        })
}

fn is_safe_device_path(dev: &str) -> bool {
    dev.starts_with("/dev/")
        && dev.len() <= 32
        && dev[5..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_safe_mount_path(path: &str) -> bool {
    path.starts_with("/mnt/")
        && !path.contains("..")
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_' || c == '-' || c == '.')
}

fn url_decode(input: &str) -> String {
    let mut out = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn query_param(raw_path: &str, key: &str) -> Option<String> {
    let query = raw_path.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn cluster_browse_root() -> PathBuf {
    let cluster = PathBuf::from("/mnt/cyangrid/cluster");
    if cluster.exists() {
        return cluster;
    }
    let pool = PathBuf::from("/mnt/cyangrid/pool");
    if pool.exists() {
        return pool;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

fn resolve_safe_cluster_path(rel: &str) -> Result<(PathBuf, PathBuf), String> {
    let root = fs::canonicalize(cluster_browse_root())
        .map_err(|e| format!("Cluster root unavailable: {e}"))?;
    let clean_rel = rel.trim_start_matches('/');
    let joined = if clean_rel.is_empty() {
        root.clone()
    } else {
        root.join(clean_rel)
    };
    let canon = fs::canonicalize(&joined).map_err(|e| format!("Path not found: {e}"))?;
    if !canon.starts_with(&root) {
        return Err("Access denied: path outside cluster root".to_string());
    }
    Ok((root, canon))
}

fn wol_store_path() -> &'static str {
    if Path::new("/etc/cyangrid").exists() {
        "/etc/cyangrid/wol-nodes.json"
    } else {
        "wol-nodes.json"
    }
}

fn jobs_store_path() -> &'static str {
    if Path::new("/etc/cyangrid").exists() {
        "/etc/cyangrid/jobs-history.json"
    } else {
        "jobs-history.json"
    }
}

fn load_jobs() -> Vec<JobRecord> {
    fs::read_to_string(jobs_store_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<JobRecord>>(&s).ok())
        .unwrap_or_default()
}

fn save_jobs(jobs: &[JobRecord]) {
    let path = jobs_store_path();
    if let Some(parent) = Path::new(path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(jobs) {
        let _ = fs::write(path, json);
    }
}

fn upsert_job(jobs_ref: &Arc<Mutex<Vec<JobRecord>>>, record: JobRecord) {
    if let Ok(mut list) = jobs_ref.lock() {
        if let Some(existing) = list.iter_mut().find(|j| j.job_id == record.job_id) {
            *existing = record;
        } else {
            list.insert(0, record);
            if list.len() > 40 {
                list.truncate(40);
            }
        }
        save_jobs(&list);
    }
}

fn load_wol_nodes() -> Vec<WolNode> {
    let path = wol_store_path();
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<WolNode>>(&s).ok())
        .unwrap_or_default()
}

fn save_wol_nodes(nodes: &[WolNode]) -> Result<(), String> {
    let path = wol_store_path();
    if let Some(parent) = Path::new(path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(nodes).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

fn parse_mac(mac: &str) -> Result<[u8; 6], String> {
    let parts: Vec<&str> = mac.trim().split(|c| c == ':' || c == '-').collect();
    if parts.len() != 6 {
        return Err("MAC must have 6 hex octets (e.g. AA:BB:CC:DD:EE:FF)".to_string());
    }
    let mut bytes = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        bytes[i] = u8::from_str_radix(p, 16)
            .map_err(|_| format!("Invalid hex octet in MAC: {p}"))?;
    }
    Ok(bytes)
}

fn send_wol_magic_packet(mac: &str) -> Result<String, String> {
    let mac_bytes = parse_mac(mac)?;
    let mut packet = [0u8; 102];
    for b in &mut packet[0..6] {
        *b = 0xFF;
    }
    for i in 0..16 {
        let offset = 6 + i * 6;
        packet[offset..offset + 6].copy_from_slice(&mac_bytes);
    }

    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("UDP bind failed: {e}"))?;
    socket
        .set_broadcast(true)
        .map_err(|e| format!("UDP set_broadcast failed: {e}"))?;
    socket
        .send_to(&packet, "255.255.255.255:9")
        .map_err(|e| format!("Failed to send WoL packet: {e}"))?;

    Ok(format!(
        "Sent Wake-on-LAN magic packet to {}",
        mac.to_uppercase()
    ))
}

fn lookup_arp_mac(ip: &str) -> Option<String> {
    let content = fs::read_to_string("/proc/net/arp").ok()?;
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 && cols[0] == ip && cols[3] != "00:00:00:00:00:00" {
            return Some(cols[3].to_uppercase());
        }
    }
    None
}

fn upsert_wol_node(node_id: String, mac: String, last_ip: String) {
    let clean_mac = mac.trim().to_uppercase();
    if parse_mac(&clean_mac).is_err() {
        return;
    }
    let mut list = load_wol_nodes();
    list.retain(|n| n.mac.to_uppercase() != clean_mac && n.node_id != node_id);
    list.push(WolNode {
        node_id,
        mac: clean_mac,
        last_ip,
    });
    let _ = save_wol_nodes(&list);
}

fn compute_node_weight(n: &NodeManifest) -> f64 {
    let arch_w: f64 = match n.arch.as_str() {
        "x86_64" | "amd64" => 10.0,
        "aarch64" | "arm64" => 7.0,
        _ => 2.0,
    };
    let role_w: f64 = if n.node_role == "terminal" { 0.7 } else { 1.0 };
    let idle_f: f64 = ((100.0 - (n.cpu_usage_pct as f64).clamp(0.0, 95.0)).max(10.0)) / 100.0;
    ((n.cpu_cores.max(1) as f64) * arch_w * role_w * idle_f).max(1.0)
}

fn plugin_catalog_json() -> String {
    serde_json::json!([
        {
            "id": "arm-ripper",
            "name": "Automatic Ripping Machine (ARM)",
            "category": "Media & Disc",
            "arch": "amd64 / arm64",
            "port": 8080,
            "capability": "optical_ripper",
            "description": "Auto-passes /dev/sr* & /dev/sg* optical drives into ARM and saves ripped Blu-ray/DVD/CD media straight to /mnt/cyangrid/cluster/media/ripped."
        },
        {
            "id": "jellyfin",
            "name": "Jellyfin Media Server",
            "category": "Media & Disc",
            "arch": "amd64 / arm64",
            "port": 8096,
            "capability": "media_server",
            "description": "Streams your unified /mnt/cyangrid/cluster/media library with automatic /dev/dri GPU hardware transcoding when available."
        },
        {
            "id": "v4l2-nvr",
            "name": "Capture & RF NVR Bridge (V4L2/FFmpeg)",
            "category": "Hardware & Capture",
            "arch": "All (incl. i386)",
            "port": 0,
            "capability": "rf_nvr",
            "description": "Native Linux V4L2 + FFmpeg toolkit for old PCI/USB capture cards and RF NVR tuners (/dev/video*). Runs cleanly on 32-bit nodes."
        },
        {
            "id": "usbip-host",
            "name": "USB/IP Hardware Sharer",
            "category": "Hardware & Capture",
            "arch": "All (incl. i386)",
            "port": 3240,
            "capability": "usbip_host",
            "description": "Shares USB peripherals (Coral TPUs, SDRs, serial adapters, optical/capture dongles) from this node to other CyanGrid nodes over LAN."
        },
        {
            "id": "searxng",
            "name": "SearXNG Local Search Engine",
            "category": "AI & Search",
            "arch": "amd64 / arm64",
            "port": 8085,
            "capability": "local_search",
            "description": "Self-hosted search engine on :8085 that plugs directly into CyanGrid's Hardware Inventory for resolving unknown PCI/USB component IDs."
        },
        {
            "id": "ollama",
            "name": "Ollama Local AI",
            "category": "AI & Search",
            "arch": "amd64 / arm64",
            "port": 11434,
            "capability": "local_ai",
            "description": "Runs local LLMs on this node while storing shared GGUF model weights in /mnt/cyangrid/cluster/models."
        },
        {
            "id": "homeassistant",
            "name": "Home Assistant",
            "category": "Smart Home & Sync",
            "arch": "amd64 / arm64",
            "port": 8123,
            "capability": "smart_home",
            "description": "Full local smart-home automation hub with host networking and local SSD config storage."
        },
        {
            "id": "syncthing",
            "name": "Syncthing File Sync",
            "category": "Smart Home & Sync",
            "arch": "amd64 / arm64",
            "port": 8384,
            "capability": "file_sync",
            "description": "Continuous encrypted folder sync between phones, laptops, and /mnt/cyangrid/cluster/sync."
        }
    ])
    .to_string()
}

async fn run_shell_on_target(
    target_addr: &str,
    cmd: String,
    local_ref: &Arc<Mutex<NodeManifest>>,
) -> Result<String, String> {
    let local_addr = local_ref.lock().unwrap().addr.clone();
    let task = ComputeTask {
        task_id: format!("ctl-{}", &Uuid::new_v4().to_string()[..8]),
        kind: TaskKind::ShellCommand {
            cmd,
            work_dir: None,
        },
        token: None,
    };

    if target_addr == local_addr || target_addr == "local" {
        let lr = execute_task_local(task, local_ref);
        Ok(lr.output.unwrap_or_default())
    } else {
        let pr = send_task_to_peer(target_addr, &task).await?;
        Ok(pr.output.unwrap_or_default())
    }
}

const SETTINGS_HTML: &str = r##"<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>CyanGrid — Node Settings</title>
  <style>
    body { font-family: system-ui, sans-serif; background: #0b1120; color: #e2e8f0; margin: 0; padding: 20px; max-width: 680px; margin-inline: auto; }
    h1 { color: #38bdf8; margin-top: 0; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 18px; margin-bottom: 16px; }
    label { display: block; font-size: 0.85rem; color: #94a3b8; margin-top: 12px; margin-bottom: 4px; }
    input, select { width: 100%; box-sizing: border-box; background: #0f172a; color: #e2e8f0; border: 1px solid #334155; border-radius: 6px; padding: 9px 10px; }
    button { margin-top: 16px; background: #0284c7; color: #fff; border: none; border-radius: 6px; padding: 10px 16px; font-weight: 600; cursor: pointer; }
    button:hover { background: #0369a1; }
    a { color: #38bdf8; text-decoration: none; font-weight: 600; }
    footer { margin-top: 28px; padding-top: 12px; border-top: 1px solid #1e293b; color: #64748b; font-size: 0.78rem; text-align: right; }
  </style>
</head>
<body>
  <div style="margin-bottom:12px;"><a href="/">← Back to Cluster Console</a></div>
  <h1>Node Settings</h1>
  <div class="card">
    <label>Node Name (blank = hostname)</label>
    <input id="node_name" type="text" placeholder="e.g. garage-nas-01" />

    <label>Physical Location / Rack Tag</label>
    <input id="location" type="text" placeholder="e.g. Garage Rack, Desk, Living Room" />

    <label>Node Role</label>
    <select id="node_role">
      <option value="node">Node OS (Headless Compute & Storage — Priority Worker)</option>
      <option value="terminal">Terminal OS (Desktop Workstation — Overflow Worker)</option>
      <option value="storage">Storage Only (Vintage NAS — Drives & SnapRAID Only)</option>
    </select>

    <label>Resource Cap % (CPU / RAM ceiling: 90% Node, 70% Terminal)</label>
    <input id="resource_cap_pct" type="number" min="10" max="100" />

    <label>mergerfs Storage Policy</label>
    <select id="merge_policy">
      <option value="mfs">mfs (Most Free Space — Recommended)</option>
      <option value="epmfs">epmfs (Existing Path, Most Free Space)</option>
      <option value="ff">ff (First Found)</option>
    </select>

    <label>Cluster Token (optional shared secret)</label>
    <input id="cluster_token" type="password" placeholder="Leave blank for open LAN" />

    <label>GitHub OTA Repo (owner/repo)</label>
    <input id="github_repo" type="text" placeholder="Shamuoo/CyanGrid" />

    <label>GitHub Token (optional, for private repos)</label>
    <input id="github_token" type="password" placeholder="Optional" />

    <button onclick="save()">Save Settings</button>
    <span id="msg" style="margin-left:12px;color:#34d399;font-size:0.88rem;"></span>
  </div>
  <footer>Designed by Cyan Tech</footer>

  <script>
    let cfg = {};
    async function load() {
      const r = await fetch('/api/settings');
      cfg = await r.json();
      document.getElementById('node_name').value = cfg.node_name || '';
      document.getElementById('location').value = cfg.location || '';
      document.getElementById('node_role').value = cfg.node_role || 'node';
      document.getElementById('resource_cap_pct').value = cfg.resource_cap_pct ?? 90;
      document.getElementById('merge_policy').value = cfg.merge_policy || 'mfs';
      document.getElementById('cluster_token').value = cfg.cluster_token || '';
      document.getElementById('github_repo').value = cfg.github_repo || '';
      document.getElementById('github_token').value = cfg.github_token || '';
    }
    async function save() {
      cfg.node_name = document.getElementById('node_name').value.trim();
      cfg.location = document.getElementById('location').value.trim();
      cfg.node_role = document.getElementById('node_role').value;
      cfg.resource_cap_pct = Number(document.getElementById('resource_cap_pct').value || 90);
      cfg.merge_policy = document.getElementById('merge_policy').value;
      cfg.cluster_token = document.getElementById('cluster_token').value.trim();
      cfg.github_repo = document.getElementById('github_repo').value.trim();
      cfg.github_token = document.getElementById('github_token').value.trim();
      const r = await fetch('/api/settings', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(cfg)
      });
      document.getElementById('msg').textContent = await r.text();
    }
    load();
  </script>
</body>
</html>"##;

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>CyanGrid — Cluster & Storage Console</title>
  <style>
    body { font-family: system-ui, sans-serif; background: #0b1120; color: #e2e8f0; margin: 0; padding: 20px; }
    h1 { color: #38bdf8; margin: 0; }
    h2 { color: #e2e8f0; font-size: 1.05rem; margin-top: 0; }
    .topbar { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 12px; margin-bottom: 14px; }
    .layout-bar { display: flex; flex-wrap: wrap; gap: 10px; background: #1e293b; border: 1px solid #334155; border-radius: 8px; padding: 8px 12px; margin-bottom: 16px; font-size: 0.82rem; color: #94a3b8; align-items: center; }
    .layout-bar label { display: inline-flex; align-items: center; gap: 4px; cursor: pointer; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 14px; margin-bottom: 18px; }
    .store-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(270px, 1fr)); gap: 12px; margin-top: 12px; margin-bottom: 16px; }
    .store-item { background: #0f172a; border: 1px solid #334155; border-radius: 8px; padding: 12px; display: flex; flex-direction: column; justify-content: space-between; gap: 8px; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 16px; margin-bottom: 18px; }
    .big { font-size: 1.5rem; font-weight: 700; color: #38bdf8; }
    .row { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; align-items: center; }
    input, select, button { background: #0f172a; color: #e2e8f0; border: 1px solid #334155; border-radius: 6px; padding: 7px 10px; }
    button { background: #0284c7; border-color: #0284c7; cursor: pointer; font-weight: 600; }
    button:hover { background: #0369a1; }
    .btn-sm { padding: 4px 8px; font-size: 0.76rem; }
    .btn-warn { background: #b45309; border-color: #b45309; }
    .btn-warn:hover { background: #92400e; }
    .btn-danger { background: #b91c1c; border-color: #b91c1c; }
    .btn-danger:hover { background: #991b1b; }
    .btn-ok { background: #0f766e; border-color: #0f766e; }
    .btn-ok:hover { background: #115e59; }
    .btn-ghost { background: #0f172a; border-color: #475569; color: #cbd5e1; }
    .btn-ghost:hover { background: #1e293b; }
    table { width: 100%; border-collapse: collapse; font-size: 0.88rem; }
    th, td { text-align: left; padding: 8px; border-bottom: 1px solid #334155; }
    pre { background: #0f172a; padding: 10px; border-radius: 6px; max-height: 220px; overflow: auto; font-size: 0.82rem; }
    .badge { display: inline-block; padding: 2px 7px; border-radius: 999px; font-size: 0.72rem; font-weight: 700; text-transform: uppercase; }
    .badge-up { background: #064e3b; color: #34d399; }
    .badge-down { background: #450a0a; color: #f87171; }
    .badge-warn { background: #78350f; color: #fde68a; }
    .badge-loc { background: #1e3a8a; color: #93c5fd; margin-left: 5px; }
    a { color: #38bdf8; text-decoration: none; }
    footer { margin-top: 28px; padding-top: 12px; border-top: 1px solid #1e293b; color: #64748b; font-size: 0.78rem; text-align: right; }
  </style>
</head>
<body>
  <div class="topbar">
    <h1>CyanGrid Cluster Console</h1>
    <div class="row" style="margin:0;">
      <a href="/settings" style="background:#1e293b;border:1px solid #334155;padding:7px 12px;border-radius:6px;font-weight:600;">⚙ Node Settings</a>
    </div>
  </div>

  <div class="layout-bar">
    <strong style="color:#e2e8f0;">Widgets:</strong>
    <label><input type="checkbox" checked onchange="toggleCard('sec-nodes', this.checked)" id="chk-sec-nodes" /> Devices</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-plugins', this.checked)" id="chk-sec-plugins" /> Plugin App Store</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-jobs', this.checked)" id="chk-sec-jobs" /> Jobs & Scheduler</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-drives', this.checked)" id="chk-sec-drives" /> Drive Lifecycle</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-hw', this.checked)" id="chk-sec-hw" /> Hardware Inventory</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-wol', this.checked)" id="chk-sec-wol" /> Wake-on-LAN</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-docker', this.checked)" id="chk-sec-docker" /> Docker</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-files', this.checked)" id="chk-sec-files" /> File Browser</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-pool', this.checked)" id="chk-sec-pool" /> Storage Pool</label>
    <label><input type="checkbox" checked onchange="toggleCard('sec-logs', this.checked)" id="chk-sec-logs" /> Logs</label>
  </div>

  <div class="grid">
    <div class="card"><div>Total Nodes</div><div class="big" id="tot-nodes">1</div></div>
    <div class="card"><div>Combined CPU Cores</div><div class="big" id="tot-cores">0</div></div>
    <div class="card"><div>Combined Free RAM</div><div class="big" id="tot-ram">0 MB</div></div>
    <div class="card"><div>Combined Free Storage</div><div class="big" id="tot-storage">0 GB</div></div>
  </div>

  <div class="card" id="sec-nodes">
    <h2>Connected Devices, Drain & Power Controls</h2>
    <div class="row">
      <input id="peer-addr" type="text" placeholder="Peer IP:7421 (e.g. 192.168.1.41:7421)" style="width:260px" />
      <button onclick="linkPeer()">Link Peer</button>
      <button onclick="clearPeers()" class="btn-ghost">Clear Peers</button>
      <button onclick="updateCluster()" class="btn-ok">Update All Nodes (GitHub)</button>
    </div>
    <table>
      <thead>
        <tr>
          <th>Node / Location</th><th>Role / State</th><th>Arch</th><th>Link / Ping</th>
          <th>CPU</th><th>RAM Free</th><th>Storage Free</th><th>Power / Lifecycle</th>
        </tr>
      </thead>
      <tbody id="nodes-body"></tbody>
    </table>
  </div>

  <div class="card" id="sec-plugins">
    <div class="row" style="justify-content:space-between;">
      <h2 style="margin:0;">CyanGrid Plugin App Store (Per-Node Install)</h2>
      <div class="row" style="margin:0;">
        <label style="font-size:0.82rem;color:#94a3b8;">Target Node:</label>
        <select id="plugin-target-node"></select>
        <select id="plugin-cat-filter" onchange="renderCatalog()">
          <option value="ALL">All Categories</option>
          <option value="Media & Disc">Media & Disc</option>
          <option value="Hardware & Capture">Hardware & Capture</option>
          <option value="AI & Search">AI & Search</option>
          <option value="Smart Home & Sync">Smart Home & Sync</option>
        </select>
        <button class="btn-sm" onclick="refreshInstalledPlugins()">Refresh Installed</button>
      </div>
    </div>

    <div id="plugin-store-grid" class="store-grid"></div>

    <div class="row" style="background:#0f172a;padding:10px;border-radius:8px;border:1px solid #334155;">
      <strong style="font-size:0.82rem;color:#38bdf8;">Custom Bundle (.tar.gz with plugin.json):</strong>
      <input id="custom-plugin-url" type="text" placeholder="https://.../my-rf-nvr-plugin.tar.gz" style="flex:1;min-width:240px" />
      <button class="btn-sm btn-ok" onclick="installCustomPlugin()">Install Bundle to Target Node</button>
    </div>

    <h3 style="font-size:0.92rem;color:#94a3b8;margin:14px 0 8px;">Installed Plugins Across Cluster</h3>
    <table>
      <thead>
        <tr><th>Node</th><th>Plugin</th><th>Category</th><th>Capability</th><th>Web UI</th><th>Action</th></tr>
      </thead>
      <tbody id="installed-plugins-body">
        <tr><td colspan="6" style="color:#64748b;">Click "Refresh Installed" to query plugins across nodes.</td></tr>
      </tbody>
    </table>
  </div>

  <div class="card" id="sec-jobs">
    <h2>Weighted Cluster Scheduler & Job Queue</h2>
    <div class="row">
      <select id="task-kind">
        <option value="cpu">Weighted Split CPU Job (Auto-Failover)</option>
        <option value="shell">Linux Command</option>
        <option value="gpu">GPU Compute</option>
      </select>
      <select id="task-target">
        <option value="weighted">Weighted Split (Fast Nodes First, Skip Storage/Draining)</option>
        <option value="auto">Single Least-Busy Node</option>
        <option value="all">All Connected Nodes</option>
      </select>
      <input id="task-cmd" type="text" placeholder="Command (for Shell) or Range End (e.g. 50000000 for CPU)" style="flex:1;min-width:240px" />
      <button onclick="submitTask()" class="btn-ok">Dispatch Job</button>
    </div>
    <table>
      <thead>
        <tr><th>Job ID</th><th>Kind</th><th>Status</th><th>Nodes Used</th><th>Failovers</th><th>Time</th><th>Summary</th></tr>
      </thead>
      <tbody id="jobs-body">
        <tr><td colspan="7" style="color:#64748b;">No jobs dispatched yet.</td></tr>
      </tbody>
    </table>
  </div>

  <div class="card" id="sec-drives">
    <div class="row" style="justify-content:space-between;">
      <h2 style="margin:0;">Cluster Drive Rack & Lifecycle (<span id="drive-count">0</span> drives)</h2>
      <label style="font-size:0.82rem;color:#94a3b8;cursor:pointer;">
        <input type="checkbox" id="filter-warn-drives" onchange="refresh()" /> Show Warnings / Aging Only
      </label>
    </div>
    <div class="row" style="background:#0f172a;padding:10px;border-radius:8px;border:1px solid #334155;">
      <select id="lc-target-node"></select>
      <input id="lc-dev" type="text" placeholder="Device (e.g. /dev/sdb)" style="width:150px" />
      <input id="lc-label" type="text" placeholder="Label (e.g. data2)" style="width:130px" />
      <button class="btn-sm btn-danger" onclick="driveLifecycle('format')">Format ext4 & Mount</button>
      <button class="btn-sm btn-warn" onclick="driveLifecycle('rebuild')">SnapRAID Rebuild</button>
      <button class="btn-sm btn-ok" onclick="driveLifecycle('balance')">Balance Pool</button>
    </div>
    <div id="drive-rack" style="display:grid;grid-template-columns:repeat(auto-fit,minmax(310px,1fr));gap:14px;"></div>
  </div>

  <div class="card" id="sec-hw">
    <div class="row" style="justify-content:space-between;">
      <h2 style="margin:0;">Hardware Inventory (DMI, PCI, USB, Optical & Capture)</h2>
      <div class="row" style="margin:0;">
        <input id="hw-search-url" type="text" placeholder="Local Search URL (e.g. http://192.168.1.10:8085/search?q=)" style="width:310px" onchange="saveSearchUrl()" />
        <button class="btn-sm" onclick="scanHardware()">Scan Cluster Hardware</button>
      </div>
    </div>
    <div id="hw-body" style="color:#64748b;font-size:0.85rem;">Click "Scan Cluster Hardware" to probe motherboards, PCI [vendor:device] IDs, USB devices, optical disc drives (/dev/sr*), and /dev/video* capture cards.</div>
  </div>

  <div class="card" id="sec-wol">
    <h2>Wake-on-LAN (Saved / Powered-Off Nodes)</h2>
    <div class="row">
      <input id="wol-name" type="text" placeholder="Node name (e.g. archive-tower)" style="width:200px" />
      <input id="wol-mac" type="text" placeholder="MAC (AA:BB:CC:DD:EE:FF)" style="width:210px" />
      <input id="wol-ip" type="text" placeholder="Last IP (optional)" style="width:150px" />
      <button onclick="saveWolNode()" class="btn-ok">Save MAC</button>
    </div>
    <table>
      <thead>
        <tr><th>Node Name</th><th>MAC Address</th><th>Last IP</th><th>Actions</th></tr>
      </thead>
      <tbody id="wol-body">
        <tr><td colspan="4" style="color:#64748b;">No saved MACs yet. Shutting down a peer saves its MAC automatically.</td></tr>
      </tbody>
    </table>
  </div>

  <div class="card" id="sec-docker">
    <h2>Cluster Docker Manager (amd64 / arm64)</h2>
    <div class="row">
      <select id="docker-target-node"></select>
      <select id="docker-template">
        <option value="jellyfin">Jellyfin (Media Server — :8096)</option>
        <option value="homeassistant">Home Assistant (Smart Home — :8123)</option>
        <option value="ollama">Ollama (Local AI — :11434)</option>
        <option value="syncthing">Syncthing (File Sync — :8384)</option>
      </select>
      <button onclick="deployDockerTemplate()" class="btn-ok">Deploy Template</button>
      <button onclick="refreshDocker()">Refresh Containers</button>
    </div>
    <table>
      <thead>
        <tr>
          <th>Node</th><th>Container</th><th>Image</th><th>Status</th><th>Ports</th><th>Actions</th>
        </tr>
      </thead>
      <tbody id="docker-body">
        <tr><td colspan="6" style="color:#64748b;">Click "Refresh Containers" to query cluster Docker daemons.</td></tr>
      </tbody>
    </table>
  </div>

  <div class="card" id="sec-files">
    <div class="row" style="justify-content:space-between;">
      <h2 style="margin:0;">Cluster File Browser (<span id="files-path" style="color:#38bdf8;font-family:monospace;">/</span>)</h2>
      <div class="row" style="margin:0;">
        <button class="btn-sm btn-ghost" onclick="browseUp()">⬆ Up</button>
        <button class="btn-sm" onclick="browseFiles(currentBrowsePath)">Refresh</button>
      </div>
    </div>
    <table>
      <thead><tr><th>Name</th><th>Type</th><th>Size</th><th>Action</th></tr></thead>
      <tbody id="files-body">
        <tr><td colspan="4" style="color:#64748b;">Click Refresh to browse /mnt/cyangrid/cluster</td></tr>
      </tbody>
    </table>
  </div>

  <div class="card" id="sec-pool">
    <h2>Local Storage Pool (mergerfs) & Parity (SnapRAID)</h2>
    <div class="row">
      <input id="disk-path" type="text" placeholder="Mount path (e.g. /mnt/disks/disk1)" style="width:260px" />
      <select id="disk-role">
        <option value="pool">Data Pool (mergerfs + SnapRAID)</option>
        <option value="parity">Parity Disk (SnapRAID only)</option>
        <option value="cache">Cache Disk</option>
        <option value="ignore">Ignore</option>
      </select>
      <button onclick="addDisk()">Add Disk & Apply</button>
      <button onclick="snapraidAction('sync')">Run SnapRAID Sync</button>
      <button onclick="snapraidAction('status')" class="btn-ghost">SnapRAID Status</button>
    </div>
    <div id="disk-list" style="font-size:0.85rem;color:#94a3b8;"></div>
  </div>

  <div class="card" id="sec-logs">
    <h2>Logs</h2>
    <pre id="logs"></pre>
  </div>

  <footer>Designed by Cyan Tech</footer>

  <script>
    let currentSettings = null;
    let localAddr = '';
    let currentBrowsePath = '';
    let pluginCatalog = [];

    const CARD_IDS = ['sec-nodes','sec-plugins','sec-jobs','sec-drives','sec-hw','sec-wol','sec-docker','sec-files','sec-pool','sec-logs'];

    function initLayout() {
      for (const id of CARD_IDS) {
        const saved = localStorage.getItem('cg_card_' + id);
        if (saved === '0') {
          document.getElementById(id).style.display = 'none';
          document.getElementById('chk-' + id).checked = false;
        }
      }
      const savedSearch = localStorage.getItem('cg_hw_search_url');
      if (savedSearch) document.getElementById('hw-search-url').value = savedSearch;
    }

    function saveSearchUrl() {
      localStorage.setItem('cg_hw_search_url', document.getElementById('hw-search-url').value.trim());
    }

    function toggleCard(id, visible) {
      document.getElementById(id).style.display = visible ? '' : 'none';
      localStorage.setItem('cg_card_' + id, visible ? '1' : '0');
    }

    function fmtBytes(b) {
      if (b < 1024) return b + ' B';
      if (b < 1048576) return (b / 1024).toFixed(1) + ' KB';
      if (b < 1073741824) return (b / 1048576).toFixed(1) + ' MB';
      return (b / 1073741824).toFixed(2) + ' GB';
    }

    async function loadCatalog() {
      const r = await fetch('/api/plugins/catalog');
      pluginCatalog = await r.json();
      renderCatalog();
    }

    function renderCatalog() {
      const cat = document.getElementById('plugin-cat-filter').value;
      const grid = document.getElementById('plugin-store-grid');
      const items = cat === 'ALL' ? pluginCatalog : pluginCatalog.filter(p => p.category === cat);
      grid.innerHTML = items.map(p => `
        <div class="store-item">
          <div>
            <div style="display:flex;justify-content:space-between;align-items:flex-start;gap:6px;">
              <b style="color:#38bdf8;">${p.name}</b>
              <span class="badge badge-loc">${p.arch}</span>
            </div>
            <div style="font-size:0.75rem;color:#94a3b8;margin:4px 0;">${p.category}${p.port ? ' • Port :' + p.port : ''}</div>
            <div style="font-size:0.8rem;color:#cbd5e1;line-height:1.4;">${p.description}</div>
          </div>
          <div style="display:flex;justify-content:space-between;align-items:center;margin-top:6px;">
            <code style="font-size:0.72rem;color:#64748b;">cap:${p.capability}</code>
            <button class="btn-sm btn-ok" onclick="installStorePlugin('${p.id}', '${p.name.replace(/'/g, "\\'")}')">Install to Node</button>
          </div>
        </div>`).join('');
    }

    async function installStorePlugin(plugin_id, name) {
      const target_addr = document.getElementById('plugin-target-node').value;
      if (!target_addr) return alert('Select a target node first.');
      if (!confirm(`Install "${name}" onto ${target_addr}?`)) return;
      const r = await fetch('/api/plugins/install', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, plugin_id, custom_url: null })
      });
      alert(await r.text());
      refreshInstalledPlugins();
      refresh();
    }

    async function installCustomPlugin() {
      const target_addr = document.getElementById('plugin-target-node').value;
      const custom_url = document.getElementById('custom-plugin-url').value.trim();
      if (!target_addr || !custom_url) return alert('Select a target node and enter a .tar.gz bundle URL.');
      if (!confirm(`Download and install custom plugin bundle onto ${target_addr}?`)) return;
      const r = await fetch('/api/plugins/install', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, plugin_id: null, custom_url })
      });
      alert(await r.text());
      refreshInstalledPlugins();
      refresh();
    }

    async function refreshInstalledPlugins() {
      const tbody = document.getElementById('installed-plugins-body');
      tbody.innerHTML = '<tr><td colspan="6" style="color:#94a3b8;">Querying installed plugins across cluster...</td></tr>';
      const r = await fetch('/api/plugins/installed');
      const items = await r.json();
      if (!items.length) {
        tbody.innerHTML = '<tr><td colspan="6" style="color:#64748b;">No plugins installed yet.</td></tr>';
        return;
      }
      tbody.innerHTML = items.map(p => {
        const hostIp = (p.addr || '').split(':')[0];
        const webLink = p.port ? `<a href="http://${hostIp}:${p.port}" target="_blank">Open :${p.port}</a>` : '—';
        return `
          <tr>
            <td><b>${p.node_id}</b></td>
            <td><b>${p.name}</b> <span style="color:#64748b;font-size:0.76rem;">(${p.id})</span></td>
            <td style="color:#94a3b8;">${p.category || 'Plugin'}</td>
            <td><span class="badge badge-up">${p.capability || 'custom'}</span></td>
            <td>${webLink}</td>
            <td><button class="btn-sm btn-danger" onclick="uninstallPlugin('${p.addr}','${p.id}')">Uninstall</button></td>
          </tr>`;
      }).join('');
    }

    async function uninstallPlugin(target_addr, plugin_id) {
      if (!confirm(`Uninstall plugin "${plugin_id}" from ${target_addr}?`)) return;
      const r = await fetch('/api/plugins/uninstall', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, plugin_id })
      });
      alert(await r.text());
      refreshInstalledPlugins();
      refresh();
    }

    function lookupLink(query) {
      const base = document.getElementById('hw-search-url').value.trim();
      if (!base) {
        return `https://duckduckgo.com/?q=${encodeURIComponent(query + ' linux driver')}`;
      }
      return base + encodeURIComponent(query);
    }

    async function scanHardware() {
      const box = document.getElementById('hw-body');
      box.innerHTML = '<div style="color:#94a3b8;">Probing hardware across all connected nodes...</div>';
      const r = await fetch('/api/hardware/inventory');
      const nodes = await r.json();
      if (!nodes.length) {
        box.innerHTML = '<div style="color:#64748b;">No hardware reports returned.</div>';
        return;
      }
      box.innerHTML = nodes.map(n => {
        const dmi = n.hw?.dmi || {};
        const pci = n.hw?.pci || [];
        const usb = n.hw?.usb || [];
        const cap = n.hw?.capture || [];
        const opt = n.hw?.optical || [];
        const pciRows = pci.map(p => {
          const unk = p.unknown ? '<span class="badge badge-warn" style="margin-left:6px;">UNKNOWN</span>' : '';
          const link = p.id ? `<a href="${lookupLink(p.id + ' ' + p.name)}" target="_blank" style="font-size:0.75rem;margin-left:6px;">Lookup</a>` : '';
          return `<div><code style="color:#38bdf8;">${p.id || p.slot}</code> — <b>${p.class}:</b> ${p.name}${unk}${link}</div>`;
        }).join('') || '<div style="color:#64748b;">None</div>';
        const usbRows = usb.map(u => {
          const unk = u.unknown ? '<span class="badge badge-warn" style="margin-left:6px;">UNKNOWN</span>' : '';
          const link = `<a href="${lookupLink('USB ' + u.id + ' ' + u.name)}" target="_blank" style="font-size:0.75rem;margin-left:6px;">Lookup</a>`;
          return `<div><code style="color:#34d399;">${u.id}</code> — ${u.name}${unk}${link}</div>`;
        }).join('') || '<div style="color:#64748b;">None</div>';
        const optRows = opt.map(o => `<div><code style="color:#a855f7;">${o.device}</code> — ${o.name} <span class="badge badge-up" style="margin-left:6px;">ARM READY</span></div>`).join('') || '<div style="color:#64748b;">No optical drives detected</div>';
        const capRows = cap.map(c => `<div><code style="color:#f59e0b;">${c.device}</code> — ${c.name}</div>`).join('') || '<div style="color:#64748b;">No capture / video devices</div>';
        return `
          <div style="background:#0f172a;border:1px solid #334155;border-radius:8px;padding:12px;margin-top:10px;">
            <div style="font-weight:700;color:#38bdf8;margin-bottom:6px;">${n.node_id} (${n.arch}) — ${dmi.board_vendor || ''} ${dmi.board_name || ''} <span style="color:#64748b;font-weight:400;">BIOS: ${dmi.bios_version || '—'}</span></div>
            <details open style="margin-bottom:6px;"><summary style="cursor:pointer;color:#e2e8f0;font-weight:600;">Optical Disc Drives (${opt.length})</summary><div style="padding:6px 0 0 12px;font-size:0.8rem;line-height:1.5;">${optRows}</div></details>
            <details style="margin-bottom:6px;"><summary style="cursor:pointer;color:#e2e8f0;font-weight:600;">Video / Capture Nodes (${cap.length})</summary><div style="padding:6px 0 0 12px;font-size:0.8rem;line-height:1.5;">${capRows}</div></details>
            <details style="margin-bottom:6px;"><summary style="cursor:pointer;color:#e2e8f0;font-weight:600;">PCI / PCIe Devices (${pci.length})</summary><div style="padding:6px 0 0 12px;font-size:0.8rem;line-height:1.5;">${pciRows}</div></details>
            <details><summary style="cursor:pointer;color:#e2e8f0;font-weight:600;">USB Devices (${usb.length})</summary><div style="padding:6px 0 0 12px;font-size:0.8rem;line-height:1.5;">${usbRows}</div></details>
          </div>`;
      }).join('');
    }

    async function browseFiles(relPath) {
      currentBrowsePath = relPath || '';
      document.getElementById('files-path').textContent = '/' + currentBrowsePath;
      const tbody = document.getElementById('files-body');
      try {
        const r = await fetch('/api/files/list?path=' + encodeURIComponent(currentBrowsePath));
        if (!r.ok) {
          tbody.innerHTML = `<tr><td colspan="4" style="color:#f87171;">${await r.text()}</td></tr>`;
          return;
        }
        const items = await r.json();
        if (!items.length) {
          tbody.innerHTML = '<tr><td colspan="4" style="color:#64748b;">Folder is empty.</td></tr>';
          return;
        }
        tbody.innerHTML = items.map(f => {
          const safePath = f.rel_path.replace(/'/g, "\\'");
          const action = f.is_dir
            ? `<button class="btn-sm" onclick="browseFiles('${safePath}')">Open</button>`
            : `<a href="/api/files/download?path=${encodeURIComponent(f.rel_path)}" style="font-size:0.8rem;font-weight:600;">Download</a>`;
          return `
            <tr>
              <td>${f.is_dir ? '📁 ' : '📄 '}<b>${f.name}</b></td>
              <td style="color:#94a3b8;">${f.is_dir ? 'Folder' : 'File'}</td>
              <td style="color:#94a3b8;">${f.is_dir ? '—' : fmtBytes(f.size_bytes)}</td>
              <td>${action}</td>
            </tr>`;
        }).join('');
      } catch (e) {
        tbody.innerHTML = `<tr><td colspan="4" style="color:#f87171;">Failed to list files</td></tr>`;
      }
    }

    function browseUp() {
      if (!currentBrowsePath) return;
      const parts = currentBrowsePath.split('/').filter(Boolean);
      parts.pop();
      browseFiles(parts.join('/'));
    }

    async function refresh() {
      const [statusRes, settingsRes, wolRes, jobsRes] = await Promise.all([
        fetch('/api/status'),
        fetch('/api/settings'),
        fetch('/api/wol/list'),
        fetch('/api/jobs')
      ]);
      const data = await statusRes.json();
      currentSettings = await settingsRes.json();
      const wolNodes = await wolRes.json();
      const jobs = await jobsRes.json();
      const draining = new Set(data.draining || []);
      localAddr = data.local.addr;

      const allDevices = [data.local, ...(data.peers || [])];
      document.getElementById('tot-nodes').textContent = allDevices.length;
      document.getElementById('tot-cores').textContent = allDevices.reduce((a, d) => a + (d.cpu_cores || 0), 0);
      document.getElementById('tot-ram').textContent = allDevices.reduce((a, d) => a + (d.ram_free_mb || 0), 0) + ' MB';
      const storageGb = Math.round(allDevices.reduce((a, d) => a + (d.storage_free_mb || 0), 0) / 1024);
      document.getElementById('tot-storage').textContent = storageGb + ' GB';

      // Populate Plugin & Lifecycle target node dropdowns
      for (const selId of ['plugin-target-node', 'lc-target-node']) {
        const sel = document.getElementById(selId);
        const prev = sel.value;
        sel.innerHTML = allDevices.map(d => `<option value="${d.addr}">${d.node_id} (${d.arch})</option>`).join('');
        if ([...sel.options].some(o => o.value === prev)) sel.value = prev;
      }

      // Populate Docker target node dropdown (exclude i386 / x86)
      const dockerSel = document.getElementById('docker-target-node');
      const prevDockerTarget = dockerSel.value;
      const dockerEligible = allDevices.filter(d => d.arch !== 'x86' && d.arch !== 'i386');
      dockerSel.innerHTML = dockerEligible.length
        ? dockerEligible.map(d => `<option value="${d.addr}">${d.node_id} (${d.arch})</option>`).join('')
        : '<option value="">No amd64/arm64 nodes</option>';
      if ([...dockerSel.options].some(o => o.value === prevDockerTarget)) {
        dockerSel.value = prevDockerTarget;
      }

      // Render Job Queue & History
      const jobsBody = document.getElementById('jobs-body');
      if (!jobs.length) {
        jobsBody.innerHTML = '<tr><td colspan="7" style="color:#64748b;">No jobs dispatched yet.</td></tr>';
      } else {
        jobsBody.innerHTML = jobs.map(j => {
          const badge = j.status === 'completed' ? 'badge-up' : j.status === 'failed' ? 'badge-down' : 'badge-warn';
          return `
            <tr>
              <td style="font-family:monospace;">${j.job_id}</td>
              <td>${j.kind}</td>
              <td><span class="badge ${badge}">${j.status}</span></td>
              <td style="font-size:0.8rem;">${(j.nodes_used || []).join(', ')}</td>
              <td>${j.failovers > 0 ? `<span class="badge badge-warn">${j.failovers}</span>` : '0'}</td>
              <td>${j.duration_ms} ms</td>
              <td style="font-size:0.8rem;color:#94a3b8;">${j.summary}</td>
            </tr>`;
        }).join('');
      }

      // Render Wake-on-LAN table
      const wolBody = document.getElementById('wol-body');
      if (!wolNodes.length) {
        wolBody.innerHTML = '<tr><td colspan="4" style="color:#64748b;">No saved MACs yet. Shutting down a peer saves its MAC automatically.</td></tr>';
      } else {
        wolBody.innerHTML = wolNodes.map(w => `
          <tr>
            <td><b>${w.node_id}</b></td>
            <td style="font-family:monospace;">${w.mac}</td>
            <td style="color:#94a3b8;">${w.last_ip || '—'}</td>
            <td style="white-space:nowrap;">
              <button class="btn-sm btn-ok" onclick="wakeNode('${w.mac}', '${w.node_id}')">Wake Up (WoL)</button>
              <button class="btn-sm btn-danger" onclick="deleteWolNode('${w.mac}')">Remove</button>
            </td>
          </tr>`).join('');
      }

      // Render Visual Drive Rack
      const warnOnly = document.getElementById('filter-warn-drives').checked;
      const rack = document.getElementById('drive-rack');
      rack.innerHTML = '';
      let totalDrives = 0;
      for (const node of allDevices) {
        let drives = Array.isArray(node.drives) ? node.drives : [];
        if (warnOnly) {
          drives = drives.filter(dr => dr.health === 'warning' || dr.health === 'failing' || (dr.power_on_hours && dr.power_on_hours > 40000));
        }
        totalDrives += drives.length;
        const box = document.createElement('div');
        box.style.cssText = 'background:#0f172a;border:1px solid #334155;border-radius:8px;padding:12px;';
        const locTag = node.location ? `<span class="badge badge-loc">${node.location}</span>` : '';
        box.innerHTML = `<div style="font-weight:700;color:#38bdf8;margin-bottom:8px;">${node.node_id}${locTag} <span style="color:#64748b;font-weight:400;">(${node.arch})</span></div>`;
        if (!drives.length) {
          box.innerHTML += '<div style="color:#64748b;font-size:0.82rem;">No matching drives</div>';
        } else {
          for (const dr of drives) {
            const color = dr.health === 'failing' ? '#ef4444'
                        : dr.health === 'warning' ? '#f59e0b'
                        : dr.role === 'parity'    ? '#a855f7'
                        : '#10b981';
            const temp = dr.temp_c != null ? `${dr.temp_c}°C` : '—';
            const hrs = dr.power_on_hours != null ? `${dr.power_on_hours.toLocaleString()}h` : '—';
            const agingTag = (dr.power_on_hours && dr.power_on_hours > 40000)
              ? '<span class="badge badge-warn" style="margin-left:6px;">AGING</span>'
              : '';
            const evacBtn = dr.mount_path && dr.mount_path.startsWith('/mnt/')
              ? `<button class="btn-sm btn-warn" onclick="evacuateDrive('${node.addr}','${dr.mount_path}')">Evacuate</button>`
              : '';
            box.innerHTML += `
              <div style="border-left:4px solid ${color};background:#1e293b;padding:8px 10px;border-radius:6px;margin-bottom:8px;font-size:0.82rem;">
                <div style="display:flex;justify-content:space-between;align-items:center;">
                  <b>${dr.device} (${dr.size_gb} GB)${agingTag}</b>
                  <span style="color:${color};font-weight:700;text-transform:uppercase;">${dr.role} • ${dr.health}</span>
                </div>
                <div style="color:#94a3b8;margin:3px 0;">${dr.model || 'Unknown'} • ${temp} • ${hrs}${dr.mount_path ? ' • ' + dr.mount_path : ''}</div>
                <div style="background:#0f172a;height:6px;border-radius:3px;overflow:hidden;margin-bottom:6px;">
                  <div style="background:${color};height:100%;width:${dr.used_pct || 0}%;"></div>
                </div>
                <div style="display:flex;gap:6px;flex-wrap:wrap;">
                  <button class="btn-sm btn-ghost" onclick="remoteDriveAction('${node.addr}','${dr.device}','smart-short')">SMART Short</button>
                  <button class="btn-sm btn-ghost" onclick="remoteDriveAction('${node.addr}','${dr.device}','smart-long')">SMART Long</button>
                  <button class="btn-sm btn-ghost" onclick="remoteDriveAction('${node.addr}','${dr.device}','spindown')">Spin Down</button>
                  ${evacBtn}
                </div>
              </div>`;
          }
        }
        rack.appendChild(box);
      }
      document.getElementById('drive-count').textContent = totalDrives;

      // Render Connected Devices Table
      const tbody = document.getElementById('nodes-body');
      tbody.innerHTML = allDevices.map(d => {
        const isLocal = d.addr === localAddr;
        const isDraining = draining.has(d.addr);
        const hostIp = (d.addr || '').split(':')[0];
        const settingsHref = isLocal ? '/settings' : `http://${hostIp}:7422/settings`;
        const locBadge = d.location ? `<span class="badge badge-loc">${d.location}</span>` : '';
        const drainBadge = isDraining ? ' <span class="badge badge-warn">DRAINING</span>' : '';
        const drainBtn = `<button class="btn-sm btn-ghost" onclick="toggleDrain('${d.addr}', ${!isDraining})">${isDraining ? 'Resume' : 'Drain'}</button>`;
        const forgetBtn = isLocal ? '' : `<button class="btn-sm btn-ghost" onclick="powerAction('${d.addr}', 'forget', '${d.node_id}')">Forget</button>`;
        return `
        <tr>
          <td>
            <b>${d.node_id}</b>${isLocal ? ' <span style="color:#38bdf8;font-size:0.75rem;">(local)</span>' : ''}${locBadge}
            <br><span style="color:#64748b;font-size:0.78rem;">${d.addr}</span>
          </td>
          <td>${d.node_role || 'node'}${drainBadge}</td>
          <td>${d.arch}</td>
          <td>${d.link_type || 'local'} (${d.rtt_ms ?? 0}ms)</td>
          <td>${d.cpu_cores}c (${Math.round(d.cpu_usage_pct || 0)}%)</td>
          <td>${d.ram_free_mb} MB</td>
          <td>${Math.round((d.storage_free_mb || 0) / 1024)} GB</td>
          <td style="white-space:nowrap;">
            <a href="${settingsHref}" target="${isLocal ? '_self' : '_blank'}" style="margin-right:6px;font-size:0.8rem;">⚙</a>
            ${drainBtn}
            <button class="btn-sm btn-warn" onclick="powerAction('${d.addr}', 'reboot', '${d.node_id}')">Reboot</button>
            <button class="btn-sm btn-danger" onclick="powerAction('${d.addr}', 'shutdown', '${d.node_id}')">Shutdown</button>
            ${forgetBtn}
          </td>
        </tr>`;
      }).join('');

      document.getElementById('disk-list').textContent =
        'Configured disks: ' + JSON.stringify(currentSettings.disks || []);
      document.getElementById('logs').textContent = (data.logs || []).join('\n');
    }

    async function toggleDrain(target_addr, drain) {
      const r = await fetch('/api/peers/drain', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, drain })
      });
      alert(await r.text());
      refresh();
    }

    async function driveLifecycle(action) {
      const target_addr = document.getElementById('lc-target-node').value;
      const arg1 = document.getElementById('lc-dev').value.trim() || null;
      const arg2 = document.getElementById('lc-label').value.trim() || null;
      if (action === 'format' && !arg1) return alert('Enter a device path like /dev/sdb to format.');
      if (action === 'format' && !confirm(`ERASE ALL DATA on ${arg1} on ${target_addr} and format as ext4?`)) return;
      if (action === 'rebuild' && !confirm(`Run SnapRAID rebuild (fix) on ${target_addr}?`)) return;
      const r = await fetch('/api/disks/lifecycle', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, action, arg1, arg2 })
      });
      alert(await r.text());
      refresh();
    }

    async function evacuateDrive(target_addr, mount_path) {
      if (!confirm(`Evacuate all files off ${mount_path} on ${target_addr} into the rest of the cluster pool?`)) return;
      const r = await fetch('/api/disks/lifecycle', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, action: 'evacuate', arg1: mount_path, arg2: null })
      });
      alert(await r.text());
      refresh();
    }

    async function remoteDriveAction(target_addr, device, action) {
      const r = await fetch('/api/disks/remote-action', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, device, action })
      });
      alert(await r.text());
      refresh();
    }

    async function powerAction(target_addr, action, node_id) {
      if (!confirm(`Are you sure you want to ${action.toUpperCase()} node "${node_id}"?`)) return;
      const r = await fetch('/api/power', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, action, node_id })
      });
      alert(await r.text());
      refresh();
    }

    async function saveWolNode() {
      const node_id = document.getElementById('wol-name').value.trim();
      const mac = document.getElementById('wol-mac').value.trim();
      const last_ip = document.getElementById('wol-ip').value.trim();
      if (!node_id || !mac) return alert('Enter both Node Name and MAC address.');
      const r = await fetch('/api/wol/save', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id, mac, last_ip })
      });
      alert(await r.text());
      document.getElementById('wol-name').value = '';
      document.getElementById('wol-mac').value = '';
      document.getElementById('wol-ip').value = '';
      refresh();
    }

    async function wakeNode(mac, node_id) {
      const r = await fetch('/api/wol/wake', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ mac })
      });
      alert(`${node_id}: ` + await r.text());
      refresh();
    }

    async function deleteWolNode(mac) {
      const r = await fetch('/api/wol/delete', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ mac })
      });
      alert(await r.text());
      refresh();
    }

    async function refreshDocker() {
      const tbody = document.getElementById('docker-body');
      tbody.innerHTML = '<tr><td colspan="6" style="color:#94a3b8;">Loading containers across cluster...</td></tr>';
      const r = await fetch('/api/docker/list');
      const items = await r.json();
      if (!items.length) {
        tbody.innerHTML = '<tr><td colspan="6" style="color:#64748b;">No Docker containers found (or Docker not installed yet).</td></tr>';
        return;
      }
      tbody.innerHTML = items.map(c => {
        const up = (c.state || '').toLowerCase() === 'running';
        const badge = up
          ? `<span class="badge badge-up">${c.status}</span>`
          : `<span class="badge badge-down">${c.status}</span>`;
        return `
        <tr>
          <td><b>${c.node_id}</b></td>
          <td>${c.name}</td>
          <td style="color:#94a3b8;">${c.image}</td>
          <td>${badge}</td>
          <td style="font-size:0.78rem;color:#94a3b8;">${c.ports || '—'}</td>
          <td style="white-space:nowrap;">
            <button class="btn-sm btn-ok" onclick="dockerAction('${c.addr}','${c.name}','start')">Start</button>
            <button class="btn-sm btn-warn" onclick="dockerAction('${c.addr}','${c.name}','restart')">Restart</button>
            <button class="btn-sm btn-danger" onclick="dockerAction('${c.addr}','${c.name}','stop')">Stop</button>
            <button class="btn-sm btn-ghost" onclick="dockerAction('${c.addr}','${c.name}','logs')">Logs</button>
          </td>
        </tr>`;
      }).join('');
    }

    async function dockerAction(target_addr, container, action) {
      const r = await fetch('/api/docker/action', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, container, action })
      });
      const text = await r.text();
      alert(text || `Docker ${action} completed.`);
      if (action !== 'logs') refreshDocker();
      refresh();
    }

    async function deployDockerTemplate() {
      const target_addr = document.getElementById('docker-target-node').value;
      const template = document.getElementById('docker-template').value;
      if (!target_addr) return alert('No amd64/arm64 node available for Docker.');
      if (!confirm(`Deploy "${template}" on ${target_addr}? (Installs Docker if missing)`)) return;
      const r = await fetch('/api/docker/deploy', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, template })
      });
      alert(await r.text());
      refreshDocker();
      refresh();
    }

    async function addDisk() {
      const mount_path = document.getElementById('disk-path').value.trim();
      const role = document.getElementById('disk-role').value;
      if (!mount_path || !currentSettings) return;
      currentSettings.disks = (currentSettings.disks || []).filter(d => d.mount_path !== mount_path);
      currentSettings.disks.push({ mount_path, role });
      const r = await fetch('/api/pool', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(currentSettings)
      });
      alert(await r.text());
      refresh();
    }

    async function snapraidAction(action) {
      const url = action === 'sync' ? '/api/snapraid/sync' : '/api/snapraid/status';
      const method = action === 'sync' ? 'POST' : 'GET';
      const r = await fetch(url, { method });
      alert(await r.text());
      refresh();
    }

    async function linkPeer() {
      const addr = document.getElementById('peer-addr').value.trim();
      if (!addr) return;
      const r = await fetch('/api/link', { method: 'POST', body: addr });
      alert(await r.text());
      refresh();
    }

    async function clearPeers() {
      const r = await fetch('/api/clear-peers', { method: 'POST' });
      alert(await r.text());
      refresh();
    }

    async function updateCluster() {
      if (!confirm('Pull latest GitHub release and rolling-restart all nodes?')) return;
      const r = await fetch('/api/update-cluster', { method: 'POST' });
      alert(await r.text());
      refresh();
    }

    async function submitTask() {
      const kind = document.getElementById('task-kind').value;
      const target = document.getElementById('task-target').value;
      const rawVal = document.getElementById('task-cmd').value.trim();
      const payload = {
        kind,
        target,
        cmd: kind === 'shell' ? (rawVal || null) : null,
        end: kind === 'cpu' && rawVal ? Number(rawVal) : null
      };
      const r = await fetch('/api/tasks', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload)
      });
      alert(await r.text());
      refresh();
    }

    initLayout();
    loadCatalog();
    refresh();
    browseFiles('');
    setInterval(refresh, 4000);
  </script>
</body>
</html>"##;

pub async fn start_web_server(
    port: u16,
    local: Arc<Mutex<NodeManifest>>,
    peers: Arc<Mutex<HashMap<String, NodeManifest>>>,
    logs: Arc<Mutex<Vec<String>>>,
    jobs: Arc<Mutex<Vec<JobRecord>>>,
) {
    if let Ok(mut g) = jobs.lock() {
        if g.is_empty() {
            *g = load_jobs();
        }
    }

    let listener = match TcpListener::bind(format!("0.0.0.0:{port}")).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[WEB] Failed to bind port {port}: {e}");
            return;
        }
    };
    println!("[WEB] Dashboard listening on http://0.0.0.0:{port}");

    let draining_nodes: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

    loop {
        if let Ok((mut stream, _)) = listener.accept().await {
            let local_ref = Arc::clone(&local);
            let peers_ref = Arc::clone(&peers);
            let logs_ref = Arc::clone(&logs);
            let drain_ref = Arc::clone(&draining_nodes);
            let jobs_ref = Arc::clone(&jobs);

            tokio::spawn(async move {
                let mut buf = vec![0u8; 32768];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut lines = req.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let raw_path = parts.next().unwrap_or("/");
                let path = raw_path.split('?').next().unwrap_or("/");
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").trim();

                if method == "GET" && path == "/api/files/download" {
                    let rel = query_param(raw_path, "path").unwrap_or_default();
                    match resolve_safe_cluster_path(&rel).and_then(|(_, p)| {
                        let name = p
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("download.bin")
                            .to_string();
                        let data = fs::read(&p).map_err(|e| format!("Read failed: {e}"))?;
                        Ok((name, data))
                    }) {
                        Ok((name, data)) => {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                data.len()
                            );
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.write_all(&data).await;
                        }
                        Err(e) => {
                            let header = format!(
                                "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                e.len()
                            );
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.write_all(e.as_bytes()).await;
                        }
                    }
                    return;
                }

                let (status, content_type, resp_body) = match (method, path) {
                    ("GET", "/") => (
                        "200 OK",
                        "text/html; charset=utf-8",
                        DASHBOARD_HTML.to_string(),
                    ),
                    ("GET", "/settings") => (
                        "200 OK",
                        "text/html; charset=utf-8",
                        SETTINGS_HTML.to_string(),
                    ),
                    ("GET", "/api/plugins/catalog") => (
                        "200 OK",
                        "application/json",
                        plugin_catalog_json(),
                    ),
                    ("GET", "/api/plugins/installed") => {
                        let local_m = local_ref.lock().unwrap().clone();
                        let peer_list: Vec<NodeManifest> =
                            peers_ref.lock().unwrap().values().cloned().collect();
                        let mut nodes = vec![local_m];
                        nodes.extend(peer_list);

                        let mut all_installed = Vec::new();
                        let cmd = "/usr/local/bin/cyangrid-plugin list 2>/dev/null || echo '[]'".to_string();
                        for n in nodes {
                            if let Ok(out) = run_shell_on_target(&n.addr, cmd.clone(), &local_ref).await {
                                if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(out.trim()) {
                                    for mut item in arr {
                                        if let Some(obj) = item.as_object_mut() {
                                            obj.insert("node_id".to_string(), serde_json::json!(n.node_id));
                                            obj.insert("addr".to_string(), serde_json::json!(n.addr));
                                        }
                                        all_installed.push(item);
                                    }
                                }
                            }
                        }
                        (
                            "200 OK",
                            "application/json",
                            serde_json::Value::Array(all_installed).to_string(),
                        )
                    }
                    ("POST", "/api/plugins/install") => {
                        match serde_json::from_str::<PluginInstallRequest>(body) {
                            Ok(req) => {
                                let cmd_res = if let Some(url) = req.custom_url.filter(|u| !u.trim().is_empty()) {
                                    if !is_safe_url(&url) {
                                        Err("Invalid or unsafe custom bundle URL".to_string())
                                    } else {
                                        Ok(format!("sudo /usr/local/bin/cyangrid-plugin install-url '{}'", url))
                                    }
                                } else if let Some(pid) = req.plugin_id.filter(|p| !p.trim().is_empty()) {
                                    if !is_safe_ident(&pid) {
                                        Err("Invalid plugin ID".to_string())
                                    } else {
                                        Ok(format!("sudo /usr/local/bin/cyangrid-plugin install {}", pid))
                                    }
                                } else {
                                    Err("Provide either plugin_id or custom_url".to_string())
                                };
                                match cmd_res {
                                    Ok(c) => match run_shell_on_target(&req.target_addr, c, &local_ref).await {
                                        Ok(out) => {
                                            push_log(&logs_ref, format!("Plugin install on {}: {}", req.target_addr, out));
                                            ("200 OK", "text/plain", out)
                                        }
                                        Err(e) => ("400 Bad Request", "text/plain", e),
                                    },
                                    Err(e) => ("400 Bad Request", "text/plain", e),
                                }
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("POST", "/api/plugins/uninstall") => {
                        match serde_json::from_str::<PluginUninstallRequest>(body) {
                            Ok(req) => {
                                if !is_safe_ident(&req.plugin_id) {
                                    ("400 Bad Request", "text/plain", "Invalid plugin ID".to_string())
                                } else {
                                    let cmd = format!("sudo /usr/local/bin/cyangrid-plugin uninstall {}", req.plugin_id);
                                    match run_shell_on_target(&req.target_addr, cmd, &local_ref).await {
                                        Ok(out) => {
                                            push_log(&logs_ref, format!("Plugin uninstall on {}: {}", req.target_addr, out));
                                            ("200 OK", "text/plain", out)
                                        }
                                        Err(e) => ("400 Bad Request", "text/plain", e),
                                    }
                                }
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("GET", "/api/status") => {
                        let local_m = local_ref.lock().unwrap().clone();
                        let peer_list: Vec<NodeManifest> =
                            peers_ref.lock().unwrap().values().cloned().collect();
                        let log_list = logs_ref.lock().unwrap().clone();
                        let drain_list: Vec<String> =
                            drain_ref.lock().unwrap().iter().cloned().collect();
                        let json = serde_json::json!({
                            "local": local_m,
                            "peers": peer_list,
                            "draining": drain_list,
                            "logs": log_list
                        });
                        ("200 OK", "application/json", json.to_string())
                    }
                    ("GET", "/api/jobs") => {
                        let list = jobs_ref.lock().unwrap().clone();
                        (
                            "200 OK",
                            "application/json",
                            serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()),
                        )
                    }
                    ("POST", "/api/peers/drain") => {
                        match serde_json::from_str::<DrainRequest>(body) {
                            Ok(dr) => {
                                let mut set = drain_ref.lock().unwrap();
                                if dr.drain {
                                    set.insert(dr.target_addr.clone());
                                } else {
                                    set.remove(&dr.target_addr);
                                }
                                let msg = if dr.drain {
                                    format!("Node {} marked DRAINING (excluded from new jobs)", dr.target_addr)
                                } else {
                                    format!("Node {} RESUMED for cluster jobs", dr.target_addr)
                                };
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("GET", "/api/hardware/inventory") => {
                        let local_m = local_ref.lock().unwrap().clone();
                        let peer_list: Vec<NodeManifest> =
                            peers_ref.lock().unwrap().values().cloned().collect();
                        let mut nodes = vec![local_m];
                        nodes.extend(peer_list);

                        let mut results = Vec::new();
                        let cmd = "/usr/local/bin/cyangrid-hw-probe".to_string();
                        for n in nodes {
                            if let Ok(out) = run_shell_on_target(&n.addr, cmd.clone(), &local_ref).await {
                                if let Ok(hw_val) = serde_json::from_str::<serde_json::Value>(out.trim()) {
                                    results.push(serde_json::json!({
                                        "node_id": n.node_id,
                                        "addr": n.addr,
                                        "arch": n.arch,
                                        "hw": hw_val
                                    }));
                                }
                            }
                        }
                        (
                            "200 OK",
                            "application/json",
                            serde_json::Value::Array(results).to_string(),
                        )
                    }
                    ("POST", "/api/disks/lifecycle") => {
                        match serde_json::from_str::<DriveLifecycleRequest>(body) {
                            Ok(req) => {
                                let cmd_res: Result<String, String> = match req.action.as_str() {
                                    "format" => {
                                        let dev = req.arg1.unwrap_or_default();
                                        let label = req.arg2.unwrap_or_else(|| "cyangrid_disk".to_string());
                                        if !is_safe_device_path(&dev) || !is_safe_ident(&label) {
                                            Err("Invalid device path or label".to_string())
                                        } else {
                                            Ok(format!("sudo /usr/local/bin/cyangrid-drive-lifecycle format {dev} {label}"))
                                        }
                                    }
                                    "evacuate" => {
                                        let mnt = req.arg1.unwrap_or_default();
                                        if !is_safe_mount_path(&mnt) {
                                            Err("Invalid mount path (must be under /mnt/)".to_string())
                                        } else {
                                            Ok(format!("sudo /usr/local/bin/cyangrid-drive-lifecycle evacuate {mnt}"))
                                        }
                                    }
                                    "rebuild" => {
                                        let disk = req.arg1.unwrap_or_default();
                                        if !disk.is_empty() && !is_safe_ident(&disk) {
                                            Err("Invalid SnapRAID disk name".to_string())
                                        } else {
                                            Ok(format!("sudo /usr/local/bin/cyangrid-drive-lifecycle rebuild {disk}"))
                                        }
                                    }
                                    "balance" => Ok("sudo /usr/local/bin/cyangrid-drive-lifecycle balance".to_string()),
                                    _ => Err("Unsupported lifecycle action".to_string()),
                                };
                                match cmd_res {
                                    Ok(c) => match run_shell_on_target(&req.target_addr, c, &local_ref).await {
                                        Ok(out) => {
                                            push_log(&logs_ref, format!("Drive lifecycle '{}' on {}: {}", req.action, req.target_addr, out));
                                            ("200 OK", "text/plain", out)
                                        }
                                        Err(e) => ("400 Bad Request", "text/plain", e),
                                    },
                                    Err(e) => ("400 Bad Request", "text/plain", e),
                                }
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("GET", "/api/settings") => {
                        let s = load_settings();
                        (
                            "200 OK",
                            "application/json",
                            serde_json::to_string(&s).unwrap_or_default(),
                        )
                    }
                    ("POST", "/api/settings") => match serde_json::from_str::<CyanGridSettings>(body) {
                        Ok(new_cfg) => {
                            let clean = new_cfg.normalized();
                            match save_settings(&clean) {
                                Ok(()) => {
                                    push_log(&logs_ref, "Saved node settings".to_string());
                                    ("200 OK", "text/plain", "Settings saved.".to_string())
                                }
                                Err(e) => ("500 Internal Server Error", "text/plain", e),
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("GET", "/api/files/list") => {
                        let rel = query_param(raw_path, "path").unwrap_or_default();
                        match resolve_safe_cluster_path(&rel) {
                            Ok((root, dir)) => match fs::read_dir(&dir) {
                                Ok(rd) => {
                                    let mut entries: Vec<FileEntry> = Vec::new();
                                    for item in rd.flatten() {
                                        let p = item.path();
                                        let name = item.file_name().to_string_lossy().to_string();
                                        let meta = item.metadata().ok();
                                        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                                        let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                                        let rel_path = p
                                            .strip_prefix(&root)
                                            .map(|r| r.to_string_lossy().to_string())
                                            .unwrap_or_else(|_| name.clone());
                                        entries.push(FileEntry {
                                            name,
                                            rel_path,
                                            is_dir,
                                            size_bytes,
                                        });
                                    }
                                    entries.sort_by(|a, b| {
                                        b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                                    });
                                    (
                                        "200 OK",
                                        "application/json",
                                        serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string()),
                                    )
                                }
                                Err(e) => ("400 Bad Request", "text/plain", format!("Cannot read folder: {e}")),
                            },
                            Err(e) => ("400 Bad Request", "text/plain", e),
                        }
                    }
                    ("POST", "/api/disks/remote-action") => {
                        match serde_json::from_str::<RemoteDriveActionRequest>(body) {
                            Ok(req) => {
                                if !is_safe_device_path(&req.device) {
                                    ("400 Bad Request", "text/plain", "Invalid device path".to_string())
                                } else {
                                    let cmd = match req.action.as_str() {
                                        "smart-short" => Some(format!("sudo smartctl -t short {}", req.device)),
                                        "smart-long" => Some(format!("sudo smartctl -t long {}", req.device)),
                                        "spindown" => Some(format!("sudo hdparm -y {}", req.device)),
                                        _ => None,
                                    };
                                    match cmd {
                                        Some(c) => match run_shell_on_target(&req.target_addr, c, &local_ref).await {
                                            Ok(out) => {
                                                push_log(&logs_ref, format!("Drive {} on {} ({}): {}", req.action, req.target_addr, req.device, out));
                                                ("200 OK", "text/plain", out)
                                            }
                                            Err(e) => ("400 Bad Request", "text/plain", e),
                                        },
                                        None => ("400 Bad Request", "text/plain", "Unsupported drive action".to_string()),
                                    }
                                }
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("GET", "/api/wol/list") => {
                        let list = load_wol_nodes();
                        (
                            "200 OK",
                            "application/json",
                            serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()),
                        )
                    }
                    ("POST", "/api/wol/save") => match serde_json::from_str::<WolNode>(body) {
                        Ok(wn) => match parse_mac(&wn.mac) {
                            Ok(_) => {
                                upsert_wol_node(wn.node_id.clone(), wn.mac.clone(), wn.last_ip);
                                let msg = format!("Saved WoL MAC {} for {}", wn.mac.to_uppercase(), wn.node_id);
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            }
                            Err(e) => ("400 Bad Request", "text/plain", e),
                        },
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/wol/wake") => match serde_json::from_str::<WolWakeRequest>(body) {
                        Ok(wr) => match send_wol_magic_packet(&wr.mac) {
                            Ok(msg) => {
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            }
                            Err(e) => ("400 Bad Request", "text/plain", e),
                        },
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/wol/delete") => {
                        match serde_json::from_str::<WolWakeRequest>(body) {
                            Ok(wr) => {
                                let target = wr.mac.trim().to_uppercase();
                                let mut list = load_wol_nodes();
                                list.retain(|n| n.mac.to_uppercase() != target);
                                let _ = save_wol_nodes(&list);
                                let msg = format!("Removed WoL entry {}", target);
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("POST", "/api/power") => match serde_json::from_str::<PowerRequest>(body) {
                        Ok(pr) => match pr.action.as_str() {
                            "forget" => {
                                peers_ref.lock().unwrap().remove(&pr.target_addr);
                                drain_ref.lock().unwrap().remove(&pr.target_addr);
                                let msg = format!("Removed peer {} from cluster list", pr.target_addr);
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            }
                            "reboot" => {
                                let cmd = "nohup sh -c 'sleep 1 && sudo systemctl reboot' >/dev/null 2>&1 & echo 'Reboot scheduled'".to_string();
                                match run_shell_on_target(&pr.target_addr, cmd, &local_ref).await {
                                    Ok(out) => {
                                        let msg = format!("Reboot sent to {}: {}", pr.target_addr, out);
                                        push_log(&logs_ref, msg.clone());
                                        ("200 OK", "text/plain", msg)
                                    }
                                    Err(e) => ("400 Bad Request", "text/plain", e),
                                }
                            }
                            "shutdown" => {
                                let ip = pr.target_addr.split(':').next().unwrap_or("").to_string();
                                let nid = pr.node_id.clone().unwrap_or_else(|| ip.clone());
                                let mut mac_opt = lookup_arp_mac(&ip);
                                if mac_opt.is_none() {
                                    let mac_cmd = "for f in /sys/class/net/e*/address; do [ -f \"$f\" ] && cat \"$f\" && break; done".to_string();
                                    if let Ok(m) = run_shell_on_target(&pr.target_addr, mac_cmd, &local_ref).await {
                                        let trimmed = m.trim().to_string();
                                        if parse_mac(&trimmed).is_ok() {
                                            mac_opt = Some(trimmed);
                                        }
                                    }
                                }
                                if let Some(mac) = mac_opt {
                                    upsert_wol_node(nid, mac, ip);
                                }

                                let cmd = "nohup sh -c 'sleep 1 && sudo systemctl poweroff' >/dev/null 2>&1 & echo 'Shutdown scheduled (MAC saved for WoL)'".to_string();
                                match run_shell_on_target(&pr.target_addr, cmd, &local_ref).await {
                                    Ok(out) => {
                                        let msg = format!("Shutdown sent to {}: {}", pr.target_addr, out);
                                        push_log(&logs_ref, msg.clone());
                                        ("200 OK", "text/plain", msg)
                                    }
                                    Err(e) => ("400 Bad Request", "text/plain", e),
                                }
                            }
                            _ => (
                                "400 Bad Request",
                                "text/plain",
                                "Unknown power action (use reboot, shutdown, forget)".to_string(),
                            ),
                        },
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("GET", "/api/docker/list") => {
                        let local_m = local_ref.lock().unwrap().clone();
                        let peer_list: Vec<NodeManifest> =
                            peers_ref.lock().unwrap().values().cloned().collect();
                        let mut nodes = vec![local_m];
                        nodes.extend(peer_list);

                        let mut containers = Vec::new();
                        let cmd = "command -v docker >/dev/null 2>&1 && docker ps -a --format '{{json .}}' || true".to_string();

                        for n in nodes {
                            if n.arch == "x86" || n.arch == "i386" {
                                continue;
                            }
                            if let Ok(out) = run_shell_on_target(&n.addr, cmd.clone(), &local_ref).await {
                                for line in out.lines() {
                                    let trimmed = line.trim();
                                    if !trimmed.starts_with('{') {
                                        continue;
                                    }
                                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                                        containers.push(serde_json::json!({
                                            "node_id": n.node_id,
                                            "addr": n.addr,
                                            "arch": n.arch,
                                            "id": v.get("ID").and_then(|x| x.as_str()).unwrap_or(""),
                                            "name": v.get("Names").and_then(|x| x.as_str()).unwrap_or(""),
                                            "image": v.get("Image").and_then(|x| x.as_str()).unwrap_or(""),
                                            "status": v.get("Status").and_then(|x| x.as_str()).unwrap_or(""),
                                            "state": v.get("State").and_then(|x| x.as_str()).unwrap_or(""),
                                            "ports": v.get("Ports").and_then(|x| x.as_str()).unwrap_or("")
                                        }));
                                    }
                                }
                            }
                        }
                        (
                            "200 OK",
                            "application/json",
                            serde_json::Value::Array(containers).to_string(),
                        )
                    }
                    ("POST", "/api/docker/action") => {
                        match serde_json::from_str::<DockerActionRequest>(body) {
                            Ok(dr) => {
                                if !is_safe_ident(&dr.container) {
                                    ("400 Bad Request", "text/plain", "Invalid container name".to_string())
                                } else {
                                    let cmd = match dr.action.as_str() {
                                        "start" => Some(format!("docker start {}", dr.container)),
                                        "stop" => Some(format!("docker stop {}", dr.container)),
                                        "restart" => Some(format!("docker restart {}", dr.container)),
                                        "rm" => Some(format!("docker rm -f {}", dr.container)),
                                        "logs" => Some(format!("docker logs --tail 60 {}", dr.container)),
                                        _ => None,
                                    };
                                    match cmd {
                                        Some(c) => match run_shell_on_target(&dr.target_addr, c, &local_ref).await {
                                            Ok(out) => {
                                                push_log(
                                                    &logs_ref,
                                                    format!("Docker {} {} on {}", dr.action, dr.container, dr.target_addr),
                                                );
                                                ("200 OK", "text/plain", out)
                                            }
                                            Err(e) => ("400 Bad Request", "text/plain", e),
                                        },
                                        None => ("400 Bad Request", "text/plain", "Invalid docker action".to_string()),
                                    }
                                }
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("POST", "/api/docker/deploy") => {
                        match serde_json::from_str::<DockerDeployRequest>(body) {
                            Ok(dr) => {
                                if !matches!(
                                    dr.template.as_str(),
                                    "jellyfin" | "homeassistant" | "ollama" | "syncthing"
                                ) {
                                    ("400 Bad Request", "text/plain", "Unsupported template".to_string())
                                } else {
                                    let cmd = format!("sudo /usr/local/bin/cyangrid-docker-deploy {}", dr.template);
                                    match run_shell_on_target(&dr.target_addr, cmd, &local_ref).await {
                                        Ok(out) => {
                                            push_log(
                                                &logs_ref,
                                                format!("Deployed {} on {}", dr.template, dr.target_addr),
                                            );
                                            ("200 OK", "text/plain", out)
                                        }
                                        Err(e) => ("400 Bad Request", "text/plain", e),
                                    }
                                }
                            }
                            Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                        }
                    }
                    ("POST", "/api/pool") => match serde_json::from_str::<CyanGridSettings>(body) {
                        Ok(new_cfg) => {
                            let clean = new_cfg.normalized();
                            let _ = save_settings(&clean);
                            let mut msgs = Vec::new();
                            match mount_mergerfs_pool(&clean) {
                                Ok(m) => msgs.push(m),
                                Err(e) => msgs.push(format!("mergerfs: {e}")),
                            }
                            match write_snapraid_config(&clean) {
                                Ok(m) => msgs.push(m),
                                Err(e) => msgs.push(format!("snapraid: {e}")),
                            }
                            let joined = msgs.join(" | ");
                            push_log(&logs_ref, joined.clone());
                            ("200 OK", "text/plain", joined)
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/snapraid/sync") => match run_snapraid_cmd("sync") {
                        Ok(msg) => {
                            push_log(&logs_ref, "SnapRAID sync completed".to_string());
                            ("200 OK", "text/plain", msg)
                        }
                        Err(err) => {
                            push_log(&logs_ref, format!("SnapRAID sync error: {err}"));
                            ("400 Bad Request", "text/plain", err)
                        }
                    },
                    ("GET", "/api/snapraid/status") => match run_snapraid_cmd("status") {
                        Ok(msg) => ("200 OK", "text/plain", msg),
                        Err(err) => ("400 Bad Request", "text/plain", err),
                    },
                    ("POST", "/api/link") => match fetch_peer_manifest(body, "tcp").await {
                        Ok(m) => {
                            let id = m.node_id.clone();
                            peers_ref.lock().unwrap().insert(m.addr.clone(), m);
                            let msg = format!("Linked peer {id} ({body})");
                            push_log(&logs_ref, msg.clone());
                            ("200 OK", "text/plain", msg)
                        }
                        Err(e) => ("400 Bad Request", "text/plain", e),
                    },
                    ("POST", "/api/clear-peers") => {
                        peers_ref.lock().unwrap().clear();
                        let msg = "Cleared connected peers list".to_string();
                        push_log(&logs_ref, msg.clone());
                        ("200 OK", "text/plain", msg)
                    }
                    ("POST", "/api/update-cluster") => {
                        let peer_list: Vec<NodeManifest> =
                            peers_ref.lock().unwrap().values().cloned().collect();
                        let task = ComputeTask {
                            task_id: format!("ota-{}", &Uuid::new_v4().to_string()[..8]),
                            kind: TaskKind::ShellCommand {
                                cmd: "sudo /usr/local/bin/cyangrid-update".to_string(),
                                work_dir: None,
                            },
                            token: None,
                        };
                        let mut results = Vec::new();
                        for p in peer_list {
                            match send_task_to_peer(&p.addr, &task).await {
                                Ok(r) => results.push(format!(
                                    "{}: {}",
                                    p.node_id,
                                    r.output.unwrap_or_default()
                                )),
                                Err(e) => results.push(format!("{}: {e}", p.node_id)),
                            }
                        }
                        let local_res = execute_task_local(task, &local_ref);
                        results.push(format!("local: {}", local_res.output.unwrap_or_default()));
                        let out = results.join("\n");
                        push_log(&logs_ref, out.clone());
                        ("200 OK", "text/plain", out)
                    }
                    ("POST", "/api/tasks") => match serde_json::from_str::<TaskRequest>(body) {
                        Ok(tr) => {
                            let started = Instant::now();
                            let job_id = format!("job-{}", &Uuid::new_v4().to_string()[..8]);
                            let local_m = local_ref.lock().unwrap().clone();
                            let peer_list: Vec<NodeManifest> =
                                peers_ref.lock().unwrap().values().cloned().collect();
                            let drained = drain_ref.lock().unwrap().clone();

                            upsert_job(
                                &jobs_ref,
                                JobRecord {
                                    job_id: job_id.clone(),
                                    kind: tr.kind.clone(),
                                    status: "running".to_string(),
                                    nodes_used: vec![],
                                    failovers: 0,
                                    duration_ms: 0,
                                    summary: "Dispatching...".to_string(),
                                },
                            );

                            if tr.kind == "cpu" && (tr.target == "weighted" || tr.target == "all") {
                                let total_end = tr.end.unwrap_or(10_000_000).max(1);
                                let mut eligible: Vec<NodeManifest> = std::iter::once(local_m.clone())
                                    .chain(peer_list.into_iter())
                                    .filter(|n| n.node_role != "storage" && !drained.contains(&n.addr))
                                    .collect();
                                if eligible.is_empty() {
                                    eligible.push(local_m.clone());
                                }

                                let weights: Vec<f64> = eligible.iter().map(compute_node_weight).collect();
                                let weight_sum: f64 = weights.iter().sum::<f64>().max(1.0);

                                let mut cursor = 0u64;
                                let mut slices: Vec<(NodeManifest, u64, u64)> = Vec::new();
                                for (idx, node) in eligible.iter().enumerate() {
                                    let end = if idx + 1 == eligible.len() {
                                        total_end
                                    } else {
                                        let span = ((total_end as f64) * (weights[idx] / weight_sum)).round() as u64;
                                        (cursor + span.max(1)).min(total_end)
                                    };
                                    if cursor < end {
                                        slices.push((node.clone(), cursor, end));
                                        cursor = end;
                                    }
                                }

                                let mut handles = Vec::new();
                                for (idx, (node, start, end)) in slices.into_iter().enumerate() {
                                    let is_local = node.addr == local_m.addr;
                                    let local_clone = Arc::clone(&local_ref);
                                    let jid = job_id.clone();
                                    handles.push(tokio::spawn(async move {
                                        let chunk_task = ComputeTask {
                                            task_id: format!("{jid}-c{idx}"),
                                            kind: TaskKind::SumSquaresRange { start, end },
                                            token: None,
                                        };
                                        let res = if is_local {
                                            Ok(execute_task_local(chunk_task.clone(), &local_clone).value)
                                        } else {
                                            send_task_to_peer(&node.addr, &chunk_task).await.map(|r| r.value)
                                        };
                                        (node, start, end, res)
                                    }));
                                }

                                let mut total_val: u128 = 0;
                                let mut failovers: u32 = 0;
                                let mut nodes_used: Vec<String> = Vec::new();
                                let mut failed_slices: Vec<(u64, u64)> = Vec::new();

                                for h in handles {
                                    if let Ok((node, start, end, res)) = h.await {
                                        match res {
                                            Ok(v) => {
                                                total_val += v;
                                                if !nodes_used.contains(&node.node_id) {
                                                    nodes_used.push(node.node_id);
                                                }
                                            }
                                            Err(_) => {
                                                failed_slices.push((start, end));
                                            }
                                        }
                                    }
                                }

                                for (idx, (start, end)) in failed_slices.into_iter().enumerate() {
                                    failovers += 1;
                                    let retry_task = ComputeTask {
                                        task_id: format!("{job_id}-fo{idx}"),
                                        kind: TaskKind::SumSquaresRange { start, end },
                                        token: None,
                                    };
                                    let lr = execute_task_local(retry_task, &local_ref);
                                    total_val += lr.value;
                                    if !nodes_used.contains(&lr.node_id) {
                                        nodes_used.push(lr.node_id);
                                    }
                                }

                                let dur = started.elapsed().as_millis() as u64;
                                let summary = format!(
                                    "Weighted CPU (0..{total_end}) across {} node(s) -> sum={total_val} ({dur}ms, failovers={failovers})",
                                    nodes_used.len()
                                );
                                upsert_job(
                                    &jobs_ref,
                                    JobRecord {
                                        job_id,
                                        kind: "cpu-weighted".to_string(),
                                        status: "completed".to_string(),
                                        nodes_used,
                                        failovers,
                                        duration_ms: dur,
                                        summary: summary.clone(),
                                    },
                                );
                                push_log(&logs_ref, summary.clone());
                                ("200 OK", "text/plain", summary)
                            } else {
                                let kind = match tr.kind.as_str() {
                                    "cpu" => TaskKind::SumSquaresRange {
                                        start: 0,
                                        end: tr.end.unwrap_or(10_000_000),
                                    },
                                    "gpu" => TaskKind::GpuScaleAdd {
                                        count: 65536,
                                        scale: 3,
                                        bias: 7,
                                        gpu_index: None,
                                    },
                                    _ => TaskKind::ShellCommand {
                                        cmd: tr.cmd.unwrap_or_else(|| "uname -a".to_string()),
                                        work_dir: tr.work_dir,
                                    },
                                };
                                let task = ComputeTask {
                                    task_id: job_id.clone(),
                                    kind,
                                    token: None,
                                };

                                let active_peers: Vec<NodeManifest> = peer_list
                                    .into_iter()
                                    .filter(|p| !drained.contains(&p.addr) && (tr.kind == "shell" || p.node_role != "storage"))
                                    .collect();

                                let target_node = pick_least_busy_node(&local_m, &active_peers);
                                let mut used = Vec::new();
                                let res = if tr.target == "all" {
                                    let mut out = Vec::new();
                                    let lr = execute_task_local(task.clone(), &local_ref);
                                    used.push(lr.node_id.clone());
                                    out.push(format!(
                                        "{}: {}",
                                        lr.node_id,
                                        lr.output.unwrap_or_else(|| lr.value.to_string())
                                    ));
                                    for p in active_peers {
                                        if let Ok(pr) = send_task_to_peer(&p.addr, &task).await {
                                            used.push(pr.node_id.clone());
                                            out.push(format!(
                                                "{}: {}",
                                                pr.node_id,
                                                pr.output.unwrap_or_else(|| pr.value.to_string())
                                            ));
                                        }
                                    }
                                    out.join("\n")
                                } else if target_node.addr == local_m.addr {
                                    let lr = execute_task_local(task, &local_ref);
                                    used.push(lr.node_id.clone());
                                    format!(
                                        "{}: {}",
                                        lr.node_id,
                                        lr.output.unwrap_or_else(|| lr.value.to_string())
                                    )
                                } else {
                                    match send_task_to_peer(&target_node.addr, &task).await {
                                        Ok(pr) => {
                                            used.push(pr.node_id.clone());
                                            format!(
                                                "{}: {}",
                                                pr.node_id,
                                                pr.output.unwrap_or_else(|| pr.value.to_string())
                                            )
                                        }
                                        Err(e) => e,
                                    }
                                };
                                let dur = started.elapsed().as_millis() as u64;
                                upsert_job(
                                    &jobs_ref,
                                    JobRecord {
                                        job_id,
                                        kind: tr.kind,
                                        status: "completed".to_string(),
                                        nodes_used: used,
                                        failovers: 0,
                                        duration_ms: dur,
                                        summary: res.chars().take(180).collect(),
                                    },
                                );
                                push_log(&logs_ref, res.clone());
                                ("200 OK", "text/plain", res)
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid task JSON: {e}")),
                    },
                    _ => ("404 Not Found", "text/plain", "Not Found".to_string()),
                };

                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(resp_body.as_bytes()).await;
            });
        }
    }
}
