use crate::manifest::{ComputeTask, NodeManifest, TaskKind};
use crate::settings::{
    load_settings, mount_mergerfs_pool, run_snapraid_cmd, save_settings, write_snapraid_config,
    CyanGridSettings,
};
use crate::worker::{execute_task_local, fetch_peer_manifest, pick_least_busy_node, send_task_to_peer};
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

fn push_log(logs: &Arc<Mutex<Vec<String>>>, msg: String) {
    if let Ok(mut g) = logs.lock() {
        g.push(msg);
        if g.len() > 80 {
            let excess = g.len() - 80;
            g.drain(0..excess);
        }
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
    table { width: 100%; border-collapse: collapse; font-size: 0.88rem; }
    th, td { text-align: left; padding: 8px; border-bottom: 1px solid #334155; }
    pre { background: #0f172a; padding: 10px; border-radius: 6px; max-height: 220px; overflow: auto; font-size: 0.82rem; }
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
    <h2>Connected Devices</h2>
    <div class="row">
      <input id="peer-addr" type="text" placeholder="Peer IP:7421 (e.g. 192.168.1.41:7421)" style="width:260px" />
      <button onclick="linkPeer()">Link Peer</button>
      <button onclick="clearPeers()">Clear Peers</button>
      <button onclick="updateCluster()" style="background:#0f766e;border-color:#0f766e;">Update All Nodes (GitHub)</button>
    </div>
    <table>
      <thead><tr><th>Node</th><th>Role</th><th>Arch</th><th>Link / Ping</th><th>CPU</th><th>RAM Free</th><th>Storage Free</th></tr></thead>
      <tbody id="nodes-body"></tbody>
    </table>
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

    async function refresh() {
      const [statusRes, settingsRes] = await Promise.all([
        fetch('/api/status'),
        fetch('/api/settings')
      ]);
      const data = await statusRes.json();
      currentSettings = await settingsRes.json();

      const allDevices = [data.local, ...(data.peers || [])];
      document.getElementById('tot-nodes').textContent = allDevices.length;
      document.getElementById('tot-cores').textContent = allDevices.reduce((a, d) => a + (d.cpu_cores || 0), 0);
      document.getElementById('tot-ram').textContent = allDevices.reduce((a, d) => a + (d.ram_free_mb || 0), 0) + ' MB';
      const storageGb = Math.round(allDevices.reduce((a, d) => a + (d.storage_free_mb || 0), 0) / 1024);
      document.getElementById('tot-storage').textContent = storageGb + ' GB';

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

      const tbody = document.getElementById('nodes-body');
      tbody.innerHTML = allDevices.map(d => `
        <tr>
          <td><b>${d.node_id}</b><br><span style="color:#64748b;font-size:0.78rem;">${d.addr}</span></td>
          <td>${d.node_role || 'node'}</td>
          <td>${d.arch}</td>
          <td>${d.link_type || 'local'} (${d.rtt_ms ?? 0}ms)</td>
          <td>${d.cpu_cores}c (${Math.round(d.cpu_usage_pct || 0)}%)</td>
          <td>${d.ram_free_mb} MB</td>
          <td>${Math.round((d.storage_free_mb || 0) / 1024)} GB</td>
        </tr>`).join('');

      document.getElementById('disk-list').textContent =
        'Configured disks: ' + JSON.stringify(currentSettings.disks || []);
      document.getElementById('logs').textContent = (data.logs || []).join('\n');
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
                let mut buf = vec![0u8; 16384];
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
                    ("GET", "/") => ("200 OK", "text/html; charset=utf-8", DASHBOARD_HTML.to_string()),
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
                        ("200 OK", "application/json", serde_json::to_string(&s).unwrap_or_default())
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
                                Ok(r) => results.push(format!("{}: {}", p.node_id, r.output.unwrap_or_default())),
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
                                out.push(format!("{}: {}", lr.node_id, lr.output.unwrap_or_else(|| lr.value.to_string())));
                                for p in peer_list {
                                    if let Ok(pr) = send_task_to_peer(&p.addr, &task).await {
                                        out.push(format!("{}: {}", pr.node_id, pr.output.unwrap_or_else(|| pr.value.to_string())));
                                    }
                                }
                                out.join("\n")
                            } else if target_node.addr == local_m.addr {
                                let lr = execute_task_local(task, &local_ref);
                                format!("{}: {}", lr.node_id, lr.output.unwrap_or_else(|| lr.value.to_string()))
                            } else {
                                match send_task_to_peer(&target_node.addr, &task).await {
                                    Ok(pr) => format!("{}: {}", pr.node_id, pr.output.unwrap_or_else(|| pr.value.to_string())),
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
