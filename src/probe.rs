use crate::manifest::{GpuCaps, NodeManifest};
use std::collections::HashSet;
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
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));

    let mut seen = HashSet::new();
    let mut found = Vec::new();

    for adapter in adapters {
        let info = adapter.get_info();
        let key = format!("{}::{:?}", info.name, info.backend);
        if seen.insert(key) {
            let idx = found.len();
            found.push(GpuCaps {
                index: idx,
                present: true,
                name: info.name,
                backend: format!("{:?}", info.backend),
                device_type: format!("{:?}", info.device_type),
            });
        }
    }

    // Prefer discrete GPUs ahead of integrated/virtual GPUs for compute priority
    found.sort_by_key(|g| {
        if g.device_type.contains("DiscreteGpu") {
            0_u8
        } else if g.device_type.contains("IntegratedGpu") {
            1_u8
        } else {
            2_u8
        }
    });

    for (idx, gpu) in found.iter_mut().enumerate() {
        gpu.index = idx;
    }

    if found.is_empty() {
        vec![GpuCaps {
            index: 0,
            present: false,
            name: "None".to_string(),
            backend: "CPU-Only".to_string(),
            device_type: "Cpu".to_string(),
        }]
    } else {
        found
    }
}

pub fn probe_gpu() -> GpuCaps {
    probe_gpus().into_iter().next().unwrap_or(GpuCaps {
        index: 0,
        present: false,
        name: "None".to_string(),
        backend: "CPU-Only".to_string(),
        device_type: "Cpu".to_string(),
    })
}

fn probe_free_storage_mb() -> u64 {
    let disks = Disks::new_with_refreshed_list()
        .or_else(|_| Disks::new())
        .unwrap_or_default();
    let bytes: u64 = disks
        .iter()
        .filter(|d| d.total_space() > 0)
        .map(|d| d.available_space())
        .sum();
    bytes / 1024 / 1024
}

pub fn collect_manifest(port: u16) -> NodeManifest {
    let mut sys = System::new_all()
        .unwrap_or_else(|_| System::new().expect("Failed to initialize sysinfo System"));
    sys.refresh_all();
    let ip = detect_local_ip();
    let gpus = probe_gpus();
    let primary_gpu = gpus.first().cloned().unwrap_or(GpuCaps {
        index: 0,
        present: false,
        name: "None".to_string(),
        backend: "CPU-Only".to_string(),
        device_type: "Cpu".to_string(),
    });

    NodeManifest {
        node_id: format!("cyan-{}", &Uuid::new_v4().to_string()[..8]),
        addr: format!("{ip}:{port}"),
        arch: std::env::consts::ARCH.to_string(),
        cpu_cores: sys.cpus().len(),
        ram_free_mb: sys.available_memory() / 1024 / 1024,
        storage_free_mb: probe_free_storage_mb(),
        gpu: primary_gpu,
        gpus,
    }
}
