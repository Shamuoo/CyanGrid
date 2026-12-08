mod files;
mod manifest;
mod net;
mod probe;
mod settings;
mod web;
mod worker;

use crate::manifest::{JobRecord, NodeManifest};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::time::{interval, Duration};

#[tokio::main]
async fn main() {
    let app_settings = settings::load_settings();

    if !app_settings.disks.is_empty() {
        match settings::mount_mergerfs_pool(&app_settings) {
            Ok(msg) => println!("[POOL] {msg}"),
            Err(err) => eprintln!("[POOL WARN] {err}"),
        }
        match settings::write_snapraid_config(&app_settings) {
            Ok(msg) => println!("[SNAPRAID] {msg}"),
            Err(err) => eprintln!("[SNAPRAID INFO] {err}"),
        }
    }

    let task_port = app_settings.task_port;
    let web_port = app_settings.web_port;

    let manifest = probe::collect_manifest(task_port);
    worker::print_running_banner(&manifest);

    let local = Arc::new(Mutex::new(manifest));
    let peers: Arc<Mutex<HashMap<String, NodeManifest>>> = Arc::new(Mutex::new(HashMap::new()));
    let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let jobs: Arc<Mutex<Vec<JobRecord>>> = Arc::new(Mutex::new(Vec::new()));

    // Background live telemetry refresher (every 3s; S.M.A.R.T. cached 60s)
    let local_bg = Arc::clone(&local);
    tokio::spawn(async move {
        let mut tick = interval(Duration::from_secs(3));
        loop {
            tick.tick().await;
            if let Ok(mut m) = local_bg.lock() {
                probe::refresh_manifest_live(&mut m);
            }
        }
    });

    // TCP Task Listener
    let listener = TcpListener::bind(format!("0.0.0.0:{task_port}"))
        .await
        .expect("Failed to bind CyanGrid task port");
    tokio::spawn(worker::serve_task_listener(listener, Arc::clone(&local)));

    // UDP Discovery & Heartbeat Pruner
    tokio::spawn(net::start_udp_discovery(Arc::clone(&local), Arc::clone(&peers)));
    tokio::spawn(net::start_heartbeat_pruner(Arc::clone(&peers)));

    // Web Console
    tokio::spawn(web::start_web_server(
        web_port,
        Arc::clone(&local),
        Arc::clone(&peers),
        Arc::clone(&logs),
        Arc::clone(&jobs),
    ));

    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }

    println!("\n[SHUTDOWN] Stopping CyanGrid node...");
}
