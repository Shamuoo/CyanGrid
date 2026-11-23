use crate::manifest::{ComputeTask, NodeManifest, TaskKind};
use crate::net::register_peer;
use crate::settings::{load_settings, mount_mergerfs_pool, save_settings, CyanGridSettings, DiskAssignment};
use crate::worker::{empty_gpu_placeholder, pick_gpu_node, send_task_to_peer};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time;

pub const DEFAULT_WEB_PORT: u16 = 7422;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobLogEntry {
    pub timestamp: String,
    pub summary: String,
}

#[derive(Deserialize)]
struct LinkRequest {
    addr: String,
}

#[derive(Deserialize)]
struct CpuJobRequest {
    end: Option<u64>,
}

#[derive(Deserialize)]
struct GpuJobRequest {
    count: Option<u32>,
    scale: Option<u32>,
    bias: Option<u32>,
    gpu_index: Option<usize>,
}

#[derive(Deserialize)]
struct PoolUpdateRequest {
    pool_mount_path: Option<String>,
    cache_mount_path: Option<String>,
    merge_policy: Option<String>,
    disks: Option<Vec<DiskAssignment>>,
    mount_now: Option<bool>,
}

#[derive(Serialize)]
struct ClusterTotals {
    total_nodes: usize,
    total_cpu_cores: usize,
    budget_cpu_threads: usize,
    total_ram_free_mb: u64,
    budget_ram_mb: u64,
    total_storage_free_mb: u64,
    budget_storage_mb: u64,
    total_gpus: usize,
}

#[derive(Serialize)]
struct StatusResponse<'a> {
    local: &'a NodeManifest,
    peers: Vec<NodeManifest>,
    totals: ClusterTotals,
    settings: CyanGridSettings,
    logs: Vec<JobLogEntry>,
}

fn count_active_gpus(node: &NodeManifest) -> usize {
    let list_count = node.gpus.iter().filter(|g| g.present).count();
    if list_count > 0 {
        list_count
    } else if node.gpu.present {
        1
    } else {
        0
    }
}

fn compute_totals(
    local: &NodeManifest,
    peers: &[NodeManifest],
    settings: &CyanGridSettings,
) -> ClusterTotals {
    let mut cores = local.cpu_cores;
    let mut ram = local.ram_free_mb;
    let mut storage = local.storage_free_mb;
    let mut gpus = count_active_gpus(local);

    for p in peers {
        cores += p.cpu_cores;
        ram += p.ram_free_mb;
        storage += p.storage_free_mb;
        gpus += count_active_gpus(p);
    }

    ClusterTotals {
        total_nodes: 1 + peers.len(),
        total_cpu_cores: cores,
        budget_cpu_threads: settings.allowed_cpu_threads(cores),
        total_ram_free_mb: ram,
        budget_ram_mb: settings.allowed_ram_mb(ram),
        total_storage_free_mb: storage,
        budget_storage_mb: settings.allowed_storage_mb(storage),
        total_gpus: gpus,
    }
}

fn push_log(logs: &Arc<Mutex<Vec<JobLogEntry>>>, summary: String) {
    if let Ok(mut g) = logs.lock() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| format!("{}s", d.as_secs()))
            .unwrap_or_else(|_| "0s".to_string());
        g.insert(0, JobLogEntry { timestamp: ts, summary });
        if g.len() > 50 {
            g.truncate(50);
        }
    }
}

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>CyanGrid — Node & Cluster Control</title>
  <style>
    body { font-family: system-ui, -apple-system, sans-serif; background: #0f172a; color: #e2e8f0; margin: 0; padding: 24px; }
    h1 { margin: 0 0 6px; font-size: 1.5rem; color: #38bdf8; }
    .sub { color: #94a3b8; margin-bottom: 20px; font-size: 0.9rem; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(220px, 1fr)); gap: 16px; margin-bottom: 20px; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 16px; }
    .card h2 { margin: 0 0 12px; font-size: 1.05rem; color: #f8fafc; }
    .stat-label { font-size: 0.78rem; color: #94a3b8; text-transform: uppercase; letter-spacing: 0.04em; }
    .stat-val { font-size: 1.35rem; font-weight: 700; color: #38bdf8; margin-top: 4px; }
    .stat-sub { font-size: 0.78rem; color: #94a3b8; margin-top: 2px; }
    table { width: 100%; border-collapse: collapse; font-size: 0.88rem; }
    th, td { text-align: left; padding: 8px; border-bottom: 1px solid #334155; }
    th { color: #94a3b8; font-weight: 600; }
    input, select, button, label { padding: 8px 10px; border-radius: 6px; font-size: 0.9rem; }
    input[type="number"], input[type="text"], select { background: #0f172a; color: #f8fafc; border: 1px solid #475569; }
    button { background: #0284c7; color: #fff; border: none; cursor: pointer; font-weight: 600; }
    button:hover { background: #0369a1; }
    button.secondary { background: #334155; }
    button.secondary:hover { background: #475569; }
    .row { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; margin-bottom: 10px; }
    .log { font-family: ui-monospace, monospace; font-size: 0.82rem; max-height: 240px; overflow-y: auto; background: #0f172a; padding: 10px; border-radius: 8px; }
    .log div { padding: 4px 0; border-bottom: 1px solid #1e293b; }
    .badge { display: inline-block; padding: 2px 8px; border-radius: 999px; font-size: 0.75rem; background: #065f46; color: #6ee7b7; }
    footer { margin-top: 28px; padding-top: 12px; border-top: 1px solid #1e293b; color: #64748b; font-size: 0.78rem; text-align: right; }
  </style>
</head>
<body>
  <h1>CyanGrid Cluster Console</h1>
  <div class="sub" id="local-info">Loading local node...</div>

  <div class="grid">
    <div class="card">
      <div class="stat-label">Combined CPU Cores</div>
      <div class="stat-val" id="tot-cores">0</div>
      <div class="stat-sub" id="budget-cores">Budget: 0 threads</div>
    </div>
    <div class="card">
      <div class="stat-label">Combined Free RAM</div>
      <div class="stat-val" id="tot-ram">0 MB</div>
      <div class="stat-sub" id="budget-ram">Budget: 0 MB</div>
    </div>
    <div class="card">
      <div class="stat-label">Combined Free Storage</div>
      <div class="stat-val" id="tot-storage">0 MB</div>
      <div class="stat-sub" id="budget-storage">Budget: 0 MB</div>
    </div>
    <div class="card">
      <div class="stat-label">Active GPUs / Nodes</div>
      <div class="stat-val" id="tot-gpus-nodes">0 / 1</div>
      <div class="stat-sub" id="hotkey-hint">Boot hotkey: Ctrl+Alt+S (or F2)</div>
    </div>
  </div>

  <div class="grid">
    <div class="card">
      <h2>Link Node Directly</h2>
      <div class="row">
        <input id="peer-addr" placeholder="e.g. 192.168.1.52:7421" />
        <button onclick="linkPeer()">Link Peer</button>
      </div>
      <div class="sub" style="margin:0">Auto-discovers peers via UDP & LAN scan; manual TCP link also supported.</div>
    </div>

    <div class="card">
      <h2>Dispatch & Discovery Controls</h2>
      <div class="row">
        <input id="cpu-end" type="number" value="10000000" style="width:140px" />
        <button onclick="runCpu()">Run Split CPU Job</button>
      </div>
      <div class="row">
        <button onclick="runGpu()">Run Multi-GPU Compute</button>
        <button class="secondary" onclick="scanNow()">Scan Network</button>
        <button class="secondary" onclick="clearPeers()">Clear Peers</button>
      </div>
    </div>

    <div class="card">
      <h2>System Resource & Boot Settings</h2>
      <div class="row">
        <label>Resource Cap %:</label>
        <input id="cfg-cap" type="number" min="10" max="95" value="90" style="width:76px" />
        <label><input id="cfg-rust" type="checkbox" checked /> Auto Rust</label>
      </div>
      <div class="row">
        <input id="cfg-hotkey" type="text" value="Ctrl+Alt+S (or F2)" style="width:170px" />
        <button onclick="saveSettings()">Save Settings</button>
      </div>
    </div>
  </div>

  <div class="card" style="margin-bottom: 20px;">
    <h2>Cluster Disk Pool (Unraid Roles + mergerfs)</h2>
    <div class="row">
      <input id="pool-mount" type="text" value="/mnt/cyangrid/pool" style="width:180px" placeholder="Pool mount" />
      <input id="cache-mount" type="text" value="/mnt/cyangrid/cache" style="width:180px" placeholder="Cache mount" />
      <select id="merge-policy">
        <option value="mfs">Most Free Space (mfs)</option>
        <option value="epmfs">Existing Path MFS (epmfs)</option>
        <option value="ff">First Found (ff)</option>
      </select>
    </div>
    <div class="row">
      <input id="disk-path" type="text" placeholder="/mnt/disks/disk1" style="width:180px" />
      <select id="disk-role">
        <option value="pool">Pool Disk</option>
        <option value="cache">Cache Disk</option>
        <option value="ignore">Ignore</option>
      </select>
      <button class="secondary" onclick="addDiskRow()">Add Disk</button>
      <button onclick="applyPool(true)">Save & Mount mergerfs</button>
    </div>
    <table>
      <thead>
        <tr><th>Mount Path</th><th>Role</th><th>Action</th></tr>
      </thead>
      <tbody id="disks-body"></tbody>
    </table>
  </div>

  <div class="card" style="margin-bottom: 20px;">
    <h2>Connected Nodes (<span id="peer-count">0</span> peers)</h2>
    <table>
      <thead>
        <tr>
          <th>Node ID</th>
          <th>Address</th>
          <th>Arch</th>
          <th>CPU Cores</th>
          <th>Free RAM</th>
          <th>Free Storage</th>
          <th>GPUs</th>
        </tr>
      </thead>
      <tbody id="peers-body"></tbody>
    </table>
  </div>

  <div class="card">
    <h2>Cluster Event & Job Log</h2>
    <div class="log" id="logs"></div>
  </div>

  <footer>Designed by Cyan Tech</footer>

  <script>
    let settingsLoadedOnce = false;
    let diskRows = [];

    function fmtMb(mb) {
      if (mb >= 1024 * 1024) return (mb / (1024 * 1024)).toFixed(2) + ' TB';
      if (mb >= 1024) return (mb / 1024).toFixed(1) + ' GB';
      return mb + ' MB';
    }

    function fmtGpus(node) {
      if (Array.isArray(node.gpus) && node.gpus.length > 0 && node.gpus[0].present) {
        return node.gpus.map(g => `${g.name} [${g.backend}]`).join(', ');
      }
      return `${node.gpu.name} (${node.gpu.backend})`;
    }

    function renderDisks() {
      const tb = document.getElementById('disks-body');
      tb.innerHTML = '';
      diskRows.forEach((d, idx) => {
        const tr = document.createElement('tr');
        tr.innerHTML = `<td>${d.mount_path}</td><td>${d.role}</td><td><button class="secondary" onclick="removeDisk(${idx})">Remove</button></td>`;
        tb.appendChild(tr);
      });
    }

    function addDiskRow() {
      const p = document.getElementById('disk-path').value.trim();
      const r = document.getElementById('disk-role').value;
      if (!p) return;
      diskRows.push({ mount_path: p, role: r });
      document.getElementById('disk-path').value = '';
      renderDisks();
    }

    function removeDisk(idx) {
      diskRows.splice(idx, 1);
      renderDisks();
    }

    async function applyPool(mountNow) {
      const payload = {
        pool_mount_path: document.getElementById('pool-mount').value.trim(),
        cache_mount_path: document.getElementById('cache-mount').value.trim(),
        merge_policy: document.getElementById('merge-policy').value,
        disks: diskRows,
        mount_now: mountNow
      };
      const r = await fetch('/api/pool', {
        method: 'POST',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify(payload)
      });
      alert(await r.text());
      refresh();
    }

    async function refresh() {
      const res = await fetch('/api/status');
      const data = await res.json();
      const loc = data.local;
      document.getElementById('local-info').innerHTML =
        `<span class="badge">ONLINE</span> <b>${loc.node_id}</b> (${loc.addr}) • ${loc.arch} • ${loc.cpu_cores} cores • ${fmtMb(loc.ram_free_mb)} free RAM • ${fmtMb(loc.storage_free_mb)} free storage • GPUs: ${fmtGpus(loc)}`;

      document.getElementById('tot-cores').textContent = data.totals.total_cpu_cores;
      document.getElementById('budget-cores').textContent = `Budget (${data.settings.resource_cap_pct}%): ${data.totals.budget_cpu_threads} threads`;
      document.getElementById('tot-ram').textContent = fmtMb(data.totals.total_ram_free_mb);
      document.getElementById('budget-ram').textContent = `Budget: ${fmtMb(data.totals.budget_ram_mb)}`;
      document.getElementById('tot-storage').textContent = fmtMb(data.totals.total_storage_free_mb);
      document.getElementById('budget-storage').textContent = `Budget: ${fmtMb(data.totals.budget_storage_mb)}`;
      document.getElementById('tot-gpus-nodes').textContent = `${data.totals.total_gpus} / ${data.totals.total_nodes}`;
      document.getElementById('hotkey-hint').textContent = `Boot hotkey: ${data.settings.hotkey_combo}`;

      if (!settingsLoadedOnce) {
        document.getElementById('cfg-cap').value = data.settings.resource_cap_pct;
        document.getElementById('cfg-rust').checked = data.settings.auto_install_rust;
        document.getElementById('cfg-hotkey').value = data.settings.hotkey_combo;
        document.getElementById('cpu-end').value = data.settings.default_cpu_end;
        document.getElementById('pool-mount').value = data.settings.pool_mount_path;
        document.getElementById('cache-mount').value = data.settings.cache_mount_path;
        document.getElementById('merge-policy').value = data.settings.merge_policy;
        diskRows = Array.isArray(data.settings.disks) ? data.settings.disks : [];
        renderDisks();
        settingsLoadedOnce = true;
      }

      document.getElementById('peer-count').textContent = data.peers.length;
      const tbody = document.getElementById('peers-body');
      tbody.innerHTML = '';
      for (const p of data.peers) {
        const tr = document.createElement('tr');
        tr.innerHTML = `<td>${p.node_id}</td><td>${p.addr}</td><td>${p.arch}</td><td>${p.cpu_cores}</td><td>${fmtMb(p.ram_free_mb)}</td><td>${fmtMb(p.storage_free_mb)}</td><td>${fmtGpus(p)}</td>`;
        tbody.appendChild(tr);
      }

      const logsDiv = document.getElementById('logs');
      logsDiv.innerHTML = data.logs.map(l => `<div>[${l.timestamp}] ${l.summary}</div>`).join('');
    }

    async function saveSettings() {
      const current = await (await fetch('/api/settings')).json();
      current.resource_cap_pct = Number(document.getElementById('cfg-cap').value || 90);
      current.auto_install_rust = document.getElementById('cfg-rust').checked;
      current.hotkey_combo = document.getElementById('cfg-hotkey').value.trim() || 'Ctrl+Alt+S (or F2)';
      current.default_cpu_end = Number(document.getElementById('cpu-end').value || 10000000);
      const r = await fetch('/api/settings', {
        method: 'POST',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify(current)
      });
      alert(await r.text());
      settingsLoadedOnce = false;
      refresh();
    }

    async function linkPeer() {
      const addr = document.getElementById('peer-addr').value.trim();
      if (!addr) return;
      const r = await fetch('/api/link', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({addr}) });
      alert(await r.text());
      refresh();
    }

    async function runCpu() {
      const end = Number(document.getElementById('cpu-end').value || 10000000);
      const r = await fetch('/api/run-cpu', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({end}) });
      alert(await r.text());
      refresh();
    }

    async function runGpu() {
      const r = await fetch('/api/run-gpu', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({count:262144, scale:3, bias:1, gpu_index:null}) });
      alert(await r.text());
      refresh();
    }

    async function scanNow() {
      const r = await fetch('/api/scan-now', { method: 'POST' });
      alert(await r.text());
      refresh();
    }

    async function clearPeers() {
      const r = await fetch('/api/clear-peers', { method: 'POST' });
      alert(await r.text());
      refresh();
    }

    refresh();
    setInterval(refresh, 3000);
  </script>
</body>
</html>
"##;

pub async fn start_web_server(
    web_port: u16,
    local_manifest: NodeManifest,
    peers_list: Arc<Mutex<Vec<NodeManifest>>>,
    peer_count: Arc<AtomicUsize>,
) {
    let addr = format!("0.0.0.0:{web_port}");
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => {
            println!("[WEB UI] Listening at http://0.0.0.0:{web_port}");
            l
        }
        Err(e) => {
            eprintln!("\n[WEB UI WARN] Failed to bind {addr}: {e}");
            return;
        }
    };

    let logs: Arc<Mutex<Vec<JobLogEntry>>> = Arc::new(Mutex::new(Vec::new()));

    loop {
        let (mut socket, _) = match listener.accept().await {
            Ok(c) => c,
            Err(_) => continue,
        };

        let local = local_manifest.clone();
        let peers = Arc::clone(&peers_list);
        let pcount = Arc::clone(&peer_count);
        let logs_ref = Arc::clone(&logs);

        tokio::spawn(async move {
            let mut reader = BufReader::new(&mut socket);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).await.is_err() {
                return;
            }

            let mut content_len: usize = 0;
            loop {
                let mut hdr = String::new();
                if reader.read_line(&mut hdr).await.is_err() || hdr == "\r\n" || hdr.is_empty() {
                    break;
                }
                if let Some(val) = hdr.to_lowercase().strip_prefix("content-length:") {
                    content_len = val.trim().parse().unwrap_or(0);
                }
            }

            let mut body = vec![0_u8; content_len.min(65536)];
            if content_len > 0 && content_len <= 65536 {
                let _ = reader.read_exact(&mut body).await;
            }
            let body_str = String::from_utf8_lossy(&body).to_string();

            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let path = parts.next().unwrap_or("/");

            let (status, content_type, resp_body) = match (method, path) {
                ("GET", "/") => ("200 OK", "text/html; charset=utf-8", DASHBOARD_HTML.to_string()),
                ("GET", "/api/settings") => {
                    let cfg = load_settings();
                    let payload = serde_json::to_string(&cfg).unwrap_or_else(|_| "{}".to_string());
                    ("200 OK", "application/json", payload)
                }
                ("POST", "/api/settings") => {
                    match serde_json::from_str::<CyanGridSettings>(&body_str) {
                        Ok(incoming) => {
                            let clean = incoming.normalized();
                            match save_settings(&clean) {
                                Ok(()) => {
                                    let msg = format!(
                                        "Saved settings (Resource Cap: {}%, Auto Rust: {})",
                                        clean.resource_cap_pct, clean.auto_install_rust
                                    );
                                    push_log(&logs_ref, msg.clone());
                                    ("200 OK", "text/plain", msg)
                                }
                                Err(e) => ("500 Internal Server Error", "text/plain", e),
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    }
                }
                ("POST", "/api/pool") => match serde_json::from_str::<PoolUpdateRequest>(&body_str) {
                    Ok(req) => {
                        let mut cfg = load_settings();
                        if let Some(p) = req.pool_mount_path {
                            cfg.pool_mount_path = p;
                        }
                        if let Some(c) = req.cache_mount_path {
                            cfg.cache_mount_path = c;
                        }
                        if let Some(mp) = req.merge_policy {
                            cfg.merge_policy = mp;
                        }
                        if let Some(d) = req.disks {
                            cfg.disks = d;
                        }
                        let clean = cfg.normalized();
                        if let Err(e) = save_settings(&clean) {
                            return ("500 Internal Server Error", "text/plain", e);
                        }

                        if req.mount_now.unwrap_or(true) {
                            match mount_mergerfs_pool(&clean) {
                                Ok(msg) => {
                                    push_log(&logs_ref, msg.clone());
                                    ("200 OK", "text/plain", msg)
                                }
                                Err(err) => {
                                    push_log(&logs_ref, format!("Pool warning: {err}"));
                                    ("400 Bad Request", "text/plain", err)
                                }
                            }
                        } else {
                            let msg = "Saved Unraid-style disk assignments".to_string();
                            push_log(&logs_ref, msg.clone());
                            ("200 OK", "text/plain", msg)
                        }
                    }
                    Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                },
                ("GET", "/api/status") => {
                    let settings = load_settings();
                    let p_vec = peers.lock().map(|g| g.clone()).unwrap_or_default();
                    let totals = compute_totals(&local, &p_vec, &settings);
                    let l_vec = logs_ref.lock().map(|g| g.clone()).unwrap_or_default();
                    let payload = serde_json::to_string(&StatusResponse {
                        local: &local,
                        peers: p_vec,
                        totals,
                        settings,
                        logs: l_vec,
                    })
                    .unwrap_or_else(|_| "{}".to_string());
                    ("200 OK", "application/json", payload)
                }
                ("POST", "/api/scan-now") => {
                    let local_ip = local.addr.split(':').next().unwrap_or("127.0.0.1");
                    let mut targets = vec![
                        "127.0.0.1:7421".to_string(),
                        "127.0.0.1:7422".to_string(),
                    ];
                    if let Ok(ip) = local_ip.parse::<std::net::Ipv4Addr>() {
                        let [a, b, c, _] = ip.octets();
                        for host in 1..=254_u8 {
                            let cand = std::net::Ipv4Addr::new(a, b, c, host);
                            if cand != ip {
                                targets.push(format!("{cand}:7421"));
                            }
                        }
                    }

                    let mut found = 0_usize;
                    for batch in targets.chunks(32) {
                        let mut futs = Vec::new();
                        for addr in batch {
                            let target = addr.clone();
                            let local_addr = local.addr.clone();
                            let peers_ref = Arc::clone(&peers);
                            let count_ref = Arc::clone(&pcount);
                            futs.push(tokio::spawn(async move {
                                if target == local_addr {
                                    return false;
                                }
                                if time::timeout(
                                    std::time::Duration::from_millis(160),
                                    TcpStream::connect(&target),
                                )
                                .await
                                .is_ok()
                                {
                                    let ping = ComputeTask {
                                        task_id: "manual-scan".to_string(),
                                        kind: TaskKind::SumSquaresRange { start: 0, end: 4 },
                                    };
                                    if time::timeout(
                                        std::time::Duration::from_millis(500),
                                        send_task_to_peer(&target, &ping),
                                    )
                                    .await
                                    .is_ok()
                                    {
                                        let gpu = empty_gpu_placeholder();
                                        register_peer(
                                            NodeManifest {
                                                node_id: format!("peer-{target}"),
                                                addr: target.clone(),
                                                arch: "discovered".to_string(),
                                                cpu_cores: 0,
                                                ram_free_mb: 0,
                                                storage_free_mb: 0,
                                                gpu: gpu.clone(),
                                                gpus: vec![gpu],
                                            },
                                            &peers_ref,
                                            &count_ref,
                                        );
                                        return true;
                                    }
                                }
                                false
                            }));
                        }
                        for f in futs {
                            if let Ok(true) = f.await {
                                found += 1;
                            }
                        }
                    }

                    let msg = format!("Network scan finished ({found} peer(s) reached)");
                    push_log(&logs_ref, msg.clone());
                    ("200 OK", "text/plain", msg)
                }
                ("POST", "/api/link") => match serde_json::from_str::<LinkRequest>(&body_str) {
                    Ok(req) => {
                        let ping_task = ComputeTask {
                            task_id: "link-probe".to_string(),
                            kind: TaskKind::SumSquaresRange { start: 0, end: 10 },
                        };
                        match send_task_to_peer(&req.addr, &ping_task).await {
                            Ok(res) => {
                                let gpu = empty_gpu_placeholder();
                                let linked = NodeManifest {
                                    node_id: format!("peer-{}", req.addr),
                                    addr: req.addr.clone(),
                                    arch: "linked".to_string(),
                                    cpu_cores: 0,
                                    ram_free_mb: 0,
                                    storage_free_mb: 0,
                                    gpu: gpu.clone(),
                                    gpus: vec![gpu],
                                };
                                register_peer(linked, &peers, &pcount);
                                let msg = format!(
                                    "Linked {} (probe {} ms)",
                                    req.addr, res.duration_ms
                                );
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            }
                            Err(e) => (
                                "400 Bad Request",
                                "text/plain",
                                format!("Link failed: {e}"),
                            ),
                        }
                    }
                    Err(e) => (
                        "400 Bad Request",
                        "text/plain",
                        format!("Invalid JSON: {e}"),
                    ),
                },
                ("POST", "/api/run-cpu") => {
                    let end = serde_json::from_str::<CpuJobRequest>(&body_str)
                        .ok()
                        .and_then(|r| r.end)
                        .unwrap_or_else(|| load_settings().default_cpu_end)
                        .max(1);

                    let p_vec = peers.lock().map(|g| g.clone()).unwrap_or_default();
                    let mut targets = vec![(local.node_id.clone(), local.addr.clone())];
                    for p in p_vec {
                        targets.push((p.node_id, p.addr));
                    }

                    let chunks = targets.len().max(1) as u64;
                    let step = end / chunks;
                    let mut total: u128 = 0;

                    for (idx, (nid, addr)) in targets.into_iter().enumerate() {
                        let start = idx as u64 * step;
                        let c_end = if idx as u64 + 1 == chunks {
                            end
                        } else {
                            (idx as u64 + 1) * step
                        };
                        let task = ComputeTask {
                            task_id: format!("web-cpu-{idx}"),
                            kind: TaskKind::SumSquaresRange { start, end: c_end },
                        };
                        match send_task_to_peer(&addr, &task).await {
                            Ok(r) => total += r.value,
                            Err(e) => push_log(&logs_ref, format!("Chunk error on {nid}: {e}")),
                        }
                    }

                    let summary =
                        format!("CPU job (0..{end}) across {chunks} node(s) -> total={total}");
                    push_log(&logs_ref, summary.clone());
                    ("200 OK", "text/plain", summary)
                }
                ("POST", "/api/run-gpu") => {
                    let req = serde_json::from_str::<GpuJobRequest>(&body_str).unwrap_or(
                        GpuJobRequest {
                            count: Some(262_144),
                            scale: Some(3),
                            bias: Some(1),
                            gpu_index: None,
                        },
                    );
                    let p_vec = peers.lock().map(|g| g.clone()).unwrap_or_default();
                    let gpu_node = pick_gpu_node(&local, &p_vec);
                    let task = ComputeTask {
                        task_id: "web-gpu-multi-0".to_string(),
                        kind: TaskKind::GpuScaleAdd {
                            count: req.count.unwrap_or(262_144),
                            scale: req.scale.unwrap_or(3),
                            bias: req.bias.unwrap_or(1),
                            gpu_index: req.gpu_index,
                        },
                    };
                    match send_task_to_peer(&gpu_node.addr, &task).await {
                        Ok(res) => {
                            let summary = format!(
                                "GPU job on {} -> sum={}, time={} ms",
                                gpu_node.node_id, res.value, res.duration_ms
                            );
                            push_log(&logs_ref, summary.clone());
                            ("200 OK", "text/plain", summary)
                        }
                        Err(e) => (
                            "500 Internal Server Error",
                            "text/plain",
                            format!("GPU job failed: {e}"),
                        ),
                    }
                }
                ("POST", "/api/clear-peers") => {
                    if let Ok(mut g) = peers.lock() {
                        g.clear();
                    }
                    pcount.store(0, Ordering::Relaxed);
                    let msg = "Cleared connected peers list".to_string();
                    push_log(&logs_ref, msg.clone());
                    ("200 OK", "text/plain", msg)
                }
                _ => ("404 Not Found", "text/plain", "Not Found".to_string()),
            };

            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        });
    }
}
