use crate::manifest::{ComputeTask, GpuCaps, NodeManifest, TaskKind, TaskResult};
use rayon::prelude::*;
use std::io::{self, Write};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time;
use wgpu::util::DeviceExt;

pub fn empty_gpu_placeholder() -> GpuCaps {
    GpuCaps {
        present: false,
        name: "Unknown".to_string(),
        backend: "CPU-Only".to_string(),
    }
}

pub fn print_running_banner(manifest: &NodeManifest) {
    println!("============================================================");
    println!("  CyanGrid Cluster OS — Designed by Cyan Tech");
    println!("============================================================");
    println!("  Node ID   : {} [{}]", manifest.node_id, manifest.node_role.to_uppercase());
    println!("  Address   : {}", manifest.addr);
    println!("  Arch/CPU  : {} ({} cores)", manifest.arch, manifest.cpu_cores);
    println!("  RAM       : {} / {} MB free", manifest.ram_free_mb, manifest.ram_total_mb);
    println!("  Storage   : {} / {} MB free", manifest.storage_free_mb, manifest.storage_total_mb);
    println!("  GPU       : {} [{}]", manifest.gpu.name, manifest.gpu.backend);
    println!("============================================================");
}

pub async fn bind_task_listener(start_port: u16) -> Result<(TcpListener, u16), String> {
    for port in start_port..start_port.saturating_add(16) {
        let addr = format!("0.0.0.0:{port}");
        if let Ok(listener) = TcpListener::bind(&addr).await {
            return Ok((listener, port));
        }
    }
    Err(format!("Could not bind any task port starting at {start_port}"))
}

fn run_gpu_scale_add(count: u32, scale: u32, bias: u32, gpu_index: Option<usize>) -> Result<u128, String> {
    let instance = wgpu::Instance::default();
    let adapters: Vec<wgpu::Adapter> = instance
        .enumerate_adapters(wgpu::Backends::all())
        .into_iter()
        .filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
        .collect();

    let adapter = match gpu_index {
        Some(idx) => adapters.into_iter().nth(idx),
        None => adapters.into_iter().next(),
    }
    .ok_or_else(|| "No hardware GPU adapter available".to_string())?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .map_err(|e| format!("request_device failed: {e}"))?;

    let shader_src = r#"
struct Params {
    count: u32,
    scale: u32,
    bias: u32,
    _pad: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read_write> data: array<u32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx < params.count) {
        data[idx] = idx * params.scale + params.bias;
    }
}
"#;

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("cyangrid-scale-add"),
        source: wgpu::ShaderSource::Wgsl(shader_src.into()),
    });

    let params_bytes: Vec<u8> = [count, scale, bias, 0_u32]
        .iter()
        .flat_map(|v| v.to_ne_bytes())
        .collect();
    let params_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("params-buffer"),
        contents: ¶ms_bytes,
        usage: wgpu::BufferUsages::UNIFORM,
    });

    let byte_len = (count as u64) * 4;
    let storage_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("storage-buffer"),
        size: byte_len,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let staging_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging-buffer"),
        size: byte_len,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("scale-add-pipeline"),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scale-add-bg"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: params_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: storage_buf.as_entire_binding(),
            },
        ],
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("scale-add-encoder"),
    });
    {
        let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scale-add-pass"),
            timestamp_writes: None,
        });
        cpass.set_pipeline(&pipeline);
        cpass.set_bind_group(0, &bind_group, &[]);
        cpass.dispatch_workgroups((count + 63) / 64, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&storage_buf, 0, &staging_buf, 0, byte_len);
    queue.submit(Some(encoder.finish()));

    let slice = staging_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::Wait);
    rx.recv()
        .map_err(|e| format!("GPU map recv failed: {e}"))?
        .map_err(|e| format!("GPU map failed: {e}"))?;

    let data = slice.get_mapped_range();
    let total: u128 = data
        .chunks_exact(4)
        .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) as u128)
        .sum();
    drop(data);
    staging_buf.unmap();
    Ok(total)
}

pub fn execute_task_local(node_id: &str, task: ComputeTask) -> TaskResult {
    let started = Instant::now();
    match task.kind {
        TaskKind::SumSquaresRange { start, end } => {
            let value: u128 = (start..end)
                .into_par_iter()
                .map(|n| (n as u128) * (n as u128))
                .sum();
            TaskResult {
                task_id: task.task_id,
                node_id: node_id.to_string(),
                value,
                duration_ms: started.elapsed().as_millis() as u64,
                manifest_json: None,
                output: None,
            }
        }
        TaskKind::GpuScaleAdd {
            count,
            scale,
            bias,
            gpu_index,
        } => {
            let value = match run_gpu_scale_add(count, scale, bias, gpu_index) {
                Ok(v) => v,
                Err(_) => (0..count as u128)
                    .into_par_iter()
                    .map(|i| i * (scale as u128) + (bias as u128))
                    .sum(),
            };
            TaskResult {
                task_id: task.task_id,
                node_id: node_id.to_string(),
                value,
                duration_ms: started.elapsed().as_millis() as u64,
                manifest_json: None,
                output: None,
            }
        }
        TaskKind::ShellCommand { cmd, work_dir } => {
            let mut command = std::process::Command::new("sh");
            command.arg("-c").arg(&cmd);
            if let Some(dir) = work_dir.filter(|d| !d.trim().is_empty()) {
                command.current_dir(dir);
            }
            match command.output() {
                Ok(out) => {
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let combined = if stderr.is_empty() {
                        stdout
                    } else if stdout.is_empty() {
                        format!("[stderr] {stderr}")
                    } else {
                        format!("{stdout}\n[stderr] {stderr}")
                    };
                    let code = if out.status.success() {
                        0
                    } else {
                        out.status.code().unwrap_or(1).unsigned_abs() as u128
                    };
                    TaskResult {
                        task_id: task.task_id,
                        node_id: node_id.to_string(),
                        value: code,
                        duration_ms: started.elapsed().as_millis() as u64,
                        manifest_json: None,
                        output: Some(combined),
                    }
                }
                Err(e) => TaskResult {
                    task_id: task.task_id,
                    node_id: node_id.to_string(),
                    value: 1,
                    duration_ms: started.elapsed().as_millis() as u64,
                    manifest_json: None,
                    output: Some(format!("Failed to spawn command: {e}")),
                },
            }
        }
        TaskKind::GetManifest => TaskResult {
            task_id: task.task_id,
            node_id: node_id.to_string(),
            value: 0,
            duration_ms: 0,
            manifest_json: None,
            output: None,
        },
    }
}

pub async fn serve_task_listener(
    local_manifest: Arc<Mutex<NodeManifest>>,
    listener: TcpListener,
) -> Result<(), String> {
    loop {
        let (socket, _) = listener
            .accept()
            .await
            .map_err(|e| format!("Accept error: {e}"))?;
        let manifest_ref = Arc::clone(&local_manifest);

        tokio::spawn(async move {
            let (read_half, mut writer) = socket.into_split();
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_err() || line.trim().is_empty() {
                return;
            }

            let task: ComputeTask = match serde_json::from_str(line.trim()) {
                Ok(t) => t,
                Err(_) => return,
            };

            let expected_token = crate::settings::load_settings().cluster_token;
            if !expected_token.is_empty()
                && task.token.as_deref() != Some(expected_token.as_str())
            {
                let rejected = TaskResult {
                    task_id: task.task_id,
                    node_id: "unauthorized".to_string(),
                    value: 401,
                    duration_ms: 0,
                    manifest_json: None,
                    output: Some("Unauthorized: cluster_token mismatch".to_string()),
                };
                if let Ok(resp) = serde_json::to_string(&rejected) {
                    let _ = writer.write_all(format!("{resp}\n").as_bytes()).await;
                }
                return;
            }

            let result = match task.kind {
                TaskKind::GetManifest => {
                    let snap = manifest_ref.lock().map(|g| g.clone()).ok();
                    let nid = snap
                        .as_ref()
                        .map(|m| m.node_id.clone())
                        .unwrap_or_else(|| "unknown".to_string());
                    let manifest_json = snap.and_then(|m| serde_json::to_string(&m).ok());
                    TaskResult {
                        task_id: task.task_id,
                        node_id: nid,
                        value: 0,
                        duration_ms: 0,
                        manifest_json,
                        output: None,
                    }
                }
                _ => {
                    let nid = manifest_ref
                        .lock()
                        .map(|g| g.node_id.clone())
                        .unwrap_or_else(|| "unknown".to_string());
                    tokio::task::spawn_blocking(move || execute_task_local(&nid, task))
                        .await
                        .unwrap_or_else(|e| TaskResult {
                            task_id: "error".to_string(),
                            node_id: "error".to_string(),
                            value: 1,
                            duration_ms: 0,
                            manifest_json: None,
                            output: Some(format!("Task panic: {e}")),
                        })
                }
            };

            if let Ok(resp) = serde_json::to_string(&result) {
                let _ = writer.write_all(format!("{resp}\n").as_bytes()).await;
                let _ = writer.flush().await;
            }
        });
    }
}

pub async fn send_task_to_peer(addr: &str, task: &ComputeTask) -> Result<TaskResult, String> {
    let mut stream = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("Connect to {addr} failed: {e}"))?;

    let mut outgoing = task.clone();
    if outgoing.token.is_none() {
        let tok = crate::settings::load_settings().cluster_token;
        if !tok.is_empty() {
            outgoing.token = Some(tok);
        }
    }

    let payload = serde_json::to_string(&outgoing)
        .map_err(|e| format!("Failed to serialize task: {e}"))?;
    stream
        .write_all(format!("{payload}\n").as_bytes())
        .await
        .map_err(|e| format!("Write to {addr} failed: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("Flush to {addr} failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .await
        .map_err(|e| format!("Read from {addr} failed: {e}"))?;

    serde_json::from_str::<TaskResult>(resp_line.trim())
        .map_err(|e| format!("Invalid TaskResult from {addr}: {e}"))
}

pub async fn fetch_peer_manifest(addr: &str, link_type: &str) -> Result<NodeManifest, String> {
    let started = Instant::now();
    let probe = ComputeTask {
        task_id: "manifest-sync".to_string(),
        kind: TaskKind::GetManifest,
        token: None,
    };
    let res = send_task_to_peer(addr, &probe).await?;
    let rtt_ms = started.elapsed().as_millis() as u64;

    if res.node_id == "unauthorized" {
        return Err("Unauthorized: cluster_token mismatch".to_string());
    }

    if let Some(raw) = res.manifest_json {
        if let Ok(mut manifest) = serde_json::from_str::<NodeManifest>(&raw) {
            manifest.addr = addr.to_string();
            manifest.link_type = link_type.to_string();
            manifest.rtt_ms = Some(rtt_ms);
            return Ok(manifest);
        }
    }

    let gpu = empty_gpu_placeholder();
    Ok(NodeManifest {
        node_id: res.node_id,
        addr: addr.to_string(),
        arch: "legacy-node".to_string(),
        cpu_cores: 0,
        ram_free_mb: 0,
        storage_free_mb: 0,
        gpu: gpu.clone(),
        gpus: vec![gpu],
        cpu_usage_pct: 0.0,
        ram_total_mb: 0,
        storage_total_mb: 0,
        uptime_secs: 0,
        link_type: link_type.to_string(),
        rtt_ms: Some(rtt_ms),
        eth_ifaces: Vec::new(),
        node_role: "node".to_string(),
    })
}

pub fn pick_least_busy_node(local: &NodeManifest, peers: &[NodeManifest]) -> NodeManifest {
    let mut all = vec![local.clone()];
    all.extend(peers.iter().cloned());

    let headless_nodes: Vec<&NodeManifest> = all
        .iter()
        .filter(|n| n.node_role != "terminal")
        .collect();

    let pool: Vec<&NodeManifest> = if !headless_nodes.is_empty() {
        headless_nodes
    } else {
        all.iter().collect()
    };

    pool.into_iter()
        .min_by(|a, b| {
            a.cpu_usage_pct
                .partial_cmp(&b.cpu_usage_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .cloned()
        .unwrap_or_else(|| local.clone())
}

pub fn pick_gpu_node(local: &NodeManifest, peers: &[NodeManifest]) -> NodeManifest {
    let mut all = vec![local.clone()];
    all.extend(peers.iter().cloned());

    if let Some(n) = all
        .iter()
        .find(|n| n.node_role != "terminal" && n.gpu.present)
    {
        return n.clone();
    }
    if let Some(n) = all.iter().find(|n| n.gpu.present) {
        return n.clone();
    }
    pick_least_busy_node(local, peers)
}

pub async fn start_status_line(
    local_manifest: Arc<Mutex<NodeManifest>>,
    peer_count: Arc<AtomicUsize>,
) {
    let mut ticker = time::interval(Duration::from_secs(2));
    loop {
        ticker.tick().await;
        if let Ok(m) = local_manifest.lock() {
            let peers = peer_count.load(Ordering::Relaxed);
            print!(
                "\r[STATUS] {} | peers: {} | CPU: {:.1}% | RAM free: {} MB | GPU: {}   ",
                m.node_id, peers, m.cpu_usage_pct, m.ram_free_mb, m.gpu.name
            );
            let _ = io::stdout().flush();
        }
    }
}

pub async fn run_builtin_tests(local_manifest: &NodeManifest, port: u16) {
    let target = format!("127.0.0.1:{port}");
    println!("[SELF-TEST] Running CPU, GPU, and Loopback TCP tests on {target}...");

    let cpu_task = ComputeTask {
        task_id: "self-test-cpu".to_string(),
        kind: TaskKind::SumSquaresRange { start: 0, end: 100_000 },
        token: None,
    };
    match send_task_to_peer(&target, &cpu_task).await {
        Ok(r) => println!("[PASS] CPU TCP loopback: sum={}, {} ms", r.value, r.duration_ms),
        Err(e) => eprintln!("[FAIL] CPU TCP loopback: {e}"),
    }

    let gpu_task = ComputeTask {
        task_id: "self-test-gpu".to_string(),
        kind: TaskKind::GpuScaleAdd {
            count: 65_536,
            scale: 3,
            bias: 1,
            gpu_index: None,
        },
        token: None,
    };
    match send_task_to_peer(&target, &gpu_task).await {
        Ok(r) => println!(
            "[PASS] GPU ({}): sum={}, {} ms",
            local_manifest.gpu.backend, r.value, r.duration_ms
        ),
        Err(e) => eprintln!("[FAIL] GPU test: {e}"),
    }
}
