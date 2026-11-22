mod manifest;
mod net;
mod probe;
mod worker;

use manifest::NodeManifest;
use probe::TASK_PORT;
use std::sync::{atomic::AtomicUsize, Arc, Mutex};
use std::time::Duration;
use tokio::time;

#[tokio::main]
async fn main() {
    let run_tests = std::env::args().any(|arg| arg == "--test-compute");

    let local_manifest = probe::collect_manifest();
    worker::print_running_banner(&local_manifest);

    // Start TCP compute task server in the background
    let server_node_id = local_manifest.node_id.clone();
    tokio::spawn(async move {
        if let Err(err) = worker::start_task_server(server_node_id, TASK_PORT).await {
            eprintln!("\n[ERROR] Task server failed: {err}");
        }
    });

    if run_tests {
        // Give the background TCP server a moment to bind
        time::sleep(Duration::from_millis(250)).await;
        worker::run_builtin_tests(&local_manifest, TASK_PORT).await;
        return;
    }

    let peer_count = Arc::new(AtomicUsize::new(0));
    let peers_list: Arc<Mutex<Vec<NodeManifest>>> = Arc::new(Mutex::new(Vec::new()));

    let status_manifest = local_manifest.clone();
    let status_peers = Arc::clone(&peer_count);
    tokio::spawn(async move {
        worker::start_status_line(status_manifest, status_peers).await;
    });

    let discovery_manifest = local_manifest;
    let discovery_peers = Arc::clone(&peer_count);
    let discovery_list = Arc::clone(&peers_list);

    let result = tokio::task::spawn_blocking(move || {
        net::start_discovery(&discovery_manifest, discovery_peers, discovery_list)
    })
    .await;

    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => eprintln!("\n[ERROR] Network discovery failed: {err}"),
        Err(join_err) => eprintln!("\n[ERROR] Discovery task panicked: {join_err}"),
    }
}
