use crate::manifest::{GpuCaps, NodeManifest};
use sysinfo::System;
use uuid::Uuid;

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

pub fn collect_manifest() -> NodeManifest {
    let mut sys = System::new_all();
    sys.refresh_all();

    NodeManifest {
        node_id: format!("quilt-{}", &Uuid::new_v4().to_string()[..8]),
        arch: std::env::consts::ARCH.to_string(),
        cpu_cores: sys.cpus().len(),
        ram_free_mb: sys.available_memory() / 1024 / 1024,
        gpu: probe_gpu(),
    }
}
