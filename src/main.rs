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

    println!("[RUST INSTALLER] Installing Rust toolchain via rustup...");
    let status = Command::new("sh")
        .arg("-c")
        .arg("curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y")
        .status();

    match status {
        Ok(s) if s.success() => println!("[RUST INSTALLER] Rust installed."),
        Ok(s) => eprintln!("[RUST INSTALLER] Exited with status: {s}"),
        Err(e) => eprintln!("[RUST INSTALLER] Failed: {e}"),
    }
}

#[tokio::main]
async fn main() {
    let cfg = parse_args();
    let app_settings = settings::load_settings();

    let total_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let rayon_threads = app_settings.allowed_cpu_threads(total_threads);
    if let Err(err) = rayon::ThreadPoolBuilder::new()
        .num_threads(rayon_threads)
        .build_global()
    {
        eprintln!("[RAYON WARN] {err}");
    } else {
        println!(
            "[RESOURCE CAP] Rayon pool set to {} thread(s) ({}% cap)",
            rayon_threads, app_settings.resource_cap_pct
        );
    }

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

    let (listener, bound_port) = match worker::bind_task_listener(start_port).await {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("[FATAL] {err}");
            return;
        }
    };

    let local_manifest = probe::collect_manifest(bound_port);
    worker::print_running_banner(&local_manifest);

    let local_manifest_shared = Arc::new(Mutex::new(local_manifest.clone()));
    {
        let telemetry_manifest = Arc::clone(&local_manifest_shared);
        tokio::spawn(async move {
            let mut sys = sysinfo::System::new_all();
            let mut ticker = time::interval(Duration::from_secs(3));
            loop {
                ticker.tick().await;
                if let Ok(mut guard) = telemetry_manifest.lock() {
                    probe::refresh_live_manifest(&mut sys, &mut guard);
                }
            }
        });
    }

    let server_manifest = Arc::clone(&local_manifest_shared);
    tokio::spawn(async move {
        if let Err(err) = worker::serve_task_listener(server_manifest, listener).await {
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
        if let Ok(manifest) = worker::fetch_peer_manifest(peer_addr, "tcp-manual").await {
            println!("[PEER LINKED] {} ({})", manifest.node_id, manifest.addr);
            net::register_peer(manifest, &peers_list, &peer_count);
        }
    }

    if !cfg.no_status {
        let status_manifest = Arc::clone(&local_manifest_shared);
        let status_peers = Arc::clone(&peer_count);
        tokio::spawn(async move {
            worker::start_status_line(status_manifest, status_peers).await;
        });
    }

    let udp_manifest = Arc::clone(&local_manifest_shared);
    let udp_peers = Arc::clone(&peer_count);
    let udp_list = Arc::clone(&peers_list);
    tokio::spawn(async move {
        net::start_udp_discovery(udp_manifest, udp_peers, udp_list).await;
    });

    let scan_manifest = Arc::clone(&local_manifest_shared);
    let scan_peers = Arc::clone(&peer_count);
    let scan_list = Arc::clone(&peers_list);
    tokio::spawn(async move {
        net::start_subnet_scanner(scan_manifest, scan_peers, scan_list).await;
    });

    let eth_manifest = Arc::clone(&local_manifest_shared);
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

    let web_manifest = Arc::clone(&local_manifest_shared);
    let web_peers = Arc::clone(&peers_list);
    let web_pcount = Arc::clone(&peer_count);
    tokio::spawn(async move {
        web::start_web_server(web_port, web_manifest, web_peers, web_pcount).await;
    });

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
