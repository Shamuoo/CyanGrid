use crate::manifest::{GpuCaps, NodeManifest};
use std::net::UdpSocket;
use sysinfo::System;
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

pub fn probe_gpu() -> GpuCaps {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }));

    match adapter {
        Ok(a) => {
            let info = a.get_info();
            GpuCaps {
                present: true,
                name: info.name,
                backend: format!("{:?}", info.backend),
            }
        }
        Err(_) => GpuCaps {
            present: false,
            name: "None".to_string(),
            backend: "CPU-Only".to_string(),
        },
    }
}

pub fn collect_manifest(port: u16) -> NodeManifest {
    let mut sys = System::new_all().expect("Failed to initialize sysinfo System");
    sys.refresh_all();
    let ip = detect_local_ip();

    NodeManifest {
        node_id: format!("quilt-{}", &Uuid::new_v4().to_string()[..8]),
        addr: format!("{ip}:{port}"),
        arch: std::env::consts::ARCH.to_string(),
        cpu_cores: sys.cpus().len(),
        ram_free_mb: sys.available_memory() / 1024 / 1024,
        gpu: probe_gpu(),
    }
}
