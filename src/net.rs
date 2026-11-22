use crate::manifest::{ComputeTask, NodeManifest, TaskKind};
use crate::worker::send_task_to_peer;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time;

pub const DISCOVERY_UDP_PORT: u16 = 7423;

pub fn register_peer(
    manifest: NodeManifest,
    peers_list: &Arc<Mutex<Vec<NodeManifest>>>,
    peer_count: &Arc<AtomicUsize>,
) {
    if let Ok(mut guard) = peers_list.lock() {
        if let Some(existing) = guard
            .iter_mut()
            .find(|p| p.node_id == manifest.node_id || p.addr == manifest.addr)
        {
            *existing = manifest;
        } else {
            guard.push(manifest);
        }
        peer_count.store(guard.len(), Ordering::Relaxed);
    }
}

pub async fn start_udp_discovery(
    local_manifest: NodeManifest,
    peer_count: Arc<AtomicUsize>,
    peers_list: Arc<Mutex<Vec<NodeManifest>>>,
) {
    let bind_addr: SocketAddr = format!("0.0.0.0:{DISCOVERY_UDP_PORT}").parse().unwrap();
    let socket = match UdpSocket::bind(bind_addr).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("\n[UDP DISCOVERY WARN] Bind {bind_addr} failed: {e}");
            return;
        }
    };
    let _ = socket.set_broadcast(true);

    let announce_bytes = match serde_json::to_vec(&local_manifest) {
        Ok(b) => b,
        Err(_) => return,
    };

    let send_socket = Arc::new(socket);
    let recv_socket = Arc::clone(&send_socket);
    let sender_local = local_manifest.clone();

    tokio::spawn(async move {
        let mut ticker = time::interval(Duration::from_secs(2));
        loop {
            ticker.tick().await;
            let _ = send_socket
                .send_to(
                    &announce_bytes,
                    format!("255.255.255.255:{DISCOVERY_UDP_PORT}"),
                )
                .await;
            let _ = send_socket
                .send_to(&announce_bytes, format!("127.0.0.1:{DISCOVERY_UDP_PORT}"))
                .await;
        }
    });

    let mut buf = vec![0_u8; 8192];
    loop {
        match recv_socket.recv_from(&mut buf).await {
            Ok((len, _src)) => {
                if let Ok(remote) = serde_json::from_slice::<NodeManifest>(&buf[..len]) {
                    if remote.node_id != sender_local.node_id
                        && remote.addr != sender_local.addr
                    {
                        register_peer(remote, &peers_list, &peer_count);
                    }
                }
            }
            Err(e) => {
                eprintln!("\n[UDP DISCOVERY WARN] Recv error: {e}");
                time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

/// Periodically probes peers with a tiny task and prunes any node that fails to respond.
pub async fn start_heartbeat_pruner(
    peer_count: Arc<AtomicUsize>,
    peers_list: Arc<Mutex<Vec<NodeManifest>>>,
) {
    let mut ticker = time::interval(Duration::from_secs(6));
    loop {
        ticker.tick().await;

        let snapshot: Vec<NodeManifest> = peers_list
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        if snapshot.is_empty() {
            continue;
        }

        let mut alive_ids = Vec::new();
        for peer in &snapshot {
            let probe = ComputeTask {
                task_id: "heartbeat-ping".to_string(),
                kind: TaskKind::SumSquaresRange { start: 0, end: 4 },
            };
            let check = time::timeout(
                Duration::from_secs(2),
                send_task_to_peer(&peer.addr, &probe),
            )
            .await;

            if matches!(check, Ok(Ok(_))) {
                alive_ids.push(peer.node_id.clone());
            } else {
                println!(
                    "\n[PEER PRUNED] {} ({}) did not respond to heartbeat",
                    peer.node_id, peer.addr
                );
            }
        }

        if let Ok(mut guard) = peers_list.lock() {
            guard.retain(|p| alive_ids.contains(&p.node_id));
            peer_count.store(guard.len(), Ordering::Relaxed);
        }
    }
}
