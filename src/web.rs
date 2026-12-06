use crate::manifest::{ComputeTask, NodeManifest, TaskKind};
use crate::settings::{
    load_settings, mount_mergerfs_pool, run_snapraid_cmd, save_settings, write_snapraid_config,
    CyanGridSettings,
};
use crate::worker::{
    execute_task_local, fetch_peer_manifest, pick_least_busy_node, send_task_to_peer,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

#[derive(Deserialize)]
struct TaskRequest {
    kind: String,
    target: String,
    cmd: Option<String>,
    work_dir: Option<String>,
    end: Option<u64>,
}

#[derive(Deserialize)]
struct PowerRequest {
    target_addr: String,
    action: String, // "reboot", "shutdown", "forget"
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
    template: String, // "jellyfin", "homeassistant", "ollama", "syncthing"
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

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>CyanGrid — Cluster & Storage Console</title>
  <style>
    body { font-family: system-ui, sans-serif; background: #0b1120; color: #e2e8f0; margin: 0; padding: 20px; }
    h1 { color: #38bdf8; margin-top: 0; }
    h2 { color: #e2e8f0; font-size: 1.05rem; margin-top: 0; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 14px; margin-bottom: 20px; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 16px; margin-bottom: 18px; }
    .big { font-size: 1.5rem; font-weight: 700; color: #38bdf8; }
    .row { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; align-items: center; }
    input, select, button { background: #0f172a; color: #e2e8f0; border: 1px solid #334155; border-radius: 6px; padding: 7px 10px; }
    button { background: #0284c7; border-color: #0284c7; cursor: pointer; font-weight: 600; }
    button:hover { background: #0369a1; }
    .btn-sm { padding: 4px 8px; font-size: 0.78rem; }
    .btn-warn { background: #b45309; border-color: #b45309; }
    .btn-warn:hover { background: #92400e; }
    .btn-danger { background: #b91c1c; border-color: #b91c1c; }
    .btn-danger:hover { background: #991b1b; }
    .btn-ok { background: #0f766e; border-color: #0f766e; }
    .btn-ok:hover { background: #115e59; }
    table { width: 100%; border-collapse: collapse; font-size: 0.88rem; }
    th, td { text-align: left; padding: 8px; border-bottom: 1px solid #334155; }
    pre { background: #0f172a; padding: 10px; border-radius: 6px; max-height: 220px; overflow: auto; font-size: 0.82rem; }
    .badge { display: inline-block; padding: 2px 7px; border-radius: 999px; font-size: 0.74rem; font-weight: 700; text-transform: uppercase; }
    .badge-up { background: #064e3b; color: #34d399; }
    .badge-down { background: #450a0a; color: #f87171; }
    footer { margin-top: 28px; padding-top: 12px; border-top: 1px solid #1e293b; color: #64748b; font-size: 0.78rem; text-align: right; }
  </style>
</head>
<body>
  <h1>CyanGrid Cluster Console</h1>

  <div class="grid">
    <div class="card"><div>Total Nodes</div><div class="big" id="tot-nodes">1</div></div>
    <div class="card"><div>Combined CPU Cores</div><div class="big" id="tot-cores">0</div></div>
    <div class="card"><div>Combined Free RAM</div><div class="big" id="tot-ram">0 MB</div></div>
    <div class="card"><div>Combined Free Storage</div><div class="big" id="tot-storage">0 GB</div></div>
  </div>

  <div class="card">
    <h2>Connected Devices & Power Controls</h2>
    <div class="row">
      <input id="peer-addr" type="text" placeholder="Peer IP:7421 (e.g. 192.168.1.41:7421)" style="width:260px" />
      <button onclick="linkPeer()">Link Peer</button>
      <button onclick="clearPeers()">Clear Peers</button>
      <button onclick="updateCluster()" class="btn-ok">Update All Nodes (GitHub)</button>
    </div>
    <table>
      <thead>
        <tr>
          <th>Node</th><th>Role</th><th>Arch</th><th>Link / Ping</th>
          <th>CPU</th><th>RAM Free</th><th>Storage Free</th><th>Power / Lifecycle</th>
        </tr>
      </thead>
      <tbody id="nodes-body"></tbody>
    </table>
  </div>

  <div class="card">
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

  <div class="card">
    <h2>Cluster Drive Rack & Health (<span id="drive-count">0</span> drives)</h2>
    <div id="drive-rack" style="display:grid;grid-template-columns:repeat(auto-fit,minmax(280px,1fr));gap:14px;"></div>
  </div>

  <div class="card">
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
      <button onclick="snapraidAction('status')">SnapRAID Status</button>
    </div>
    <div id="disk-list" style="font-size:0.85rem;color:#94a3b8;"></div>
  </div>

  <div class="card">
    <h2>Run Cluster Task</h2>
    <div class="row">
      <select id="task-kind">
        <option value="shell">Linux Command</option>
        <option value="cpu">CPU Compute</option>
        <option value="gpu">GPU Compute</option>
      </select>
      <select id="task-target">
        <option value="auto">Auto (Least Busy Node)</option>
        <option value="all">All Connected Nodes</option>
      </select>
      <input id="task-cmd" type="text" placeholder="Command (e.g. df -h /mnt/cyangrid/cluster)" style="flex:1;min-width:220px" />
      <button onclick="submitTask()">Run</button>
    </div>
  </div>

  <div class="card">
    <h2>Logs</h2>
    <pre id="logs"></pre>
  </div>

  <footer>Designed by Cyan Tech</footer>

  <script>
    let currentSettings = null;
    let localAddr = '';

    async function refresh() {
      const [statusRes, settingsRes] = await Promise.all([
        fetch('/api/status'),
        fetch('/api/settings')
      ]);
      const data = await statusRes.json();
      currentSettings = await settingsRes.json();
      localAddr = data.local.addr;

      const allDevices = [data.local, ...(data.peers || [])];
      document.getElementById('tot-nodes').textContent = allDevices.length;
      document.getElementById('tot-cores').textContent = allDevices.reduce((a, d) => a + (d.cpu_cores || 0), 0);
      document.getElementById('tot-ram').textContent = allDevices.reduce((a, d) => a + (d.ram_free_mb || 0), 0) + ' MB';
      const storageGb = Math.round(allDevices.reduce((a, d) => a + (d.storage_free_mb || 0), 0) / 1024);
      document.getElementById('tot-storage').textContent = storageGb + ' GB';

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

      // Render Visual Drive Rack
      const rack = document.getElementById('drive-rack');
      rack.innerHTML = '';
      let totalDrives = 0;
      for (const node of allDevices) {
        const drives = Array.isArray(node.drives) ? node.drives : [];
        totalDrives += drives.length;
        const box = document.createElement('div');
        box.style.cssText = 'background:#0f172a;border:1px solid #334155;border-radius:8px;padding:12px;';
        box.innerHTML = `<div style="font-weight:700;color:#38bdf8;margin-bottom:8px;">${node.node_id} <span style="color:#64748b;font-weight:400;">(${node.arch})</span></div>`;
        if (!drives.length) {
          box.innerHTML += '<div style="color:#64748b;font-size:0.82rem;">No drives reported</div>';
        } else {
          for (const dr of drives) {
            const color = dr.health === 'failing' ? '#ef4444'
                        : dr.health === 'warning' ? '#f59e0b'
                        : dr.role === 'parity'    ? '#a855f7'
                        : '#10b981';
            const temp = dr.temp_c != null ? `${dr.temp_c}°C` : '—';
            const hrs = dr.power_on_hours != null ? `${dr.power_on_hours.toLocaleString()}h` : '—';
            box.innerHTML += `
              <div style="border-left:4px solid ${color};background:#1e293b;padding:8px 10px;border-radius:6px;margin-bottom:8px;font-size:0.82rem;">
                <div style="display:flex;justify-content:space-between;">
                  <b>${dr.device} (${dr.size_gb} GB)</b>
                  <span style="color:${color};font-weight:700;text-transform:uppercase;">${dr.role} • ${dr.health}</span>
                </div>
                <div style="color:#94a3b8;margin:3px 0;">${dr.model || 'Unknown'} • ${temp} • ${hrs}</div>
                <div style="background:#0f172a;height:6px;border-radius:3px;overflow:hidden;">
                  <div style="background:${color};height:100%;width:${dr.used_pct || 0}%;"></div>
                </div>
              </div>`;
          }
        }
        rack.appendChild(box);
      }
      document.getElementById('drive-count').textContent = totalDrives;

      // Render Connected Devices Table with Power Controls
      const tbody = document.getElementById('nodes-body');
      tbody.innerHTML = allDevices.map(d => {
        const isLocal = d.addr === localAddr;
        const forgetBtn = isLocal ? '' : `<button class="btn-sm" onclick="powerAction('${d.addr}', 'forget', '${d.node_id}')">Forget</button>`;
        return `
        <tr>
          <td><b>${d.node_id}</b>${isLocal ? ' <span style="color:#38bdf8;font-size:0.75rem;">(local)</span>' : ''}<br><span style="color:#64748b;font-size:0.78rem;">${d.addr}</span></td>
          <td>${d.node_role || 'node'}</td>
          <td>${d.arch}</td>
          <td>${d.link_type || 'local'} (${d.rtt_ms ?? 0}ms)</td>
          <td>${d.cpu_cores}c (${Math.round(d.cpu_usage_pct || 0)}%)</td>
          <td>${d.ram_free_mb} MB</td>
          <td>${Math.round((d.storage_free_mb || 0) / 1024)} GB</td>
          <td style="white-space:nowrap;">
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

    async function powerAction(target_addr, action, nodeId) {
      if (!confirm(`Are you sure you want to ${action.toUpperCase()} node "${nodeId}"?`)) return;
      const r = await fetch('/api/power', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_addr, action })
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
            <button class="btn-sm" onclick="dockerAction('${c.addr}','${c.name}','logs')">Logs</button>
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
      const payload = {
        kind: document.getElementById('task-kind').value,
        target: document.getElementById('task-target').value,
        cmd: document.getElementById('task-cmd').value.trim() || null
      };
      const r = await fetch('/api/tasks', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload)
      });
      alert(await r.text());
      refresh();
    }

    refresh();
    setInterval(refresh, 4000);
  </script>
</body>
</html>"##;

pub async fn start_web_server(
    port: u16,
    local: Arc<Mutex<NodeManifest>>,
    peers: Arc<Mutex<HashMap<String, NodeManifest>>>,
    logs: Arc<Mutex<Vec<String>>>,
) {
    let listener = match TcpListener::bind(format!("0.0.0.0:{port}")).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[WEB] Failed to bind port {port}: {e}");
            return;
        }
    };
    println!("[WEB] Dashboard listening on http://0.0.0.0:{port}");

    loop {
        if let Ok((mut stream, _)) = listener.accept().await {
            let local_ref = Arc::clone(&local);
            let peers_ref = Arc::clone(&peers);
            let logs_ref = Arc::clone(&logs);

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
                let path = parts.next().unwrap_or("/");
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").trim();

                let (status, content_type, resp_body) = match (method, path) {
                    ("GET", "/") => (
                        "200 OK",
                        "text/html; charset=utf-8",
                        DASHBOARD_HTML.to_string(),
                    ),
                    ("GET", "/api/status") => {
                        let local_m = local_ref.lock().unwrap().clone();
                        let peer_list: Vec<NodeManifest> =
                            peers_ref.lock().unwrap().values().cloned().collect();
                        let log_list = logs_ref.lock().unwrap().clone();
                        let json = serde_json::json!({
                            "local": local_m,
                            "peers": peer_list,
                            "logs": log_list
                        });
                        ("200 OK", "application/json", json.to_string())
                    }
                    ("GET", "/api/settings") => {
                        let s = load_settings();
                        (
                            "200 OK",
                            "application/json",
                            serde_json::to_string(&s).unwrap_or_default(),
                        )
                    }
                    ("POST", "/api/power") => match serde_json::from_str::<PowerRequest>(body) {
                        Ok(pr) => match pr.action.as_str() {
                            "forget" => {
                                peers_ref.lock().unwrap().remove(&pr.target_addr);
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
                                let cmd = "nohup sh -c 'sleep 1 && sudo systemctl poweroff' >/dev/null 2>&1 & echo 'Shutdown scheduled'".to_string();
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
                                task_id: format!("task-{}", &Uuid::new_v4().to_string()[..8]),
                                kind,
                                token: None,
                            };
                            let local_m = local_ref.lock().unwrap().clone();
                            let peer_list: Vec<NodeManifest> =
                                peers_ref.lock().unwrap().values().cloned().collect();

                            let target_node = pick_least_busy_node(&local_m, &peer_list);
                            let res = if tr.target == "all" {
                                let mut out = Vec::new();
                                let lr = execute_task_local(task.clone(), &local_ref);
                                out.push(format!(
                                    "{}: {}",
                                    lr.node_id,
                                    lr.output.unwrap_or_else(|| lr.value.to_string())
                                ));
                                for p in peer_list {
                                    if let Ok(pr) = send_task_to_peer(&p.addr, &task).await {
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
                                format!(
                                    "{}: {}",
                                    lr.node_id,
                                    lr.output.unwrap_or_else(|| lr.value.to_string())
                                )
                            } else {
                                match send_task_to_peer(&target_node.addr, &task).await {
                                    Ok(pr) => format!(
                                        "{}: {}",
                                        pr.node_id,
                                        pr.output.unwrap_or_else(|| pr.value.to_string())
                                    ),
                                    Err(e) => e,
                                }
                            };
                            push_log(&logs_ref, res.clone());
                            ("200 OK", "text/plain", res)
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
