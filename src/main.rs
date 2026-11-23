mod manifest;
mod net;
mod probe;
mod settings;
mod web;
mod worker;

use manifest::{ComputeTask, NodeManifest, TaskKind};
use probe::DEFAULT_TASK_PORT;
use std::process::Command;
use std::sync::{atomic::AtomicUsize, Arc, Mutex};
use std::time::Duration;
use tokio::time;
use web::DEFAULT_WEB_PORT;

struct CliConfig {
    run_tests: bool,
    no_status: bool,
    install_rust: bool,
    start_port: u16,
    web_port: u16,
    job_end: u64,
    peers: Vec<String>,
}

fn parse_args() -> CliConfig {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg = CliConfig {
        run_tests: false,
        no_status: false,
        install_rust: false,
        start_port: DEFAULT_TASK_PORT,
        web_port: DEFAULT_WEB_PORT,
        job_end: 10_000_000,
        peers: Vec::new(),
    };

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--test-compute" => cfg.run_tests = true,
            "--no-status" => cfg.no_status = true,
            "--install-rust" => cfg.install_rust = true,
            "--port" => {
                if let Some(val) = args.get(i + 1) {
                    if let Ok(p) = val.parse::<u16>() {
                        cfg.start_port = p;
                    }
                    i += 1;
                }
            }
            "--web-port" => {
                if let Some(val) = args.get(i + 1) {
                    if let Ok(p) = val.parse::<u16>() {
                        cfg.web_port = p;
                    }
                    i += 1;
                }
            }
            "--end" => {
                if let Some(val) = args.get(i + 1) {
                    if let Ok(e) = val.parse::<u64>() {
                        cfg.job_end = e.max(1);
                    }
                    i += 1;
                }
            }
            "--peer" => {
                if let Some(val) = args.get(i + 1) {
                    cfg.peers.push(val.clone());
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    cfg
}

fn ensure_rust_toolchain(force_install: bool) {
    let has_cargo = Command::new("cargo").arg("--version").output().is_ok();
    let has_rustc = Command::new("rustc").arg("--version").output().is_ok();

    if has_cargo && has_rustc && !force_install {
        return;
    }

    println!("[RUST INSTALLER] Checking/installing Rust toolchain via rustup...");
    let status = Command::new("sh")
        .arg("-c")
        .arg("curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y")
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("[RUST INSTALLER] Rust installed. Ensure $HOME/.cargo/bin is in PATH.");
        }
        Ok(s) => eprintln!("[RUST INSTALLER] Installer exited with status: {s}"),
        Err(e) => eprintln!("[RUST INSTALLER] Failed to run installer: {e}"),
    }
}

async fn run_cluster_demo(
    local_manifest: &NodeManifest,
    peers: Arc<Mutex<Vec<NodeManifest>>>,
    job_end: u64,
) {
    time::sleep(Duration::from_secs(3)).await;

    let peer_snapshot: Vec<NodeManifest> = peers
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let mut targets: Vec<(String, String)> = vec![(
        local_manifest.node_id.clone(),
        local_manifest.addr.clone(),
    )];
    for p in &peer_snapshot {
        targets.push((p.node_id.clone(), p.addr.clone()));
    }

    let chunks = targets.len().max(1) as u64;
    let step = job_end / chunks;

    let mut handles = Vec::new();
    for (idx, (node_id, addr)) in targets.into_iter().enumerate() {
        let start = idx as u64 * step;
        let end = if idx as u64 + 1 == chunks {
            job_end
        } else {
            (idx as u64 + 1) * step
        };

        let task = ComputeTask {
            task_id: format!("cpu-chunk-{idx}"),
            kind: TaskKind::SumSquaresRange { start, end },
        };

        handles.push(tokio::spawn(async move {
            worker::send_task_to_peer(&addr, &task)
                .await
                .map(|res| (node_id, res))
        }));
    }

    let gpu_target = worker::pick_gpu_node(local_manifest, &peer_snapshot);
    let gpu_target_id = gpu_target.node_id.clone();
    let gpu_target_addr = gpu_target.addr.clone();
    let gpu_handle = tokio::spawn(async move {
        let task = ComputeTask {
            task_id: "gpu-multi-0".to_string(),
            kind: TaskKind::GpuScaleAdd {
                count: 262_144,
                scale: 3,
                bias: 1,
                gpu_index: None,
            },
        };
        worker::send_task_to_peer(&gpu_target_addr, &task)
            .await
            .map(|res| (gpu_target_id, res))
    });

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
            Ok(Err(err)) => eprintln!("\n[CHUNK ERR] {err}"),
            Err(join_err) => eprintln!("\n[CHUNK JOIN ERR] {join_err}"),
        }
    }

    match gpu_handle.await {
        Ok(Ok((node_id, res))) => println!(
            "\n[GPU TASK RESULT] {} via {} -> sum={}, time={} ms",
            res.task_id, node_id, res.value, res.duration_ms
        ),
        Ok(Err(err)) => eprintln!("\n[GPU TASK ERR] {err}"),
        Err(join_err) => eprintln!("\n[GPU TASK JOIN ERR] {join_err}"),
    }

    println!("\n[CLUSTER JOB COMPLETE] CPU SumSquares Total (0..{job_end}) = {grand_total}");
}

#[tokio::main]
async fn main() {
    let cfg = parse_args();
    let app_settings = settings::load_settings();

    if cfg.install_rust
        || (app_settings.auto_install_rust
            && Command::new("cargo").arg("--version").output().is_err())
    {
        ensure_rust_toolchain(cfg.install_rust);
        if cfg.install_rust {
            return;
        }
    }

    if !app_settings.disks.is_empty() {
        match settings::mount_mergerfs_pool(&app_settings) {
            Ok(msg) => println!("[POOL] {msg}"),
            Err(err) => eprintln!("[POOL WARN] {err}"),
        }
    }

    let start_port = if cfg.start_port == DEFAULT_TASK_PORT {
        app_settings.task_port
    } else {
        cfg.start_port
    };
    let web_port = if cfg.web_port == DEFAULT_WEB_PORT {
        app_settings.web_port
    } else {
        cfg.web_port
    };
    let job_end = if cfg.job_end == 10_000_000 {
        app_settings.default_cpu_end
    } else {
        cfg.job_end
    };

    let (listener, bound_port) = match worker::bind_task_listener(start_port).await {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("[FATAL] {err}");
            return;
        }
    };

    let local_manifest = probe::collect_manifest(bound_port);
    worker::print_running_banner(&local_manifest);

    let server_node_id = local_manifest.node_id.clone();
    tokio::spawn(async move {
        if let Err(err) = worker::serve_task_listener(server_node_id, listener).await {
            eprintln!("\n[ERROR] Task server failed: {err}");
        }
    });

    if cfg.run_tests {
        worker::run_builtin_tests(&local_manifest, bound_port).await;
        return;
    }

    let peer_count = Arc::new(AtomicUsize::new(0));
    let peers_list: Arc<Mutex<Vec<NodeManifest>>> = Arc::new(Mutex::new(Vec::new()));

    for peer_addr in &cfg.peers {
        let probe_task = ComputeTask {
            task_id: "startup-link".to_string(),
            kind: TaskKind::SumSquaresRange { start: 0, end: 10 },
        };
        if let Ok(res) = worker::send_task_to_peer(peer_addr, &probe_task).await {
            println!("[PEER LINKED] {peer_addr} (probe {} ms)", res.duration_ms);
            let gpu = worker::empty_gpu_placeholder();
            net::register_peer(
                NodeManifest {
                    node_id: format!("peer-{peer_addr}"),
                    addr: peer_addr.clone(),
                    arch: "linked".to_string(),
                    cpu_cores: 0,
                    ram_free_mb: 0,
                    storage_free_mb: 0,
                    gpu: gpu.clone(),
                    gpus: vec![gpu],
                },
                &peers_list,
                &peer_count,
            );
        }
    }

    if !cfg.no_status {
        let status_manifest = local_manifest.clone();
        let status_peers = Arc::clone(&peer_count);
        tokio::spawn(async move {
            worker::start_status_line(status_manifest, status_peers).await;
        });
    }

    let udp_manifest = local_manifest.clone();
    let udp_peers = Arc::clone(&peer_count);
    let udp_list = Arc::clone(&peers_list);
    tokio::spawn(async move {
        net::start_udp_discovery(udp_manifest, udp_peers, udp_list).await;
    });

    let scan_manifest = local_manifest.clone();
    let scan_peers = Arc::clone(&peer_count);
    let scan_list = Arc::clone(&peers_list);
    tokio::spawn(async move {
        net::start_subnet_scanner(scan_manifest, scan_peers, scan_list).await;
    });

    let eth_manifest = local_manifest.clone();
    let eth_peers = Arc::clone(&peer_count);
    let eth_list = Arc::clone(&peers_list);
    tokio::spawn(async move {
        net::start_direct_ethernet_pairing(eth_manifest, eth_peers, eth_list).await;
    });

    let prune_peers = Arc::clone(&peer_count);
    let prune_list = Arc::clone(&peers_list);
    tokio::spawn(async move {
        net::start_heartbeat_pruner(prune_peers, prune_list).await;
    });

    let web_manifest = local_manifest.clone();
    let web_peers = Arc::clone(&peers_list);
    let web_pcount = Arc::clone(&peer_count);
    tokio::spawn(async move {
        web::start_web_server(web_port, web_manifest, web_peers, web_pcount).await;
    });

    let demo_manifest = local_manifest;
    let demo_peers = Arc::clone(&peers_list);
    tokio::spawn(async move {
        run_cluster_demo(&demo_manifest, demo_peers, job_end).await;
    });

    let _ = tokio::signal::ctrl_c().await;
    println!("\n[SHUTDOWN] Stopping CyanGrid node...");
}
