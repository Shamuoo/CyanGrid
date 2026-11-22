mod manifest;
mod net;
mod probe;
mod worker;

use manifest::{ComputeTask, NodeManifest, TaskKind};
use probe::TASK_PORT;
use std::sync::{atomic::AtomicUsize, Arc, Mutex};
use std::time::Duration;
use tokio::time;

async fn run_cluster_demo(local_manifest: &NodeManifest, peers: Arc<Mutex<Vec<NodeManifest>>>) {
    // Give mDNS a short window to discover peers on the LAN
    time::sleep(Duration::from_secs(3)).await;

    let mut targets: Vec<(String, String)> = vec![(
        local_manifest.node_id.clone(),
        local_manifest.addr.clone(),
    )];

    if let Ok(guard) = peers.lock() {
        for p in guard.iter() {
            targets.push((p.node_id.clone(), p.addr.clone()));
        }
    }

    let total_end: u64 = 10_000_000;
    let chunks = targets.len().max(1) as u64;
    let step = total_end / chunks;

    let mut handles = Vec::new();
    for (idx, (node_id, addr)) in targets.into_iter().enumerate() {
        let start = idx as u64 * step;
        let end = if idx as u64 + 1 == chunks {
            total_end
        } else {
            (idx as u64 + 1) * step
        };

        let task = ComputeTask {
            task_id: format!("chunk-{idx}"),
            kind: TaskKind::SumSquaresRange { start, end },
        };

        handles.push(tokio::spawn(async move {
            worker::send_task_to_peer(&addr, &task)
                .await
                .map(|res| (node_id, res))
        }));
    }

    let mut grand_total: u128 = 0;
    for h in handles {
        match h.await {
            Ok(Ok((node_id, res))) => {
                grand_total += res.value;
                println!(
                    "\n[CHUNK RESULT] {} via {} -> sum={}, time={} ms",
                    res.task_id, node_id, res.value, res.duration_ms
                );
            }
            Ok(Err(err)) => {
                eprintln!("\n[CHUNK ERR] {err}");
            }
            Err(join_err) => {
                eprintln!("\n[CHUNK JOIN ERR] {join_err}");
            }
        }
    }

    println!("\n[CLUSTER JOB COMPLETE] Grand Total = {grand_total}");
}

#[tokio::main]
async fn main() {
    let local_manifest = probe::collect_manifest();
    worker::print_running_banner(&local_manifest);

    let peer_count = Arc::new(AtomicUsize::new(0));
    let peers_list: Arc<Mutex<Vec<NodeManifest>>> = Arc::new(Mutex::new(Vec::new()));

    // 1. Live status bar
    let status_manifest = local_manifest.clone();
    let status_peers = Arc::clone(&peer_count);
    tokio::spawn(async move {
        worker::start_status_line(status_manifest, status_peers).await;
    });

    // 2. TCP compute task server
    let server_node_id = local_manifest.node_id.clone();
    tokio::spawn(async move {
        if let Err(err) = worker::start_task_server(server_node_id, TASK_PORT).await {
            eprintln!("\n[ERROR] Task server failed: {err}");
        }
    });

    // 3. Dispatch a split compute job after peer discovery window
    let demo_manifest = local_manifest.clone();
    let demo_peers = Arc::clone(&peers_list);
    tokio::spawn(async move {
        run_cluster_demo(&demo_manifest, demo_peers).await;
    });

    // 4. mDNS peer discovery loop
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
