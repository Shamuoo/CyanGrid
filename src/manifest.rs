use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GpuCaps {
    pub index: usize,
    pub present: bool,
    pub name: String,
    pub backend: String,
    pub device_type: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct NodeManifest {
    pub node_id: String,
    pub addr: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub ram_free_mb: u64,
    pub storage_free_mb: u64,
    pub gpu: GpuCaps,
    pub gpus: Vec<GpuCaps>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum TaskKind {
    /// Sums `i * i` for `i` in `start..end` across local CPU cores
    SumSquaresRange { start: u64, end: u64 },
    /// Runs a `wgpu` compute shader over `count` elements: `out[i] = i * scale + bias`.
    /// When `gpu_index` is `None`, dispatches across all detected GPUs on the node and sums totals.
    GpuScaleAdd {
        count: u32,
        scale: u32,
        bias: u32,
        gpu_index: Option<usize>,
    },
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ComputeTask {
    pub task_id: String,
    pub kind: TaskKind,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TaskResult {
    pub task_id: String,
    pub worker_id: String,
    pub value: u128,
    pub duration_ms: u128,
}
