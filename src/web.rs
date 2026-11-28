use crate::manifest::{ComputeTask, NodeManifest, TaskKind};
use crate::net::register_peer;
use crate::settings::{load_settings, mount_mergerfs_pool, save_settings, CyanGridSettings, DiskAssignment};
use crate::worker::{fetch_peer_manifest, pick_gpu_node, pick_least_busy_node, send_task_to_peer};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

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
}

#[derive(Deserialize)]
struct PoolUpdateRequest {
    pool_mount_path: String,
    cache_mount_path: String,
    merge_policy: String,
    disks: Vec<DiskAssignment>,
}

#[derive(Deserialize)]
struct SetTaskRequest {
    name: Option<String>,
    kind: String,   // "shell", "cpu", or "gpu"
    target: String, // "auto", "all", or specific node_id
    cmd: Option<String>,
    work_dir: Option<String>,
    end: Option<u64>,
}

#[derive(Serialize)]
struct StatusResponse<'a> {
    local: &'a NodeManifest,
    peers: Vec<NodeManifest>,
    logs: Vec<JobLogEntry>,
    settings: CyanGridSettings,
}

fn push_log(logs: &Arc<Mutex<Vec<JobLogEntry>>>, summary: String) {
    if let Ok(mut g) = logs.lock() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| format!("{}s", d.as_secs()))
            .unwrap_or_else(|_| "0s".to_string());
        g.insert(0, JobLogEntry { timestamp: ts, summary });
        if g.len() > 60 {
            g.truncate(60);
        }
    }
}

const SETTINGS_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>CyanGrid — Node Settings</title>
  <style>
    body { font-family: system-ui, -apple-system, sans-serif; background: #0f172a; color: #e2e8f0; margin: 0; padding: 24px; display: flex; justify-content: center; }
    .wrap { width: 100%; max-width: 520px; background: #1e293b; border: 1px solid #334155; border-radius: 12px; padding: 22px; }
    h1 { margin: 0 0 4px; font-size: 1.4rem; color: #38bdf8; }
    .sub { color: #94a3b8; font-size: 0.88rem; margin-bottom: 18px; }
    .field { margin-bottom: 14px; }
    label { display: block; font-size: 0.85rem; color: #cbd5e1; margin-bottom: 5px; font-weight: 600; }
    input[type="text"], input[type="password"], input[type="number"], select { width: 100%; box-sizing: border-box; padding: 10px; border-radius: 8px; border: 1px solid #475569; background: #0f172a; color: #f8fafc; font-size: 0.95rem; }
    input[type="range"] { width: 100%; accent-color: #38bdf8; }
    .row { display: flex; gap: 10px; }
    .row > div { flex: 1; }
    .check { display: flex; align-items: center; gap: 8px; margin: 14px 0 18px; font-size: 0.92rem; }
    .actions { display: flex; gap: 10px; }
    button, a.btn { flex: 1; text-align: center; text-decoration: none; padding: 11px; border-radius: 8px; border: none; font-size: 0.95rem; font-weight: 600; cursor: pointer; }
    button.primary { background: #0284c7; color: #fff; }
    button.primary:hover { background: #0369a1; }
    a.btn { background: #334155; color: #e2e8f0; }
    a.btn:hover { background: #475569; }
    #msg { margin-top: 14px; font-size: 0.88rem; color: #6ee7b7; min-height: 1.2em; }
    .foot { margin-top: 18px; font-size: 0.78rem; color: #64748b; text-align: center; }
  </style>
</head>
<body>
  <div class="wrap">
    <h1>Node Settings</h1>
    <div class="sub">Simple configuration for this CyanGrid node.</div>

    <div class="field">
      <label for="node_name">Node Name</label>
      <input id="node_name" type="text" placeholder="e.g. workshop-node" />
    </div>

    <div class="field">
      <label for="node_role">Node Edition / Role</label>
      <select id="node_role">
        <option value="node">Node OS (Headless Worker — Prioritized First)</option>
        <option value="terminal">Terminal OS (Desktop Workstation — Overflow Worker)</option>
      </select>
    </div>

    <div class="field">
      <label for="cluster_token">Cluster Security Token (blank = open LAN)</label>
      <input id="cluster_token" type="password" placeholder="Optional shared secret" />
    </div>

    <div class="field">
      <label for="cap">Resource Cap: <span id="cap-val">90</span>% <span style="color:#94a3b8;font-weight:400">(leaves room for OS)</span></label>
      <input id="cap" type="range" min="10" max="95" value="90" oninput="document.getElementById('cap-val').textContent=this.value" />
    </div>

    <div class="row">
      <div class="field">
        <label for="task_port">Task Port</label>
        <input id="task_port" type="number" value="7421" />
      </div>
      <div class="field">
        <label for="web_port">Web UI Port</label>
        <input id="web_port" type="number" value="7422" />
      </div>
    </div>

    <div class="field">
      <label for="merge_policy">Storage Pool Policy (mergerfs)</label>
      <select id="merge_policy">
        <option value="mfs">Most Free Space (mfs)</option>
        <option value="epmfs">Existing Path, Most Free Space (epmfs)</option>
        <option value="ff">First Found (ff)</option>
      </select>
    </div>

    <div class="field">
      <label for="pool_mount_path">Storage Pool Mount Path</label>
      <input id="pool_mount_path" type="text" value="/mnt/cyangrid/pool" />
    </div>

    <label class="check">
      <input id="auto_install_rust" type="checkbox" />
      Auto-install Rust toolchain if missing
    </label>

    <div class="actions">
      <button class="primary" onclick="save()">Save Settings</button>
      <a class="btn" href="/">Back to Cluster</a>
    </div>
    <div id="msg"></div>
    <div class="foot">Designed by Cyan Tech</div>
  </div>

  <script>
    let currentCfg = {};
    async function load() {
      currentCfg = await (await fetch('/api/settings')).json();
      document.getElementById('node_name').value = currentCfg.node_name || '';
      document.getElementById('node_role').value = currentCfg.node_role || 'node';
      document.getElementById('cluster_token').value = currentCfg.cluster_token || '';
      document.getElementById('cap').value = currentCfg.resource_cap_pct || 90;
      document.getElementById('cap-val').textContent = currentCfg.resource_cap_pct || 90;
      document.getElementById('task_port').value = currentCfg.task_port || 7421;
      document.getElementById('web_port').value = currentCfg.web_port || 7422;
      document.getElementById('merge_policy').value = currentCfg.merge_policy || 'mfs';
      document.getElementById('pool_mount_path').value = currentCfg.pool_mount_path || '/mnt/cyangrid/pool';
      document.getElementById('auto_install_rust').checked = !!currentCfg.auto_install_rust;
    }

    async function save() {
      const payload = {
        ...currentCfg,
        node_name: document.getElementById('node_name').value.trim(),
        node_role: document.getElementById('node_role').value,
        cluster_token: document.getElementById('cluster_token').value.trim(),
        resource_cap_pct: Number(document.getElementById('cap').value || 90),
        task_port: Number(document.getElementById('task_port').value || 7421),
        web_port: Number(document.getElementById('web_port').value || 7422),
        merge_policy: document.getElementById('merge_policy').value,
        pool_mount_path: document.getElementById('pool_mount_path').value.trim() || '/mnt/cyangrid/pool',
        auto_install_rust: document.getElementById('auto_install_rust').checked
      };
      const res = await fetch('/api/settings', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload)
      });
      document.getElementById('msg').textContent = await res.text();
      load();
    }
    load();
  </script>
</body>
</html>
"##;

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>CyanGrid — Cluster Console</title>
  <style>
    body { font-family: system-ui, -apple-system, sans-serif; background: #0f172a; color: #e2e8f0; margin: 0; padding: 24px; }
    h1 { margin: 0 0 6px; font-size: 1.5rem; color: #38bdf8; }
    .sub { color: #94a3b8; margin-bottom: 16px; font-size: 0.9rem; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 14px; margin-bottom: 18px; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 16px; }
    .card h2 { margin: 0 0 10px; font-size: 1.02rem; color: #f8fafc; }
    .stat { font-size: 1.5rem; font-weight: 700; color: #38bdf8; }
    .stat-sub { font-size: 0.8rem; color: #94a3b8; margin-top: 3px; }
    table { width: 100%; border-collapse: collapse; font-size: 0.86rem; }
    th, td { text-align: left; padding: 8px; border-bottom: 1px solid #334155; vertical-align: top; }
    th { color: #94a3b8; font-weight: 600; }
    input, select, button { padding: 8px 10px; border-radius: 6px; border: 1px solid #475569; font-size: 0.88rem; }
    input, select { background: #0f172a; color: #f8fafc; }
    button { background: #0284c7; color: #fff; border: none; cursor: pointer; font-weight: 600; }
    button:hover { background: #0369a1; }
    button.danger { background: #b91c1c; }
    .row { display: flex; gap: 8px; flex-wrap: wrap; margin-bottom: 10px; align-items: center; }
    .log { font-family: ui-monospace, monospace; font-size: 0.82rem; max-height: 220px; overflow-y: auto; background: #0f172a; padding: 10px; border-radius: 8px; }
    .log div { padding: 4px 0; border-bottom: 1px solid #1e293b; }
    .badge { display: inline-block; padding: 2px 7px; border-radius: 999px; font-size: 0.72rem; background: #065f46; color: #6ee7b7; font-weight: 600; }
    .foot { margin-top: 20px; font-size: 0.8rem; color: #64748b; text-align: center; }
  </style>
</head>
<body>
  <h1>CyanGrid Cluster Console</h1>
  <div style="margin-bottom:10px;"><a href="/settings" style="color:#38bdf8;text-decoration:none;font-weight:600;">⚙ Open Simple Node Settings</a></div>
  <div class="sub" id="local-info">Loading local node...</div>

  <div class="grid">
    <div class="card"><h2>Combined CPU Cores</h2><div class="stat" id="tot-cores">0</div><div class="stat-sub" id="cap-label">Cap: 90%</div></div>
    <div class="card"><h2>Combined Free RAM</h2><div class="stat" id="tot-ram">0 MB</div><div class="stat-sub">Across all online devices</div></div>
    <div class="card"><h2>Combined Free Storage</h2><div class="stat" id="tot-storage">0 GB</div><div class="stat-sub">Unified cluster capacity</div></div>
    <div class="card"><h2>Active GPUs</h2><div class="stat" id="tot-gpus">0</div><div class="stat-sub">wgpu compute adapters</div></div>
  </div>

  <div class="card" style="margin-bottom: 18px;">
    <h2>All Connected Devices (<span id="device-count">1</span> online)</h2>
    <div style="overflow-x:auto;">
      <table>
        <thead>
          <tr>
            <th>Device / Node ID</th>
            <th>Link & Ping</th>
            <th>Address & NICs</th>
            <th>Arch</th>
            <th>CPU (Cores & Load)</th>
            <th>RAM (Free / Total)</th>
            <th>Storage (Free / Total)</th>
            <th>GPUs</th>
            <th>Uptime</th>
          </tr>
        </thead>
        <tbody id="devices-body"></tbody>
      </table>
    </div>
  </div>

  <div class="card" style="margin-bottom: 18px;">
    <h2>Set & Run Cluster Task</h2>
    <div class="row">
      <input id="task-name" type="text" placeholder="Task name (e.g. render-job)" style="width:180px" />
      <select id="task-kind">
        <option value="shell">Linux Command / App</option>
        <option value="cpu">CPU Compute</option>
        <option value="gpu">GPU Compute (wgpu)</option>
      </select>
      <select id="task-target">
        <option value="auto">Auto (Least Busy Headless Node)</option>
        <option value="all">All Connected Nodes</option>
      </select>
    </div>
    <div class="row">
      <input id="task-cmd" type="text" placeholder="Command (e.g. ls -la /mnt/cyangrid/cluster)" style="flex:1;min-width:240px" />
      <input id="task-dir" type="text" placeholder="Working dir (optional)" style="width:180px" />
      <button onclick="submitTask()">Run Task</button>
    </div>
  </div>

  <div class="grid">
    <div class="card">
      <h2>Network & Peer Controls</h2>
      <div class="row">
        <input id="peer-addr" placeholder="e.g. 192.168.1.52:7421" />
        <button onclick="linkPeer()">Link Peer</button>
      </div>
      <div class="row">
        <button onclick="scanNow()">Scan Network</button>
        <button class="danger" onclick="clearPeers()">Clear Peers</button>
        <button onclick="refresh()">Refresh</button>
      </div>
    </div>

    <div class="card">
      <h2>Quick Split Compute</h2>
      <div class="row">
        <input id="cpu-end" type="number" value="10000000" style="width:140px" />
        <button onclick="runCpu()">Run Split CPU Job</button>
      </div>
      <div class="row">
        <button onclick="runGpu()">Run GPU Job (wgpu)</button>
      </div>
    </div>
  </div>

  <div class="card" style="margin-bottom: 18px;">
    <h2>Local Disk Pool (mergerfs)</h2>
    <div class="row">
      <input id="disk-path" type="text" placeholder="/mnt/disks/disk1" style="flex:1;min-width:200px" />
      <select id="disk-role">
        <option value="pool">pool</option>
        <option value="cache">cache</option>
        <option value="ignore">ignore</option>
      </select>
      <button onclick="addDisk()">Add Disk & Mount Pool</button>
    </div>
    <div class="stat-sub" id="pool-list">No disks assigned yet.</div>
  </div>

  <div class="card">
    <h2>Cluster Event & Job Log</h2>
    <div class="log" id="logs"></div>
  </div>
  <div class="foot">CyanGrid Cluster OS • Designed by Cyan Tech</div>

  <script>
    let lastSettings = {};
    function fmtMb(mb) {
      const n = Number(mb || 0);
      return n >= 1024 ? `${(n / 1024).toFixed(1)} GB` : `${n} MB`;
    }
    function fmtGpus(d) {
      const list = (d.gpus && d.gpus.length) ? d.gpus : (d.gpu ? [d.gpu] : []);
      const real = list.filter(g => g.present);
      if (!real.length) return 'CPU-Only';
      return real.map(g => `${g.name} (${g.backend})`).join(', ');
    }
    function fmtUptime(secs) {
      const s = Number(secs || 0);
      const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
      if (d > 0) return `${d}d ${h}h`;
      if (h > 0) return `${h}h ${m}m`;
      return `${m}m ${s % 60}s`;
    }

    async function refresh() {
      const data = await (await fetch('/api/status')).json();
      const loc = data.local;
      lastSettings = data.settings || {};

      document.getElementById('local-info').innerHTML =
        `<span class="badge">ONLINE</span> <b>${loc.node_id}</b> (${loc.addr}) • ${loc.arch} • Role: ${(loc.node_role || 'node').toUpperCase()}`;
      document.getElementById('cap-label').textContent = `Local Cap: ${lastSettings.resource_cap_pct || 90}%`;

      const allDevices = [{ ...loc, link_type: 'local', rtt_ms: 0 }, ...data.peers];
      document.getElementById('device-count').textContent = allDevices.length;

      let totCores = 0, totRam = 0, totStor = 0, totGpus = 0;
      const tbody = document.getElementById('devices-body');
      tbody.innerHTML = '';

      for (const d of allDevices) {
        totCores += Number(d.cpu_cores || 0);
        totRam += Number(d.ram_free_mb || 0);
        totStor += Number(d.storage_free_mb || 0);
        const gList = (d.gpus && d.gpus.length) ? d.gpus : (d.gpu ? [d.gpu] : []);
        totGpus += gList.filter(g => g.present).length;

        const cpuPct = Math.min(100, Math.max(0, Number(d.cpu_usage_pct || 0))).toFixed(1);
        const rttLabel = d.rtt_ms != null ? `${d.rtt_ms} ms` : '—';
        const linkBadge = d.link_type === 'local'
          ? '<span class="badge">LOCAL</span>'
          : `<span class="badge" style="background:#1e3a8a;color:#93c5fd">${d.link_type || 'peer'}</span>`;
        const roleBadge = d.node_role === 'terminal'
          ? '<span class="badge" style="background:#581c87;color:#e9d5ff;margin-left:6px">TERMINAL</span>'
          : '<span class="badge" style="background:#0f766e;color:#99f6e4;margin-left:6px">NODE</span>';
        const nics = Array.isArray(d.eth_ifaces) && d.eth_ifaces.length
          ? `<div class="stat-sub">NIC: ${d.eth_ifaces.join(', ')}</div>` : '';
        const ramTxt = d.ram_total_mb ? `${fmtMb(d.ram_free_mb)} / ${fmtMb(d.ram_total_mb)}` : fmtMb(d.ram_free_mb);
        const storTxt = d.storage_total_mb ? `${fmtMb(d.storage_free_mb)} / ${fmtMb(d.storage_total_mb)}` : fmtMb(d.storage_free_mb);

        const tr = document.createElement('tr');
        tr.innerHTML = `
          <td><b>${d.node_id}</b>${roleBadge}</td>
          <td>${linkBadge}<div class="stat-sub">${rttLabel}</div></td>
          <td>${d.addr}${nics}</td>
          <td>${d.arch}</td>
          <td>${d.cpu_cores} cores (${cpuPct}%)<div style="background:#0f172a;border-radius:4px;height:6px;margin-top:4px;overflow:hidden;"><div style="background:#38bdf8;height:100%;width:${cpuPct}%;"></div></div></td>
          <td>${ramTxt}</td>
          <td>${storTxt}</td>
          <td>${fmtGpus(d)}</td>
          <td>${fmtUptime(d.uptime_secs)}</td>
        `;
        tbody.appendChild(tr);
      }

      document.getElementById('tot-cores').textContent = totCores;
      document.getElementById('tot-ram').textContent = fmtMb(totRam);
      document.getElementById('tot-storage').textContent = fmtMb(totStor);
      document.getElementById('tot-gpus').textContent = totGpus;

      const targetSel = document.getElementById('task-target');
      const prev = targetSel.value;
      targetSel.innerHTML =
        '<option value="auto">Auto (Least Busy Headless Node)</option>' +
        '<option value="all">All Connected Nodes</option>' +
        allDevices.map(d => `<option value="${d.node_id}">${d.node_id} (${d.addr})</option>`).join('');
      if ([...targetSel.options].some(o => o.value === prev)) targetSel.value = prev;

      const disks = lastSettings.disks || [];
      document.getElementById('pool-list').textContent = disks.length
        ? disks.map(x => `${x.mount_path} [${x.role}]`).join(' | ')
        : 'No disks assigned yet.';

      document.getElementById('logs').innerHTML =
        (data.logs || []).map(l => `<div>[${l.timestamp}] ${l.summary}</div>`).join('');
    }

    async function linkPeer() {
      const addr = document.getElementById('peer-addr').value.trim();
      if (!addr) return;
      const r = await fetch('/api/link', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({addr}) });
      alert(await r.text());
      refresh();
    }
    async function scanNow() {
      const r = await fetch('/api/scan-now', { method: 'POST' });
      alert(await r.text());
      refresh();
    }
    async function clearPeers() {
      await fetch('/api/clear-peers', { method: 'POST' });
      refresh();
    }
    async function runCpu() {
      const end = Number(document.getElementById('cpu-end').value || 10000000);
      const r = await fetch('/api/run-cpu', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({end}) });
      alert(await r.text());
      refresh();
    }
    async function runGpu() {
      const r = await fetch('/api/run-gpu', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify({count:262144, scale:3, bias:1}) });
      alert(await r.text());
      refresh();
    }
    async function submitTask() {
      const payload = {
        name: document.getElementById('task-name').value.trim() || null,
        kind: document.getElementById('task-kind').value,
        target: document.getElementById('task-target').value,
        cmd: document.getElementById('task-cmd').value.trim() || null,
        work_dir: document.getElementById('task-dir').value.trim() || null,
        end: Number(document.getElementById('cpu-end').value || 10000000)
      };
      const r = await fetch('/api/tasks', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify(payload) });
      alert(await r.text());
      refresh();
    }
    async function addDisk() {
      const mp = document.getElementById('disk-path').value.trim();
      const role = document.getElementById('disk-role').value;
      if (!mp) return;
      const disks = [...(lastSettings.disks || []), { mount_path: mp, role }];
      const r = await fetch('/api/pool', {
        method: 'POST',
        headers: {'Content-Type':'application/json'},
        body: JSON.stringify({
          pool_mount_path: lastSettings.pool_mount_path || '/mnt/cyangrid/pool',
          cache_mount_path: lastSettings.cache_mount_path || '/mnt/cyangrid/cache',
          merge_policy: lastSettings.merge_policy || 'mfs',
          disks
        })
      });
      alert(await r.text());
      document.getElementById('disk-path').value = '';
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
    local_manifest: Arc<Mutex<NodeManifest>>,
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

        let local_ref = Arc::clone(&local_manifest);
        let peers = Arc::clone(&peers_list);
        let pcount = Arc::clone(&peer_count);
        let logs_ref = Arc::clone(&logs);

        tokio::spawn(async move {
            let local = local_ref
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| crate::probe::collect_manifest(7421));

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
                ("GET", "/settings") => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    SETTINGS_HTML.to_string(),
                ),
                ("GET", "/api/status") => {
                    let p_vec = peers.lock().map(|g| g.clone()).unwrap_or_default();
                    let l_vec = logs_ref.lock().map(|g| g.clone()).unwrap_or_default();
                    let payload = serde_json::to_string(&StatusResponse {
                        local: &local,
                        peers: p_vec,
                        logs: l_vec,
                        settings: load_settings(),
                    })
                    .unwrap_or_else(|_| "{}".to_string());
                    ("200 OK", "application/json", payload)
                }
                ("GET", "/api/settings") => (
                    "200 OK",
                    "application/json",
                    serde_json::to_string(&load_settings()).unwrap_or_else(|_| "{}".to_string()),
                ),
                ("POST", "/api/settings") => {
                    match serde_json::from_str::<CyanGridSettings>(&body_str) {
                        Ok(new_cfg) => match save_settings(&new_cfg) {
                            Ok(()) => {
                                push_log(&logs_ref, "Updated node settings".to_string());
                                ("200 OK", "text/plain", "Settings saved.".to_string())
                            }
                            Err(e) => ("500 Internal Server Error", "text/plain", e),
                        },
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    }
                }
                ("POST", "/api/pool") => match serde_json::from_str::<PoolUpdateRequest>(&body_str)
                {
                    Ok(req) => {
                        let mut cfg = load_settings();
                        cfg.pool_mount_path = req.pool_mount_path;
                        cfg.cache_mount_path = req.cache_mount_path;
                        cfg.merge_policy = req.merge_policy;
                        cfg.disks = req.disks;
                        let _ = save_settings(&cfg);
                        match mount_mergerfs_pool(&cfg) {
                            Ok(msg) => {
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            }
                            Err(e) => ("200 OK", "text/plain", format!("Saved pool config ({e})")),
                        }
                    }
                    Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                },
                ("POST", "/api/link") => match serde_json::from_str::<LinkRequest>(&body_str) {
                    Ok(req) => match fetch_peer_manifest(&req.addr, "tcp-manual").await {
                        Ok(manifest) => {
                            let msg = format!(
                                "Linked {} ({}) [{} ms]",
                                manifest.node_id,
                                manifest.addr,
                                manifest.rtt_ms.unwrap_or(0)
                            );
                            register_peer(manifest, &peers, &pcount);
                            push_log(&logs_ref, msg.clone());
                            ("200 OK", "text/plain", msg)
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Link failed: {e}")),
                    },
                    Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                },
                ("POST", "/api/scan-now") => {
                    let msg = "Background UDP, subnet, and Ethernet scanners are active.".to_string();
                    push_log(&logs_ref, msg.clone());
                    ("200 OK", "text/plain", msg)
                }
                ("POST", "/api/clear-peers") => {
                    if let Ok(mut g) = peers.lock() {
                        g.clear();
                    }
                    pcount.store(0, Ordering::Relaxed);
                    push_log(&logs_ref, "Cleared all peers".to_string());
                    ("200 OK", "text/plain", "Cleared peers".to_string())
                }
                ("POST", "/api/run-cpu") => {
                    let end = serde_json::from_str::<CpuJobRequest>(&body_str)
                        .ok()
                        .and_then(|r| r.end)
                        .unwrap_or(10_000_000)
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
                            token: None,
                        };
                        match send_task_to_peer(&addr, &task).await {
                            Ok(r) => total += r.value,
                            Err(e) => push_log(&logs_ref, format!("Chunk error on {nid}: {e}")),
                        }
                    }
                    let summary = format!("CPU job (0..{end}) across {chunks} node(s) -> total={total}");
                    push_log(&logs_ref, summary.clone());
                    ("200 OK", "text/plain", summary)
                }
                ("POST", "/api/run-gpu") => {
                    let req = serde_json::from_str::<GpuJobRequest>(&body_str).unwrap_or(
                        GpuJobRequest {
                            count: Some(262_144),
                            scale: Some(3),
                            bias: Some(1),
                        },
                    );
                    let p_vec = peers.lock().map(|g| g.clone()).unwrap_or_default();
                    let gpu_node = pick_gpu_node(&local, &p_vec);
                    let task = ComputeTask {
                        task_id: "web-gpu-0".to_string(),
                        kind: TaskKind::GpuScaleAdd {
                            count: req.count.unwrap_or(262_144),
                            scale: req.scale.unwrap_or(3),
                            bias: req.bias.unwrap_or(1),
                            gpu_index: None,
                        },
                        token: None,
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
                ("POST", "/api/tasks") => match serde_json::from_str::<SetTaskRequest>(&body_str) {
                    Ok(req) => {
                        let task_name = req
                            .name
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| format!("{}-task", req.kind));
                        let p_vec = peers.lock().map(|g| g.clone()).unwrap_or_default();

                        let targets: Vec<NodeManifest> = match req.target.as_str() {
                            "all" => {
                                let mut all = vec![local.clone()];
                                all.extend(p_vec.clone());
                                all
                            }
                            "auto" => {
                                if req.kind == "gpu" {
                                    vec![pick_gpu_node(&local, &p_vec)]
                                } else {
                                    vec![pick_least_busy_node(&local, &p_vec)]
                                }
                            }
                            specific_id => {
                                let mut all = vec![local.clone()];
                                all.extend(p_vec.clone());
                                all.into_iter()
                                    .filter(|n| n.node_id == specific_id)
                                    .collect()
                            }
                        };

                        if targets.is_empty() {
                            (
                                "404 Not Found",
                                "text/plain",
                                format!("Target node '{}' not found", req.target),
                            )
                        } else {
                            let mut results = Vec::new();
                            for node in targets {
                                let kind = match req.kind.as_str() {
                                    "shell" => TaskKind::ShellCommand {
                                        cmd: req
                                            .cmd
                                            .clone()
                                            .unwrap_or_else(|| "uname -a".to_string()),
                                        work_dir: req.work_dir.clone(),
                                    },
                                    "gpu" => TaskKind::GpuScaleAdd {
                                        count: 262_144,
                                        scale: 3,
                                        bias: 1,
                                        gpu_index: None,
                                    },
                                    _ => TaskKind::SumSquaresRange {
                                        start: 0,
                                        end: req.end.unwrap_or(10_000_000),
                                    },
                                };
                                let task = ComputeTask {
                                    task_id: task_name.clone(),
                                    kind,
                                    token: None,
                                };
                                match send_task_to_peer(&node.addr, &task).await {
                                    Ok(res) => {
                                        let out_preview = res
                                            .output
                                            .as_deref()
                                            .unwrap_or("")
                                            .lines()
                                            .take(3)
                                            .collect::<Vec<_>>()
                                            .join(" | ");
                                        let line = format!(
                                            "[{}] on {} ({} ms): exit/val={} {}",
                                            task_name,
                                            node.node_id,
                                            res.duration_ms,
                                            res.value,
                                            out_preview
                                        );
                                        push_log(&logs_ref, line.clone());
                                        results.push(line);
                                    }
                                    Err(e) => {
                                        let line = format!(
                                            "[{}] FAILED on {}: {e}",
                                            task_name, node.node_id
                                        );
                                        push_log(&logs_ref, line.clone());
                                        results.push(line);
                                    }
                                }
                            }
                            ("200 OK", "text/plain", results.join("\n"))
                        }
                    }
                    Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                },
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
