mod manifest;
mod net;
mod probe;
mod worker;

use std::sync::{atomic::AtomicUsize, Arc};

#[tokio::main]
async fn main() {
    let local_manifest = probe::collect_manifest();
    worker::print_running_banner(&local_manifest);

    let peer_count = Arc::new(AtomicUsize::new(0));
    let status_manifest = local_manifest.clone();
    let status_peers = Arc::clone(&peer_count);

    tokio::spawn(async move {
        worker::start_status_line(status_manifest, status_peers).await;
    });

    let discovery_manifest = local_manifest;
    let discovery_peers = Arc::clone(&peer_count);

    let result = tokio::task::spawn_blocking(move || {
        net::start_discovery(&discovery_manifest, discovery_peers)
    })
    .await;

    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => eprintln!("\n[ERROR] Network discovery failed: {err}"),
        Err(join_err) => eprintln!("\n[ERROR] Discovery task panicked: {join_err}"),
    }
}
