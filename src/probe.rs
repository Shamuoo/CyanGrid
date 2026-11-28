use crate::manifest::{GpuCaps, NodeManifest};
use std::net::UdpSocket;
use sysinfo::{Disks, System};
use uuid::Uuid;

pub const DEFAULT_TASK_PORT: u16 = 7421;

fn detect_local_ip() -> String {
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(local_addr) = socket.local_addr() {
                return local_addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

pub fn probe_gpus() -> Vec<GpuCaps> {
    let instance = wgpu::Instance::default();
    let adapters = instance.enumerate_adapters(wgpu::Backends::all());

    let mut gpus: Vec<GpuCaps> = adapters
        .into_iter()
        .map(|a| {
            let info = a.get_info();
            GpuCaps {
                present: true,
                name: info.name,
                backend: format!("{:?}", info.backend),
            }
        })
        .collect();

    if gpus.is_empty() {
        gpus.push(GpuCaps {
            present: false,
            name: "None".to_string(),
            backend: "CPU-Only".to_string(),
        });
    }
    gpus
}

fn storage_totals_mb() -> (u64, u64) {
    let disks = Disks::new_with_refreshed_list();
    let mut total_bytes: u64 = 0;
    let mut free_bytes: u64 = 0;
    for d in disks.iter().filter(|d| d.total_space() > 0) {
        total_bytes = total_bytes.saturating_add(d.total_space());
        free_bytes = free_bytes.saturating_add(d.available_space());
    }
    (total_bytes / 1024 / 1024, free_bytes / 1024 / 1024)
}

pub fn collect_manifest(port: u16) -> NodeManifest {
    let mut sys = System::new_all();
    sys.refresh_all();

    let cfg = crate::settings::load_settings();
    let ip = detect_local_ip();
    let gpus = probe_gpus();
    let primary_gpu = gpus[0].clone();
    let (storage_total_mb, storage_free_mb) = storage_totals_mb();

    let node_id = if !cfg.node_name.trim().is_empty() {
        cfg.node_name.trim().to_string()
    } else {
        format!("cg-{}", &Uuid::new_v4().to_string()[..8])
    };

    NodeManifest {
        node_id,
        addr: format!("{ip}:{port}"),
        arch: std::env::consts::ARCH.to_string(),
        cpu_cores: sys.cpus().len().max(1),
        ram_free_mb: sys.available_memory() / 1024 / 1024,
        storage_free_mb,
        gpu: primary_gpu,
        gpus,
        cpu_usage_pct: sys.global_cpu_usage(),
        ram_total_mb: sys.total_memory() / 1024 / 1024,
        storage_total_mb,
        uptime_secs: System::uptime(),
        link_type: "local".to_string(),
        rtt_ms: Some(0),
        eth_ifaces: crate::net::list_active_ethernet_interfaces()
            .into_iter()
            .map(|l| l.iface)
            .collect(),
        node_role: cfg.node_role,
    }
}

pub fn refresh_live_manifest(sys: &mut System, manifest: &mut NodeManifest) {
    sys.refresh_cpu_usage();
    sys.refresh_memory();

    let cfg = crate::settings::load_settings();
    if !cfg.node_name.trim().is_empty() {
        manifest.node_id = cfg.node_name.trim().to_string();
    }
    manifest.node_role = cfg.node_role;

    manifest.cpu_usage_pct = sys.global_cpu_usage();
    manifest.ram_total_mb = sys.total_memory() / 1024 / 1024;
    manifest.ram_free_mb = sys.available_memory() / 1024 / 1024;
    manifest.uptime_secs = System::uptime();

    let (storage_total_mb, storage_free_mb) = storage_totals_mb();
    manifest.storage_total_mb = storage_total_mb;
    manifest.storage_free_mb = storage_free_mb;

    manifest.eth_ifaces = crate::net::list_active_ethernet_interfaces()
        .into_iter()
        .map(|l| l.iface)
        .collect();
    manifest.link_type = "local".to_string();
}
