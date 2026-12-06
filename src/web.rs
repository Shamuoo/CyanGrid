use crate::manifest::{ComputeTask, JobRecord, NodeManifest, TaskKind};
use crate::settings::{
    evacuate_drive, format_drive_ext4, hdparm_spindown_code, load_settings, mount_mergerfs_pool,
    run_smart_test, run_snapraid_cmd, run_snapraid_fix, sanitize_label, save_settings,
    set_disk_spindown, validate_block_device, validate_disk_mount, write_snapraid_config,
    CyanGridSettings,
};
use crate::worker::{
    dispatch_weighted_cpu_job, execute_task_local, fetch_peer_manifest, pick_least_busy_node,
    send_task_to_peer,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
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
struct PeerAddrRequest {
    addr: String,
}

#[derive(Deserialize)]
struct SnapraidFixRequest {
    disk: String,
}

#[derive(Deserialize)]
struct FormatDiskRequest {
    device: String,
    label: String,
    #[serde(default)]
    node_addr: Option<String>,
}

#[derive(Deserialize)]
struct EvacuateDiskRequest {
    mount_path: String,
    #[serde(default)]
    node_addr: Option<String>,
}

#[derive(Deserialize)]
struct SmartTestRequest {
    device: String,
    mode: String,
    #[serde(default)]
    node_addr: Option<String>,
}

#[derive(Deserialize)]
struct SpindownRequest {
    device: String,
    minutes: u16,
    #[serde(default)]
    node_addr: Option<String>,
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

fn push_job(jobs: &Arc<Mutex<Vec<JobRecord>>>, rec: JobRecord) {
    if let Ok(mut g) = jobs.lock() {
        g.insert(0, rec);
        if g.len() > 40 {
            g.truncate(40);
        }
    }
}

async fn run_remote_shell(addr: &str, cmd: String) -> Result<String, String> {
    let task = ComputeTask {
        task_id: format!("disk-{}", &Uuid::new_v4().to_string()[..8]),
        kind: TaskKind::ShellCommand {
            cmd,
            work_dir: None,
        },
        token: None,
    };
    let res = send_task_to_peer(addr, &task).await?;
    let out = res.output.unwrap_or_default();
    if res.value == 0 {
        Ok(format!("[{}] {}", res.node_id, out))
    } else {
        Err(format!("[{}] failed (code {}): {}", res.node_id, res.value, out))
    }
}

const SETTINGS_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>CyanGrid — Node Settings</title>
  <style>
    body { font-family: system-ui, sans-serif; background: #0b1120; color: #e2e8f0; display: flex; justify-content: center; padding: 24px; margin: 0; }
    .box { width: 100%; max-width: 520px; background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 22px; }
    h1 { color: #38bdf8; margin-top: 0; font-size: 1.35rem; }
    label { display: block; font-size: 0.85rem; color: #cbd5e1; margin: 12px 0 4px; font-weight: 600; }
    input, select { width: 100%; box-sizing: border-box; background: #0f172a; color: #e2e8f0; border: 1px solid #334155; border-radius: 6px; padding: 9px; font-size: 0.92rem; }
    .actions { display: flex; gap: 10px; margin-top: 18px; }
    button, a { flex: 1; text-align: center; text-decoration: none; padding: 10px; border-radius: 6px; font-weight: 600; border: none; cursor: pointer; font-size: 0.92rem; }
    button { background: #0284c7; color: #fff; }
    button:hover { background: #0369a1; }
    a { background: #334155; color: #e2e8f0; }
    #msg { margin-top: 12px; color: #6ee7b7; font-size: 0.88rem; min-height: 1.2em; }
    footer { margin-top: 18px; color: #64748b; font-size: 0.78rem; text-align: center; }
  </style>
</head>
<body>
  <div class="box">
    <h1>CyanGrid Node Settings</h1>
    <label>Node Name</label>
    <input id="node_name" type="text" placeholder="e.g. vintage-nas-1" />
    <label>Room / Rack Location Tag</label>
    <input id="location" type="text" placeholder="e.g. Garage Rack, Desk, Living Room" />
    <label>Node Role</label>
    <select id="node_role">
      <option value="node">Node OS (Compute + Storage)</option>
      <option value="storage">Storage Only (Vintage NAS — Skip Compute)</option>
      <option value="terminal">Terminal OS (Desktop Workstation)</option>
    </select>
    <label>Cluster Security Token (blank = open LAN)</label>
    <input id="cluster_token" type="password" placeholder="Optional shared secret" />
    <label>GitHub Repo for OTA Updates (e.g. YourUser/CyanGrid)</label>
    <input id="github_repo" type="text" placeholder="owner/CyanGrid" />
    <label>GitHub Token (optional, contents:read for private repos)</label>
    <input id="github_token" type="password" placeholder="github_pat_..." />
    <label>Storage Merge Policy (mergerfs)</label>
    <select id="merge_policy">
      <option value="mfs">Most Free Space (mfs)</option>
      <option value="epmfs">Existing Path, Most Free Space (epmfs)</option>
      <option value="ff">First Found (ff)</option>
    </select>
    <label>Resource Cap % (10–95)</label>
    <input id="resource_cap_pct" type="number" min="10" max="95" value="90" />
    <div class="actions">
      <button onclick="save()">Save Settings</button>
      <a href="/">Back to Console</a>
    </div>
    <div id="msg"></div>
    <footer>Designed by Cyan Tech</footer>
  </div>
  <script>
    let cfg = {};
    async function load() {
      cfg = await (await fetch('/api/settings')).json();
      for (const k of ['node_name','location','node_role','cluster_token','github_repo','github_token','merge_policy','resource_cap_pct']) {
        if (document.getElementById(k)) document.getElementById(k).value = cfg[k] ?? '';
      }
    }
    async function save() {
      const payload = {
        ...cfg,
        node_name: document.getElementById('node_name').value.trim(),
        location: document.getElementById('location').value.trim(),
        node_role: document.getElementById('node_role').value,
        cluster_token: document.getElementById('cluster_token').value.trim(),
        github_repo: document.getElementById('github_repo').value.trim(),
        github_token: document.getElementById('github_token').value.trim(),
        merge_policy: document.getElementById('merge_policy').value,
        resource_cap_pct: Number(document.getElementById('resource_cap_pct').value || 90)
      };
      const r = await fetch('/api/settings', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload)
      });
      document.getElementById('msg').textContent = await r.text();
    }
    load();
  </script>
</body>
</html>"##;

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>CyanGrid — Cluster & Storage Console</title>
  <style>
    body { font-family: system-ui, sans-serif; background: #0b1120; color: #e2e8f0; margin: 0; padding: 20px; }
    h1 { color: #38bdf8; margin: 0; }
    h2 { color: #e2e8f0; font-size: 1.05rem; margin-top: 0; }
    .topbar { display: flex; justify-content: space-between; align-items: center; flex-wrap: wrap; gap: 10px; margin-bottom: 12px; }
    .topbar a { color: #38bdf8; text-decoration: none; font-weight: 600; background: #1e293b; border: 1px solid #334155; padding: 8px 12px; border-radius: 6px; }
    .layout-bar { display: flex; flex-wrap: wrap; gap: 12px; align-items: center; background: #1e293b; border: 1px solid #334155; border-radius: 8px; padding: 8px 14px; margin-bottom: 16px; font-size: 0.84rem; color: #cbd5e1; }
    .layout-bar label { display: flex; align-items: center; gap: 5px; cursor: pointer; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 14px; margin-bottom: 18px; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 16px; margin-bottom: 18px; }
    .big { font-size: 1.5rem; font-weight: 700; color: #38bdf8; }
    .row { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; align-items: center; }
    input, select, button { background: #0f172a; color: #e2e8f0; border: 1px solid #334155; border-radius: 6px; padding: 7px 10px; }
    button { background: #0284c7; border-color: #0284c7; cursor: pointer; font-weight: 600; }
    button:hover { background: #0369a1; }
    button.mini { padding: 4px 8px; font-size: 0.75rem; background: #334155; border-color: #475569; }
    button.mini:hover { background: #475569; }
    button.warn { background: #b45309; border-color: #b45309; }
    button.danger { background: #991b1b; border-color: #991b1b; }
    .badge { display: inline-block; padding: 2px 7px; border-radius: 999px; font-size: 0.72rem; font-weight: 700; background: #065f46; color: #6ee7b7; }
    .badge.drain { background: #78350f; color: #fde68a; }
    .badge.aging { background: #78350f; color: #fbbf24; margin-left: 6px; }
    .codebox { background: #0f172a; border: 1px solid #334155; border-radius: 6px; padding: 8px 10px; font-family: ui-monospace, monospace; font-size: 0.84rem; color: #38bdf8; flex: 1; overflow-x: auto; }
    table { width: 100%; border-collapse: collapse; font-size: 0.86rem; }
    th, td { text-align: left; padding: 8px; border-bottom: 1px solid #334155; vertical-align: middle; }
    pre { background: #0f172a; padding: 10px; border-radius: 6px; max-height: 220px; overflow: auto; font-size: 0.82rem; }
    footer { margin-top: 28px; padding-top: 12px; border-top: 1px solid #1e293b; color: #64748b; font-size: 0.78rem; text-align: right; }
  </style>
</head>
<body>
  <div class="topbar">
    <h1>CyanGrid Cluster Console</h1>
    <a href="/settings">⚙ Node & GitHub OTA Settings</a>
  </div>

  <div class="layout-bar">
    <b>Panels:</b>
    <label><input type="checkbox" data-sec="sec-join" checked onchange="saveLayout()"> Join & OTA</label>
    <label><input type="checkbox" data-sec="sec-devices" checked onchange="saveLayout()"> Devices</label>
    <label><input type="checkbox" data-sec="sec-rack" checked onchange="saveLayout()"> Drive Rack</label>
    <label><input type="checkbox" data-sec="sec-pool" checked onchange="saveLayout()"> Storage & Parity</label>
    <label><input type="checkbox" data-sec="sec-jobs" checked onchange="saveLayout()"> Job Queue</label>
    <label><input type="checkbox" data-sec="sec-tasks" checked onchange="saveLayout()"> Run Tasks</label>
    <label><input type="checkbox" data-sec="sec-logs" checked onchange="saveLayout()"> Logs</label>
  </div>

  <div class="grid">
    <div class="card"><div>Total Nodes</div><div class="big" id="tot-nodes">1</div></div>
    <div class="card"><div>Combined CPU Cores</div><div class="big" id="tot-cores">0</div></div>
    <div class="card"><div>Combined Free RAM</div><div class="big" id="tot-ram">0 MB</div></div>
    <div class="card"><div>Combined Free Storage</div><div class="big" id="tot-storage">0 GB</div></div>
  </div>

  <div class="card" id="sec-join">
    <h2>Join / Add Device & Cluster Updates</h2>
    <div class="row">
      <div class="codebox" id="join-cmd">Loading join command...</div>
      <button onclick="copyJoinCmd()">Copy Join Command</button>
    </div>
    <div class="row" style="margin-bottom:0;">
      <input id="peer-addr" type="text" placeholder="Manual link: IP:7421 (e.g. 192.168.1.41:7421)" style="width:280px" />
      <button onclick="linkPeer()">Link Peer</button>
      <button onclick="scanNetwork()" style="background:#334155;border-color:#475569;">Scan Network Now</button>
      <button onclick="updateCluster()" style="background:#0f766e;border-color:#0f766e;">Update All Nodes (GitHub)</button>
    </div>
  </div>

  <div class="card" id="sec-devices">
    <h2>Connected Devices</h2>
    <table>
      <thead>
        <tr>
          <th>Node & Location</th>
          <th>Role / State</th>
          <th>Arch</th>
          <th>Link / Ping</th>
          <th>CPU</th>
          <th>RAM Free</th>
          <th>Storage Free</th>
          <th>Actions</th>
        </tr>
      </thead>
      <tbody id="nodes-body"></tbody>
    </table>
  </div>

  <div class="card" id="sec-rack">
    <div style="display:flex;justify-content:space-between;align-items:center;flex-wrap:wrap;gap:8px;margin-bottom:10px;">
      <h2 style="margin:0;">Cluster Drive Rack & Health (<span id="drive-count">0</span> drives)</h2>
      <div style="display:flex;gap:8px;align-items:center;">
        <button class="mini" id="filter-all-btn" onclick="setDriveFilter(false)">All Drives</button>
        <button class="mini warn" id="filter-warn-btn" onclick="setDriveFilter(true)">Warnings & Aging Only</button>
      </div>
    </div>
    <div id="drive-rack" style="display:grid;grid-template-columns:repeat(auto-fit,minmax(310px,1fr));gap:14px;"></div>
  </div>

  <div class="card" id="sec-pool">
    <h2>Local Storage Pool (mergerfs) & Parity (SnapRAID)</h2>
    <div class="row">
      <input id="disk-path" type="text" placeholder="Mount path (e.g. /mnt/disks/disk1)" style="width:250px" />
      <select id="disk-role">
        <option value="pool">Data Pool (mergerfs + SnapRAID)</option>
        <option value="parity">Parity Disk (SnapRAID only)</option>
        <option value="cache">Cache Disk</option>
        <option value="ignore">Ignore</option>
      </select>
      <button onclick="addDisk()">Add Disk & Apply</button>
      <button onclick="snapraidAction('sync')">SnapRAID Sync</button>
      <button onclick="snapraidAction('status')">SnapRAID Status</button>
      <button class="warn" onclick="snapraidFix()">Rebuild Failed Disk (fix)</button>
    </div>
    <div id="disk-list" style="font-size:0.85rem;color:#94a3b8;"></div>
  </div>

  <div class="card" id="sec-jobs">
    <h2>Weighted Compute Job Queue</h2>
    <table>
      <thead>
        <tr>
          <th>Job ID</th>
          <th>Workload</th>
          <th>Node Share</th>
          <th>Failovers</th>
          <th>Time</th>
          <th>Result</th>
        </tr>
      </thead>
      <tbody id="jobs-body"></tbody>
    </table>
  </div>

  <div class="card" id="sec-tasks">
    <h2>Run Cluster Task</h2>
    <div class="row">
      <select id="task-kind">
        <option value="cpu">Weighted CPU Compute (Auto-Split + Failover)</option>
        <option value="shell">Linux Command</option>
        <option value="gpu">GPU Compute</option>
      </select>
      <select id="task-target">
        <option value="auto">Auto (Weighted / Least Busy)</option>
        <option value="all">All Connected Nodes</option>
      </select>
      <input id="task-end" type="number" value="10000000" style="width:130px" title="CPU Range End" />
      <input id="task-cmd" type="text" placeholder="Command (for shell mode)" style="flex:1;min-width:180px" />
      <button onclick="submitTask()">Run</button>
    </div>
  </div>

  <div class="card" id="sec-logs">
    <h2>Logs</h2>
    <pre id="logs"></pre>
  </div>

  <footer>Designed by Cyan Tech</footer>

  <script>
    let currentSettings = null;
    let lastJoinCmd = '';
    let showWarningsOnly = false;

    function loadLayout() {
      try {
        const saved = JSON.parse(localStorage.getItem('cyangrid_layout') || '{}');
        document.querySelectorAll('.layout-bar input[data-sec]').forEach(cb => {
          const sec = cb.dataset.sec;
          if (saved[sec] === false) cb.checked = false;
          const el = document.getElementById(sec);
          if (el) el.style.display = cb.checked ? '' : 'none';
        });
      } catch (_) {}
    }

    function saveLayout() {
      const state = {};
      document.querySelectorAll('.layout-bar input[data-sec]').forEach(cb => {
        const sec = cb.dataset.sec;
        state[sec] = cb.checked;
        const el = document.getElementById(sec);
        if (el) el.style.display = cb.checked ? '' : 'none';
      });
      localStorage.setItem('cyangrid_layout', JSON.stringify(state));
    }

    function setDriveFilter(warnOnly) {
      showWarningsOnly = warnOnly;
      refresh();
    }

    async function refresh() {
      const [statusRes, settingsRes, joinRes] = await Promise.all([
        fetch('/api/status'),
        fetch('/api/settings'),
        fetch('/api/join-info')
      ]);
      const data = await statusRes.json();
      currentSettings = await settingsRes.json();
      const joinInfo = await joinRes.json();
      lastJoinCmd = joinInfo.command || '';
      document.getElementById('join-cmd').textContent = lastJoinCmd;

      const allDevices = [data.local, ...(data.peers || [])];
      document.getElementById('tot-nodes').textContent = allDevices.length;
      document.getElementById('tot-cores').textContent = allDevices.reduce((a, d) => a + (d.cpu_cores || 0), 0);
      document.getElementById('tot-ram').textContent = allDevices.reduce((a, d) => a + (d.ram_free_mb || 0), 0) + ' MB';
      const storageGb = Math.round(allDevices.reduce((a, d) => a + (d.storage_free_mb || 0), 0) / 1024);
      document.getElementById('tot-storage').textContent = storageGb + ' GB';

      // Connected Devices Table
      const tbody = document.getElementById('nodes-body');
      tbody.innerHTML = allDevices.map(d => {
        const isLocal = d.node_id === data.local.node_id;
        const ip = (d.addr || '').split(':')[0];
        const locTag = d.location ? `<span style="color:#94a3b8;font-size:0.78rem;"> • ${d.location}</span>` : '';
        const stateBadge = d.draining
          ? '<span class="badge drain">DRAINING</span>'
          : '<span class="badge">ACTIVE</span>';
        const actions = isLocal
          ? `<a href="/settings" style="color:#38bdf8;font-size:0.8rem;text-decoration:none;font-weight:600;">⚙ Settings</a>
             <button class="mini warn" onclick="toggleDrain('${d.addr}')">${d.draining ? 'Resume' : 'Drain'}</button>`
          : `<a href="http://${ip}:7422/settings" target="_blank" style="color:#38bdf8;font-size:0.8rem;text-decoration:none;font-weight:600;">⚙ Settings</a>
             <button class="mini warn" onclick="toggleDrain('${d.addr}')">${d.draining ? 'Resume' : 'Drain'}</button>
             <button class="mini danger" onclick="removePeer('${d.addr}')">Remove</button>`;

        return `
          <tr>
            <td><b>${d.node_id}</b>${locTag}<br><span style="color:#64748b;font-size:0.78rem;">${d.addr}</span></td>
            <td>${d.node_role || 'node'} ${stateBadge}</td>
            <td>${d.arch}</td>
            <td>${d.link_type || 'local'} (${d.rtt_ms ?? 0}ms)</td>
            <td>${d.cpu_cores}c (${Math.round(d.cpu_usage_pct || 0)}%)</td>
            <td>${d.ram_free_mb} MB</td>
            <td>${Math.round((d.storage_free_mb || 0) / 1024)} GB</td>
            <td style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;">${actions}</td>
          </tr>`;
      }).join('');

      // Cluster Drive Rack (Remote actions enabled for ALL nodes)
      const rack = document.getElementById('drive-rack');
      rack.innerHTML = '';
      let totalDrives = 0;

      for (const node of allDevices) {
        const rawDrives = Array.isArray(node.drives) ? node.drives : [];
        const drives = showWarningsOnly
          ? rawDrives.filter(dr => dr.aging || dr.health === 'warning' || dr.health === 'failing')
          : rawDrives;
        totalDrives += drives.length;

        const locLabel = node.location ? ` — ${node.location}` : '';
        const box = document.createElement('div');
        box.style.cssText = 'background:#0f172a;border:1px solid #334155;border-radius:8px;padding:12px;';
        box.innerHTML = `<div style="font-weight:700;color:#38bdf8;margin-bottom:8px;">${node.node_id}${locLabel} <span style="color:#64748b;font-weight:400;">(${node.arch})</span></div>`;

        if (!drives.length) {
          box.innerHTML += `<div style="color:#64748b;font-size:0.82rem;">${showWarningsOnly ? 'No aging/warning drives' : 'No drives reported'}</div>`;
        } else {
          for (const dr of drives) {
            const color = dr.health === 'failing' ? '#ef4444'
                        : dr.health === 'warning' ? '#f59e0b'
                        : dr.role === 'parity'    ? '#a855f7'
                        : '#10b981';
            const temp = dr.temp_c != null ? `${dr.temp_c}°C` : '—';
            const hrs = dr.power_on_hours != null ? `${dr.power_on_hours.toLocaleString()}h` : '—';
            const realloc = dr.reallocated_sectors > 0 ? ` • ${dr.reallocated_sectors} bad sec` : '';
            const agingBadge = dr.aging ? '<span class="badge aging">AGING</span>' : '';
            const actions = `
              <div style="display:flex;gap:6px;flex-wrap:wrap;margin-top:6px;">
                <button class="mini" onclick="smartTest('${node.addr}','${dr.device}','short')">SMART Short</button>
                <button class="mini" onclick="spindown('${node.addr}','${dr.device}',20)">Spin-Down 20m</button>
                ${dr.mount_path && dr.mount_path.startsWith('/mnt/disks/')
                  ? `<button class="mini warn" onclick="evacuateDrive('${node.addr}','${dr.mount_path}')">Evacuate</button>`
                  : (!dr.mount_path ? `<button class="mini warn" onclick="formatDrive('${node.addr}','${dr.device}')">Format ext4</button>` : '')}
              </div>`;

            box.innerHTML += `
              <div style="border-left:4px solid ${color};background:#1e293b;padding:8px 10px;border-radius:6px;margin-bottom:8px;font-size:0.82rem;">
                <div style="display:flex;justify-content:space-between;align-items:center;">
                  <span><b>${dr.device} (${dr.size_gb} GB)</b>${agingBadge}</span>
                  <span style="color:${color};font-weight:700;text-transform:uppercase;">${dr.role} • ${dr.health}</span>
                </div>
                <div style="color:#94a3b8;margin:3px 0;">${dr.model || 'Unknown'} • ${temp} • ${hrs}${realloc}${dr.mount_path ? ' • ' + dr.mount_path : ''}</div>
                <div style="background:#0f172a;height:6px;border-radius:3px;overflow:hidden;">
                  <div style="background:${color};height:100%;width:${dr.used_pct || 0}%;"></div>
                </div>
                ${actions}
              </div>`;
          }
        }
        rack.appendChild(box);
      }
      document.getElementById('drive-count').textContent = totalDrives;

      // Job Queue Table
      const jbody = document.getElementById('jobs-body');
      const jobs = Array.isArray(data.jobs) ? data.jobs : [];
      jbody.innerHTML = jobs.length
        ? jobs.map(j => `
            <tr>
              <td><code>${j.job_id}</code></td>
              <td>${j.kind}</td>
              <td>${(j.nodes_used || []).join(', ')}</td>
              <td>${j.failovers}</td>
              <td>${j.duration_ms} ms</td>
              <td>${j.summary}</td>
            </tr>`).join('')
        : '<tr><td colspan="6" style="color:#64748b;">No compute jobs run yet.</td></tr>';

      document.getElementById('disk-list').textContent =
        'Configured disks: ' + JSON.stringify(currentSettings.disks || []);
      document.getElementById('logs').textContent = (data.logs || []).join('\n');
    }

    function copyJoinCmd() {
      navigator.clipboard.writeText(lastJoinCmd).then(() => alert('Copied join command!'));
    }

    async function toggleDrain(addr) {
      const r = await fetch('/api/peers/drain', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ addr })
      });
      alert(await r.text());
      refresh();
    }

    async function removePeer(addr) {
      if (!confirm(`Remove ${addr} from this cluster view?`)) return;
      const r = await fetch('/api/peers/remove', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ addr })
      });
      alert(await r.text());
      refresh();
    }

    async function scanNetwork() {
      const r = await fetch('/api/scan-now', { method: 'POST' });
      alert(await r.text());
      refresh();
    }

    async function smartTest(node_addr, device, mode) {
      const r = await fetch('/api/disks/smart-test', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_addr, device, mode })
      });
      alert(await r.text());
    }

    async function spindown(node_addr, device, minutes) {
      const r = await fetch('/api/disks/spindown', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_addr, device, minutes })
      });
      alert(await r.text());
    }

    async function formatDrive(node_addr, device) {
      const label = prompt(`ERASE ALL DATA on ${device} (${node_addr}) and format as ext4?\nEnter disk label:`, 'cyangrid_disk');
      if (!label) return;
      const r = await fetch('/api/disks/format', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_addr, device, label })
      });
      alert(await r.text());
      refresh();
    }

    async function evacuateDrive(node_addr, mount_path) {
      if (!confirm(`Move all files off ${mount_path} (${node_addr}) into /mnt/cyangrid/cluster and unmount it?`)) return;
      const r = await fetch('/api/disks/evacuate', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_addr, mount_path })
      });
      alert(await r.text());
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

    async function snapraidFix() {
      const disk = prompt('Enter SnapRAID data disk ID to rebuild from parity (e.g. d1, d2):', 'd1');
      if (!disk) return;
      const r = await fetch('/api/snapraid/fix', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ disk })
      });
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
        end: Number(document.getElementById('task-end').value || 10000000),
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

    loadLayout();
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
    jobs: Arc<Mutex<Vec<JobRecord>>>,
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
            let jobs_ref = Arc::clone(&jobs);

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
                    ("GET", "/settings") => ("200 OK", "text/html; charset=utf-8", SETTINGS_HTML.to_string()),
                    ("GET", "/api/join-info") => {
                        let local_ip = local_ref
                            .lock()
                            .unwrap()
                            .addr
                            .split(':')
                            .next()
                            .unwrap_or("127.0.0.1")
                            .to_string();
                        let s = load_settings();
                        let cmd = if s.cluster_token.is_empty() {
                            format!("sudo cyangrid-join {local_ip}")
                        } else {
                            format!("sudo cyangrid-join {local_ip} {}", s.cluster_token)
                        };
                        let json = serde_json::json!({ "ip": local_ip, "command": cmd });
                        ("200 OK", "application/json", json.to_string())
                    }
                    ("GET", "/api/status") => {
                        let local_m = local_ref.lock().unwrap().clone();
                        let peer_list: Vec<NodeManifest> =
                            peers_ref.lock().unwrap().values().cloned().collect();
                        let log_list = logs_ref.lock().unwrap().clone();
                        let job_list = jobs_ref.lock().unwrap().clone();
                        let json = serde_json::json!({
                            "local": local_m,
                            "peers": peer_list,
                            "logs": log_list,
                            "jobs": job_list
                        });
                        ("200 OK", "application/json", json.to_string())
                    }
                    ("GET", "/api/settings") => {
                        let s = load_settings();
                        ("200 OK", "application/json", serde_json::to_string(&s).unwrap_or_default())
                    }
                    ("POST", "/api/settings") => match serde_json::from_str::<CyanGridSettings>(body) {
                        Ok(new_cfg) => match save_settings(&new_cfg) {
                            Ok(()) => {
                                push_log(&logs_ref, "Saved node settings".to_string());
                                ("200 OK", "text/plain", "Settings saved.".to_string())
                            }
                            Err(e) => ("500 Internal Server Error", "text/plain", e),
                        },
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/peers/drain") => match serde_json::from_str::<PeerAddrRequest>(body) {
                        Ok(req) => {
                            let local_addr = local_ref.lock().unwrap().addr.clone();
                            if req.addr == local_addr {
                                let mut g = local_ref.lock().unwrap();
                                g.draining = !g.draining;
                                let msg = format!("Local node draining = {}", g.draining);
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            } else if let Some(p) = peers_ref.lock().unwrap().get_mut(&req.addr) {
                                p.draining = !p.draining;
                                let msg = format!("Peer {} draining = {}", p.node_id, p.draining);
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            } else {
                                ("404 Not Found", "text/plain", format!("Peer {} not found", req.addr))
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/peers/remove") => match serde_json::from_str::<PeerAddrRequest>(body) {
                        Ok(req) => {
                            if peers_ref.lock().unwrap().remove(&req.addr).is_some() {
                                let msg = format!("Removed peer {}", req.addr);
                                push_log(&logs_ref, msg.clone());
                                ("200 OK", "text/plain", msg)
                            } else {
                                ("404 Not Found", "text/plain", format!("Peer {} not found", req.addr))
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/scan-now") => {
                        let local_addr = local_ref.lock().unwrap().addr.clone();
                        let local_ip = local_addr.split(':').next().unwrap_or("127.0.0.1");
                        let mut targets = Vec::new();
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
                                let p_ref = Arc::clone(&peers_ref);
                                futs.push(tokio::spawn(async move {
                                    if tokio::time::timeout(
                                        std::time::Duration::from_millis(160),
                                        TcpStream::connect(&target),
                                    )
                                    .await
                                    .is_ok()
                                    {
                                        if let Ok(m) = fetch_peer_manifest(&target, "lan-scan").await {
                                            p_ref.lock().unwrap().insert(m.addr.clone(), m);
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
                        let msg = format!("Network scan complete ({found} peer(s) found)");
                        push_log(&logs_ref, msg.clone());
                        ("200 OK", "text/plain", msg)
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
                    ("POST", "/api/snapraid/fix") => match serde_json::from_str::<SnapraidFixRequest>(body) {
                        Ok(req) => match run_snapraid_fix(&req.disk) {
                            Ok(msg) => {
                                push_log(&logs_ref, format!("SnapRAID fix {} completed", req.disk));
                                ("200 OK", "text/plain", msg)
                            }
                            Err(err) => {
                                push_log(&logs_ref, format!("SnapRAID fix error: {err}"));
                                ("400 Bad Request", "text/plain", err)
                            }
                        },
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/disks/format") => match serde_json::from_str::<FormatDiskRequest>(body) {
                        Ok(req) => {
                            let local_addr = local_ref.lock().unwrap().addr.clone();
                            let remote_target = req.node_addr.filter(|a| !a.is_empty() && a != &local_addr);
                            let res = if let Some(addr) = remote_target {
                                match validate_block_device(&req.device) {
                                    Ok(()) => {
                                        let safe_label = sanitize_label(&req.label);
                                        let cmd = format!(
                                            "sudo mkfs.ext4 -F -L {} {} && sudo /usr/local/bin/cyangrid-automount",
                                            safe_label, req.device
                                        );
                                        run_remote_shell(&addr, cmd).await
                                    }
                                    Err(e) => Err(e),
                                }
                            } else {
                                format_drive_ext4(&req.device, &req.label)
                            };
                            match res {
                                Ok(msg) => { push_log(&logs_ref, msg.clone()); ("200 OK", "text/plain", msg) }
                                Err(e) => ("400 Bad Request", "text/plain", e),
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/disks/evacuate") => match serde_json::from_str::<EvacuateDiskRequest>(body) {
                        Ok(req) => {
                            let local_addr = local_ref.lock().unwrap().addr.clone();
                            let remote_target = req.node_addr.filter(|a| !a.is_empty() && a != &local_addr);
                            let res = if let Some(addr) = remote_target {
                                match validate_disk_mount(&req.mount_path) {
                                    Ok(mp) => {
                                        let cmd = format!(
                                            "sudo rsync -aHAX --remove-source-files {mp}/ /mnt/cyangrid/cluster/ && sudo umount {mp}"
                                        );
                                        run_remote_shell(&addr, cmd).await
                                    }
                                    Err(e) => Err(e),
                                }
                            } else {
                                evacuate_drive(&req.mount_path)
                            };
                            match res {
                                Ok(msg) => { push_log(&logs_ref, msg.clone()); ("200 OK", "text/plain", msg) }
                                Err(e) => ("400 Bad Request", "text/plain", e),
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/disks/smart-test") => match serde_json::from_str::<SmartTestRequest>(body) {
                        Ok(req) => {
                            let local_addr = local_ref.lock().unwrap().addr.clone();
                            let remote_target = req.node_addr.filter(|a| !a.is_empty() && a != &local_addr);
                            let res = if let Some(addr) = remote_target {
                                if req.mode != "short" && req.mode != "long" {
                                    Err("SMART test mode must be 'short' or 'long'".to_string())
                                } else {
                                    match validate_block_device(&req.device) {
                                        Ok(()) => {
                                            let cmd = format!("sudo smartctl -t {} {}", req.mode, req.device);
                                            run_remote_shell(&addr, cmd).await
                                        }
                                        Err(e) => Err(e),
                                    }
                                }
                            } else {
                                run_smart_test(&req.device, &req.mode)
                            };
                            match res {
                                Ok(msg) => { push_log(&logs_ref, msg.clone()); ("200 OK", "text/plain", msg) }
                                Err(e) => ("400 Bad Request", "text/plain", e),
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
                    },
                    ("POST", "/api/disks/spindown") => match serde_json::from_str::<SpindownRequest>(body) {
                        Ok(req) => {
                            let local_addr = local_ref.lock().unwrap().addr.clone();
                            let remote_target = req.node_addr.filter(|a| !a.is_empty() && a != &local_addr);
                            let res = if let Some(addr) = remote_target {
                                match validate_block_device(&req.device) {
                                    Ok(()) => {
                                        let code = hdparm_spindown_code(req.minutes);
                                        let cmd = format!("sudo hdparm -S {} {}", code, req.device);
                                        run_remote_shell(&addr, cmd).await
                                    }
                                    Err(e) => Err(e),
                                }
                            } else {
                                set_disk_spindown(&req.device, req.minutes)
                            };
                            match res {
                                Ok(msg) => { push_log(&logs_ref, msg.clone()); ("200 OK", "text/plain", msg) }
                                Err(e) => ("400 Bad Request", "text/plain", e),
                            }
                        }
                        Err(e) => ("400 Bad Request", "text/plain", format!("Invalid JSON: {e}")),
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
                            let peer_list: Vec<NodeManifest> =
                                peers_ref.lock().unwrap().values().cloned().collect();

                            if tr.kind == "cpu" {
                                let end = tr.end.unwrap_or(10_000_000).max(1);
                                let record = dispatch_weighted_cpu_job(
                                    end,
                                    Arc::clone(&local_ref),
                                    peer_list,
                                )
                                .await;
                                let summary = format!(
                                    "{} [{} ms] {} -> {}",
                                    record.job_id,
                                    record.duration_ms,
                                    record.nodes_used.join(", "),
                                    record.summary
                                );
                                push_job(&jobs_ref, record);
                                push_log(&logs_ref, summary.clone());
                                ("200 OK", "text/plain", summary)
                            } else {
                                let kind = match tr.kind.as_str() {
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
