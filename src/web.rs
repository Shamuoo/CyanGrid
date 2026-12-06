use crate::manifest::{ComputeTask, NodeManifest, TaskKind};
use crate::settings::{
    evacuate_drive, format_drive_ext4, load_settings, mount_mergerfs_pool, run_smart_test,
    run_snapraid_cmd, save_settings, set_disk_spindown, write_snapraid_config, CyanGridSettings,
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
struct FormatDiskRequest {
    device: String,
    label: String,
}

#[derive(Deserialize)]
struct EvacuateDiskRequest {
    mount_path: String,
}

#[derive(Deserialize)]
struct SmartTestRequest {
    device: String,
    mode: String,
}

#[derive(Deserialize)]
struct SpindownRequest {
    device: String,
    minutes: u16,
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

const SETTINGS_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>CyanGrid — Node & OTA Settings</title>
  <style>
    body { font-family: system-ui, -apple-system, sans-serif; background: #0b1120; color: #e2e8f0; display: flex; justify-content: center; margin: 0; padding: 24px; }
    .box { width: 100%; max-width: 520px; background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 22px; }
    h1 { color: #38bdf8; margin: 0 0 6px; font-size: 1.35rem; }
    .sub { color: #94a3b8; font-size: 0.85rem; margin-bottom: 16px; }
    label { display: block; font-size: 0.84rem; color: #cbd5e1; margin: 12px 0 4px; font-weight: 600; }
    input, select { width: 100%; box-sizing: border-box; background: #0f172a; color: #e2e8f0; border: 1px solid #334155; border-radius: 6px; padding: 9px; font-size: 0.92rem; }
    .actions { display: flex; gap: 10px; margin-top: 18px; }
    button, a { flex: 1; text-align: center; text-decoration: none; padding: 10px; border-radius: 6px; font-weight: 600; border: none; cursor: pointer; font-size: 0.92rem; }
    button { background: #0284c7; color: #fff; }
    button:hover { background: #0369a1; }
    a { background: #334155; color: #e2e8f0; }
    a:hover { background: #475569; }
    #msg { margin-top: 12px; color: #6ee7b7; font-size: 0.88rem; min-height: 1.2em; }
    footer { margin-top: 18px; text-align: right; color: #64748b; font-size: 0.78rem; }
  </style>
</head>
<body>
  <div class="box">
    <h1>CyanGrid Node Settings</h1>
    <div class="sub">Configure node identity, security token, storage policy, and GitHub OTA updates.</div>

    <label for="node_name">Node Name</label>
    <input id="node_name" type="text" placeholder="e.g. vintage-nas-1" />

    <label for="node_role">Node Role</label>
    <select id="node_role">
      <option value="node">Node OS (Headless Worker)</option>
      <option value="terminal">Terminal OS (Desktop)</option>
    </select>

    <label for="cluster_token">Cluster Security Token (blank = open LAN)</label>
    <input id="cluster_token" type="password" placeholder="Optional shared secret" />

    <label for="github_repo">GitHub Repo for OTA Updates (e.g. YourUser/CyanGrid)</label>
    <input id="github_repo" type="text" placeholder="owner/CyanGrid" />

    <label for="github_token">GitHub Token (optional, contents:read for private repos)</label>
    <input id="github_token" type="password" placeholder="github_pat_..." />

    <label for="merge_policy">Storage Merge Policy (mergerfs)</label>
    <select id="merge_policy">
      <option value="mfs">Most Free Space (mfs)</option>
      <option value="epmfs">Existing Path, Most Free Space (epmfs)</option>
      <option value="ff">First Found (ff)</option>
    </select>

    <label for="resource_cap_pct">Resource Cap % (10–95)</label>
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
      for (const k of ['node_name', 'node_role', 'cluster_token', 'github_repo', 'github_token', 'merge_policy', 'resource_cap_pct']) {
        const el = document.getElementById(k);
        if (el) el.value = cfg[k] ?? '';
      }
    }
    async function save() {
      const payload = {
        ...cfg,
        node_name: document.getElementById('node_name').value.trim(),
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
    body { font-family: system-ui, -apple-system, sans-serif; background: #0b1120; color: #e2e8f0; margin: 0; padding: 20px; }
    h1 { color: #38bdf8; margin: 0 0 6px; }
    h2 { color: #e2e8f0; font-size: 1.05rem; margin-top: 0; }
    .topbar { display: flex; justify-content: space-between; align-items: center; flex-wrap: wrap; gap: 10px; margin-bottom: 18px; }
    .nav-link { color: #38bdf8; text-decoration: none; font-weight: 600; background: #1e293b; border: 1px solid #334155; padding: 8px 12px; border-radius: 6px; font-size: 0.88rem; }
    .nav-link:hover { background: #334155; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 14px; margin-bottom: 18px; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 16px; margin-bottom: 18px; }
    .big { font-size: 1.5rem; font-weight: 700; color: #38bdf8; }
    .row { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; align-items: center; }
    input, select, button { background: #0f172a; color: #e2e8f0; border: 1px solid #334155; border-radius: 6px; padding: 7px 10px; font-size: 0.88rem; }
    button { background: #0284c7; border-color: #0284c7; cursor: pointer; font-weight: 600; }
    button:hover { background: #0369a1
