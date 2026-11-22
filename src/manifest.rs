use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GpuCaps {
    pub present: bool,
    pub name: String,
    pub backend: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct NodeManifest {
    pub node_id: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub ram_free_mb: u64,
    pub gpu: GpuCaps,
}
