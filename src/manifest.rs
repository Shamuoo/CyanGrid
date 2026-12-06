use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuCaps {
    pub present: bool,
    pub name: String,
    pub backend: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveInfo {
    pub device: String,
    pub model: String,
    pub size_gb: u64,
    pub used_pct: u8,
    pub mount_path: String,
    pub role: String,   // "pool", "parity", "cache", "ignore"
    pub health: String, // "healthy", "warning", "failing", "unknown"
    pub temp_c: Option<i32>,
    pub power_on_hours: Option<u64>,
    #[serde(default)]
    pub reallocated_sectors: Option<u64>,
    #[serde(default)]
    pub aging: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeManifest {
    pub node_id: String,
    pub addr: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub ram_free_mb: u64,
    #[serde(default)]
    pub storage_free_mb: u64,
    pub gpu: GpuCaps,
    #[serde(default)]
    pub gpus: Vec<GpuCaps>,
    #[serde(default)]
    pub cpu_usage_pct: f32,
    #[serde(default)]
    pub ram_total_mb: u64,
    #[serde(default)]
    pub storage_total_mb: u64,
    #[serde(default)]
    pub uptime_secs: u64,
    #[serde(default)]
    pub link_type: String,
    #[serde(default)]
    pub rtt_ms: Option<u64>,
    #[serde(default)]
    pub eth_ifaces: Vec<String>,
    #[serde(default)]
    pub node_role: String,
    #[serde(default)]
    pub drives: Vec<DriveInfo>,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub draining: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TaskKind {
    SumSquaresRange {
        start: u64,
        end: u64,
    },
    GpuScaleAdd {
        count: u32,
        scale: u32,
        bias: u32,
        #[serde(default)]
        gpu_index: Option<usize>,
    },
    GetManifest,
    ShellCommand {
        cmd: String,
        #[serde(default)]
        work_dir: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeTask {
    pub task_id: String,
    pub kind: TaskKind,
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResult {
    pub task_id: String,
    pub node_id: String,
    pub value: u128,
    pub duration_ms: u64,
    #[serde(default)]
    pub manifest_json: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub job_id: String,
    pub kind: String,
    pub status: String, // "running", "completed", "failed"
    pub nodes_used: Vec<String>,
    pub failovers: u32,
    pub duration_ms: u64,
    pub summary: String,
}
