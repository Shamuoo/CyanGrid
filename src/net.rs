use crate::manifest::NodeManifest;
use crate::worker::fetch_peer_manifest;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::UdpSocket;
use tokio::time::{interval, Duration};

pub const DISCOVERY_PORT: u16 = 7423;

pub async fn start_udp_discovery(
    local: Arc<Mutex<NodeManifest>>,
    peers: Arc<Mutex<HashMap<String, NodeManifest>>>,
) {
    let sock = match UdpSocket::bind(format!("0.0.0.0:{DISCOVERY_PORT}")).await {
        Ok(s) => s,
        Err(_) => return,
    };
    let _ = sock.set_broadcast(true);
    let sock = Arc::new(sock);

    // Broadcaster
    let sock_tx = Arc::clone(&sock);
    let local_tx = Arc::clone(&local);
    tokio::spawn(async move {
        let mut tick = interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            let addr = local_tx.lock().unwrap().addr.clone();
            let msg = format!("CYANGRID_HELLO {addr}");
            let _ = sock_tx.send_to(msg.as_bytes(), format!("255.255.255.255:{DISCOVERY_PORT}")).await;
        }
    });

    // Listener
    let mut buf = [0u8; 512];
    loop {
        if let Ok((len, _src)) = sock.recv_from(&mut buf).await {
            let text = String::from_utf8_lossy(&buf[..len]);
            if let Some(peer_addr) = text.trim().strip_prefix("CYANGRID_HELLO ") {
                let my_addr = local.lock().unwrap().addr.clone();
                if peer_addr == my_addr {
                    continue;
                }
                let peer_addr = peer_addr.to_string();
                let peers_ref = Arc::clone(&peers);
                tokio::spawn(async move {
                    if let Ok(manifest) = fetch_peer_manifest(&peer_addr, "udp").await {
                        if let Ok(mut g) = peers_ref.lock() {
                            g.insert(manifest.addr.clone(), manifest);
                        }
                    }
                });
            }
        }
    }
}

pub async fn start_heartbeat_pruner(peers: Arc<Mutex<HashMap<String, NodeManifest>>>) {
    let mut tick = interval(Duration::from_secs(8));
    loop {
        tick.tick().await;
        let addrs: Vec<(String, String)> = {
            let g = peers.lock().unwrap();
            g.values()
                .map(|m| (m.addr.clone(), m.link_type.clone()))
                .collect()
        };

        for (addr, link_type) in addrs {
            match fetch_peer_manifest(&addr, &link_type).await {
                Ok(updated) => {
                    if let Ok(mut g) = peers.lock() {
                        g.insert(addr, updated);
                    }
                }
                Err(_) => {
                    if let Ok(mut g) = peers.lock() {
                        g.remove(&addr);
                    }
                }
            }
        }
    }
}
