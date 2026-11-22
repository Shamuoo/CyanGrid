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
    pub addr: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub ram_free_mb: u64,
    pub gpu: GpuCaps,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum TaskKind {
    /// Sums `i * i` for `i` in `start..end` across local CPU cores
    SumSquaresRange { start: u64, end: u64 },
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
    pub addr: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub ram_free_mb: u64,
    pub gpu: GpuCaps,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum TaskKind {
    /// Sums `i * i` for `i` in `start..end` across local CPU cores
    SumSquaresRange { start: u64, end: u64 },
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
    pub gpu: GpuCaps,
}
