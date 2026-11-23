use crate::manifest::{ComputeTask, NodeManifest, TaskKind};
use crate::worker::{empty_gpu_placeholder, send_task_to_peer};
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

pub async fn start_subnet_scanner(
    local_manifest: NodeManifest,
    peer_count: Arc<AtomicUsize>,
    peers_list: Arc<Mutex<Vec<NodeManifest>>>,
) {
    let local_ip_str = local_manifest.addr.split(':').next().unwrap_or("127.0.0.1");
    let parsed_ip: Option<Ipv4Addr> = local_ip_str.parse::<IpAddr>().ok().and_then(|ip| match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    });

    let mut ticker = time::interval(Duration::from_secs(12));
    loop {
        ticker.tick().await;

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
                    if target == local_manifest.addr {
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
                            let ping = ComputeTask {
                                task_id: "net-scan-probe".to_string(),
                                kind: TaskKind::SumSquaresRange { start: 0, end: 4 },
                            };
                            if time::timeout(
                                Duration::from_millis(600),
                                send_task_to_peer(&target, &ping),
                            )
                            .await
                            .is_ok()
                            {
                                let gpu = empty_gpu_placeholder();
                                register_peer(
                                    NodeManifest {
                                        node_id: format!("peer-{target}"),
                                        addr: target.clone(),
                                        arch: "discovered".to_string(),
                                        cpu_cores: 0,
                                        ram_free_mb: 0,
                                        storage_free_mb: 0,
                                        gpu: gpu.clone(),
                                        gpus: vec![gpu],
                                    },
                                    &peers_ref,
                                    &count_ref,
                                );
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
    local_manifest: NodeManifest,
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

        let local_ip_str = local_manifest.addr.split(':').next().unwrap_or("127.0.0.1");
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
                    if target == local_manifest.addr {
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
                            let ping = ComputeTask {
                                task_id: "eth-autopair".to_string(),
                                kind: TaskKind::SumSquaresRange { start: 0, end: 4 },
                            };
                            if time::timeout(
                                Duration::from_millis(500),
                                send_task_to_peer(&target, &ping),
                            )
                            .await
                            .is_ok()
                            {
                                println!(
                                    "\n[ETH AUTO-PAIR] Paired with {} over [{}]",
                                    target, ifaces_label
                                );
                                let gpu = empty_gpu_placeholder();
                                register_peer(
                                    NodeManifest {
                                        node_id: format!("eth-{target}"),
                                        addr: target.clone(),
                                        arch: "eth-direct".to_string(),
                                        cpu_cores: 0,
                                        ram_free_mb: 0,
                                        storage_free_mb: 0,
                                        gpu: gpu.clone(),
                                        gpus: vec![gpu],
                                    },
                                    &peers_ref,
                                    &count_ref,
                                );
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
