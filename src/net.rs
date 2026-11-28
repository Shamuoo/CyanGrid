use crate::manifest::NodeManifest;
use crate::worker::fetch_peer_manifest;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::net::{TcpStream, UdpSocket};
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
    local_manifest: Arc<Mutex<NodeManifest>>,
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

    let send_socket = Arc::new(socket);
    let recv_socket = Arc::clone(&send_socket);
    let sender_local = Arc::clone(&local_manifest);

    tokio::spawn(async move {
        let mut ticker = time::interval(Duration::from_secs(2));
        loop {
            ticker.tick().await;
            let bytes = sender_local
                .lock()
                .ok()
                .and_then(|g| serde_json::to_vec(&*g).ok());
            if let Some(announce_bytes) = bytes {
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
        }
    });

    let mut buf = vec![0_u8; 16384];
    loop {
        match recv_socket.recv_from(&mut buf).await {
            Ok((len, _src)) => {
                if let Ok(mut remote) = serde_json::from_slice::<NodeManifest>(&buf[..len]) {
                    let (local_id, local_addr) = local_manifest
                        .lock()
                        .map(|g| (g.node_id.clone(), g.addr.clone()))
                        .unwrap_or_default();
                    if remote.node_id != local_id && remote.addr != local_addr {
                        if remote.link_type.is_empty() || remote.link_type == "local" {
                            remote.link_type = "udp-lan".to_string();
                        }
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

pub async fn start_subnet_scanner(
    local_manifest: Arc<Mutex<NodeManifest>>,
    peer_count: Arc<AtomicUsize>,
    peers_list: Arc<Mutex<Vec<NodeManifest>>>,
) {
    let mut ticker = time::interval(Duration::from_secs(12));
    loop {
        ticker.tick().await;

        let local_addr = local_manifest
            .lock()
            .map(|g| g.addr.clone())
            .unwrap_or_else(|_| "127.0.0.1:7421".to_string());
        let local_ip_str = local_addr.split(':').next().unwrap_or("127.0.0.1");
        let parsed_ip: Option<Ipv4Addr> =
            local_ip_str.parse::<IpAddr>().ok().and_then(|ip| match ip {
                IpAddr::V4(v4) => Some(v4),
                IpAddr::V6(_) => None,
            });

        let mut candidate_ips: Vec<Ipv4Addr> = vec![Ipv4Addr::new(127, 0, 0, 1)];
        if let Some(ip) = parsed_ip {
            let [a, b, c, _] = ip.octets();
            for host in 1..=254_u8 {
                let cand = Ipv4Addr::new(a, b, c, host);
                if cand != ip {
                    candidate_ips.push(cand);
                }
            }
        }

        let ports: [u16; 6] = [7421, 7422, 7423, 7424, 7425, 7426];

        for batch in candidate_ips.chunks(32) {
            let mut futs = Vec::new();
            for &ip in batch {
                for &port in &ports {
                    let target = format!("{ip}:{port}");
                    if target == local_addr {
                        continue;
                    }
                    let already_known = peers_list
                        .lock()
                        .map(|g| g.iter().any(|p| p.addr == target))
                        .unwrap_or(false);
                    if already_known {
                        continue;
                    }

                    let peers_ref = Arc::clone(&peers_list);
                    let count_ref = Arc::clone(&peer_count);
                    futs.push(tokio::spawn(async move {
                        let connect_ok = time::timeout(
                            Duration::from_millis(180),
                            TcpStream::connect(&target),
                        )
                        .await;
                        if let Ok(Ok(stream)) = connect_ok {
                            drop(stream);
                            if let Ok(Ok(manifest)) = time::timeout(
                                Duration::from_millis(700),
                                fetch_peer_manifest(&target, "subnet-tcp"),
                            )
                            .await
                            {
                                register_peer(manifest, &peers_ref, &count_ref);
                            }
                        }
                    }));
                }
            }
            for f in futs {
                let _ = f.await;
            }
        }
    }
}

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

        let mut refreshed: Vec<NodeManifest> = Vec::new();
        for peer in &snapshot {
            let link = if peer.link_type.is_empty() {
                "tcp".to_string()
            } else {
                peer.link_type.clone()
            };
            let check = time::timeout(
                Duration::from_secs(2),
                fetch_peer_manifest(&peer.addr, &link),
            )
            .await;

            match check {
                Ok(Ok(updated)) => refreshed.push(updated),
                _ => {
                    println!(
                        "\n[PEER PRUNED] {} ({}) did not respond to heartbeat",
                        peer.node_id, peer.addr
                    );
                }
            }
        }

        if let Ok(mut guard) = peers_list.lock() {
            *guard = refreshed;
            peer_count.store(guard.len(), Ordering::Relaxed);
        }
    }
}

#[derive(Debug, Clone)]
pub struct EthernetLinkInfo {
    pub iface: String,
    pub operstate: String,
    pub carrier_up: bool,
}

pub fn list_active_ethernet_interfaces() -> Vec<EthernetLinkInfo> {
    let mut links = Vec::new();
    let entries = match fs::read_dir("/sys/class/net") {
        Ok(e) => e,
        Err(_) => return links,
    };

    for entry in entries.flatten() {
        let iface = entry.file_name().to_string_lossy().to_string();
        if iface == "lo"
            || iface.starts_with("docker")
            || iface.starts_with("veth")
            || iface.starts_with("br-")
        {
            continue;
        }
        let is_wired = entry.path().join("device").exists()
            || iface.starts_with("en")
            || iface.starts_with("eth");
        if !is_wired {
            continue;
        }

        let operstate = fs::read_to_string(entry.path().join("operstate"))
            .unwrap_or_else(|_| "unknown".to_string())
            .trim()
            .to_string();
        let carrier_up = fs::read_to_string(entry.path().join("carrier"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);

        if carrier_up {
            links.push(EthernetLinkInfo {
                iface,
                operstate,
                carrier_up,
            });
        }
    }

    links
}

pub async fn start_direct_ethernet_pairing(
    local_manifest: Arc<Mutex<NodeManifest>>,
    peer_count: Arc<AtomicUsize>,
    peers_list: Arc<Mutex<Vec<NodeManifest>>>,
) {
    let mut ticker = time::interval(Duration::from_secs(4));
    let ports: [u16; 4] = [7421, 7422, 7424, 7425];

    loop {
        ticker.tick().await;

        let active_eth = list_active_ethernet_interfaces();
        if active_eth.is_empty() {
            continue;
        }

        let local_addr = local_manifest
            .lock()
            .map(|g| g.addr.clone())
            .unwrap_or_else(|_| "127.0.0.1:7421".to_string());
        let local_ip_str = local_addr.split(':').next().unwrap_or("127.0.0.1");
        let parsed_local_ip: Option<Ipv4Addr> =
            local_ip_str.parse::<IpAddr>().ok().and_then(|ip| match ip {
                IpAddr::V4(v4) => Some(v4),
                IpAddr::V6(_) => None,
            });

        let mut candidates: Vec<Ipv4Addr> = Vec::new();
        if let Some(ip) = parsed_local_ip {
            let [a, b, c, _] = ip.octets();
            for host in 1..=254_u8 {
                let cand = Ipv4Addr::new(a, b, c, host);
                if cand != ip {
                    candidates.push(cand);
                }
            }
        }
        for host in 1..=32_u8 {
            let ll = Ipv4Addr::new(169, 254, 1, host);
            if Some(ll) != parsed_local_ip {
                candidates.push(ll);
            }
        }

        for batch in candidates.chunks(32) {
            let mut futs = Vec::new();
            for &ip in batch {
                for &port in &ports {
                    let target = format!("{ip}:{port}");
                    if target == local_addr {
                        continue;
                    }
                    let already_known = peers_list
                        .lock()
                        .map(|g| g.iter().any(|p| p.addr == target))
                        .unwrap_or(false);
                    if already_known {
                        continue;
                    }

                    let peers_ref = Arc::clone(&peers_list);
                    let count_ref = Arc::clone(&peer_count);
                    let ifaces_label: String = active_eth
                        .iter()
                        .map(|l| l.iface.as_str())
                        .collect::<Vec<_>>()
                        .join(",");

                    futs.push(tokio::spawn(async move {
                        let conn = time::timeout(
                            Duration::from_millis(140),
                            TcpStream::connect(&target),
                        )
                        .await;
                        if let Ok(Ok(stream)) = conn {
                            drop(stream);
                            if let Ok(Ok(manifest)) = time::timeout(
                                Duration::from_millis(600),
                                fetch_peer_manifest(&target, "eth-direct"),
                            )
                            .await
                            {
                                println!(
                                    "\n[ETH AUTO-PAIR] Paired with {} ({}) over [{}]",
                                    manifest.node_id, target, ifaces_label
                                );
                                register_peer(manifest, &peers_ref, &count_ref);
                            }
                        }
                    }));
                }
            }
            for f in futs {
                let _ = f.await;
            }
        }
    }
}
