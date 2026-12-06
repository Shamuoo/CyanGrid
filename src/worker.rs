use crate::manifest::{ComputeTask, JobRecord, NodeManifest, TaskKind, TaskResult};
use crate::settings::load_settings;
use rayon::prelude::*;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;
use wgpu::util::DeviceExt;

pub fn print_running_banner(manifest: &NodeManifest) {
    println!("========================================================");
    println!("  CYANGRID NODE: RUNNING ({})", manifest.node_role.to_uppercase());
    println!("  Designed by Cyan Tech");
    println!("========================================================");
    println!(
        "Node ID  : {}\nTask Addr: {}\nArch     : {}\nCPU Cores: {}\nFree RAM : {} MB / {} MB\nDrives   : {}\nGPU      : {} ({})\n",
        manifest.node_id,
        manifest.addr,
        manifest.arch,
        manifest.cpu_cores,
        manifest.ram_free_mb,
        manifest.ram_total_mb,
        manifest.drives.len(),
        manifest.gpu.name,
        manifest.gpu.backend
    );
}

fn run_gpu_scale_add(
    count: u32,
    scale: u32,
    bias: u32,
    gpu_index: Option<usize>,
) -> Result<u128, String> {
    let instance = wgpu::Instance::default();
    let adapters: Vec<wgpu::Adapter> = instance.enumerate_adapters(wgpu::Backends::all());
    let adapter = match gpu_index {
        Some(idx) => adapters.into_iter().nth(idx),
        None => adapters.into_iter().next(),
    }
    .ok_or_else(|| "No compatible GPU adapter found".to_string())?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("cyangrid-gpu"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| format!("Failed to open GPU device: {e}"))?;

    let shader_src = r#"
        struct Params { count: u32, scale: u32, bias: u32, _pad: u32 };
        @group(0) @binding(0) var<uniform> params: Params;
        @group(0) @binding(1) var<storage, read_write> out_buf: array<u32>;
        @compute @workgroup_size(64)
        fn main(@builtin(global_invocation_id) id: vec3<u32>) {
            let i = id.x;
            if (i < params.count) {
                out_buf[i] = i * params.scale + params.bias;
            }
        }
    "#;

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scale-add"),
        source: wgpu::ShaderSource::Wgsl(shader_src.into()),
    });

    let uniform_data = [count, scale, bias, 0u32];
    let params_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("params"),
        contents: bytemuck::cast_slice(&uniform_data),
        usage: wgpu::BufferUsages::UNIFORM,
    });

    let byte_size = (count as u64) * 4;
    let storage_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("out"),
        size: byte_size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let staging_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging"),
        size: byte_size,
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
        label: Some("bg"),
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

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(count.div_ceil(64), 1, 1);
    }
    encoder.copy_buffer_to_buffer(&storage_buf, 0, &staging_buf, 0, byte_size);
    queue.submit(Some(encoder.finish()));

    let slice = staging_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = device.poll(wgpu::PollType::Wait);
    rx.recv()
        .map_err(|e| format!("GPU map recv error: {e}"))?
        .map_err(|e| format!("GPU map error: {e:?}"))?;

    let mapped = slice.get_mapped_range();
    let values: &[u32] = bytemuck::cast_slice(&mapped);
    let sum: u128 = values.iter().map(|&v| v as u128).sum();
    drop(mapped);
    staging_buf.unmap();
    Ok(sum)
}

pub fn execute_task_local(task: ComputeTask, local: &Arc<Mutex<NodeManifest>>) -> TaskResult {
    let started = Instant::now();
    let manifest_snapshot = local.lock().unwrap().clone();
    let node_id = manifest_snapshot.node_id.clone();

    match task.kind {
        TaskKind::GetManifest => {
            let json = serde_json::to_string(&manifest_snapshot).ok();
            TaskResult {
                task_id: task.task_id,
                node_id,
                value: 0,
                duration_ms: started.elapsed().as_millis() as u64,
                manifest_json: json,
                output: None,
            }
        }
        TaskKind::SumSquaresRange { start, end } => {
            let settings = load_settings();
            let allowed = settings.allowed_cpu_threads(manifest_snapshot.cpu_cores);
            let sum: u128 = rayon::ThreadPoolBuilder::new()
                .num_threads(allowed)
                .build()
                .map(|pool| {
                    pool.install(|| {
                        (start..end)
                            .into_par_iter()
                            .map(|i| (i as u128) * (i as u128))
                            .sum()
                    })
                })
                .unwrap_or_else(|_| {
                    (start..end)
                        .into_par_iter()
                        .map(|i| (i as u128) * (i as u128))
                        .sum()
                });

            TaskResult {
                task_id: task.task_id,
                node_id,
                value: sum,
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
        } => match run_gpu_scale_add(count, scale, bias, gpu_index) {
            Ok(val) => TaskResult {
                task_id: task.task_id,
                node_id,
                value: val,
                duration_ms: started.elapsed().as_millis() as u64,
                manifest_json: None,
                output: None,
            },
            Err(err) => TaskResult {
                task_id: task.task_id,
                node_id,
                value: 0,
                duration_ms: started.elapsed().as_millis() as u64,
                manifest_json: None,
                output: Some(err),
            },
        },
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
                        node_id,
                        value: code,
                        duration_ms: started.elapsed().as_millis() as u64,
                        manifest_json: None,
                        output: Some(combined),
                    }
                }
                Err(e) => TaskResult {
                    task_id: task.task_id,
                    node_id,
                    value: 1,
                    duration_ms: started.elapsed().as_millis() as u64,
                    manifest_json: None,
                    output: Some(format!("Failed to spawn command: {e}")),
                },
            }
        }
    }
}

pub async fn serve_task_listener(listener: TcpListener, local: Arc<Mutex<NodeManifest>>) {
    loop {
        if let Ok((stream, _)) = listener.accept().await {
            let local_ref = Arc::clone(&local);
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut buf_reader = BufReader::new(reader);
                let mut line = String::new();
                if buf_reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }

                let task: ComputeTask = match serde_json::from_str(line.trim()) {
                    Ok(t) => t,
                    Err(_) => return,
                };

                let expected_token = load_settings().cluster_token;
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
                    if let Ok(out) = serde_json::to_string(&rejected) {
                        let _ = writer.write_all(format!("{out}\n").as_bytes()).await;
                    }
                    return;
                }

                let result =
                    tokio::task::spawn_blocking(move || execute_task_local(task, &local_ref))
                        .await
                        .unwrap_or_else(|e| TaskResult {
                            task_id: "err".to_string(),
                            node_id: "local".to_string(),
                            value: 1,
                            duration_ms: 0,
                            manifest_json: None,
                            output: Some(format!("Worker join error: {e}")),
                        });

                if let Ok(out) = serde_json::to_string(&result) {
                    let _ = writer.write_all(format!("{out}\n").as_bytes()).await;
                }
            });
        }
    }
}

pub async fn send_task_to_peer(addr: &str, task: &ComputeTask) -> Result<TaskResult, String> {
    let mut outgoing = task.clone();
    if outgoing.token.is_none() {
        let tok = load_settings().cluster_token;
        if !tok.is_empty() {
            outgoing.token = Some(tok);
        }
    }
    let payload = serde_json::to_string(&outgoing)
        .map_err(|e| format!("Failed to serialize task: {e}"))?;

    let stream = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        TcpStream::connect(addr),
    )
    .await
    .map_err(|_| format!("Timed out connecting to {addr}"))?
    .map_err(|e| format!("Failed to connect to {addr}: {e}"))?;

    let (reader, mut writer) = stream.into_split();
    writer
        .write_all(format!("{payload}\n").as_bytes())
        .await
        .map_err(|e| format!("Write error: {e}"))?;

    let mut buf_reader = BufReader::new(reader);
    let mut resp = String::new();
    buf_reader
        .read_line(&mut resp)
        .await
        .map_err(|e| format!("Read error: {e}"))?;

    serde_json::from_str(resp.trim()).map_err(|e| format!("Invalid response JSON: {e}"))
}

pub async fn fetch_peer_manifest(addr: &str, link_type: &str) -> Result<NodeManifest, String> {
    let started = Instant::now();
    let task = ComputeTask {
        task_id: format!("probe-{}", &Uuid::new_v4().to_string()[..8]),
        kind: TaskKind::GetManifest,
        token: None,
    };
    let res = send_task_to_peer(addr, &task).await?;
    let raw = res
        .manifest_json
        .ok_or_else(|| "Peer returned no manifest_json".to_string())?;
    let mut manifest: NodeManifest =
        serde_json::from_str(&raw).map_err(|e| format!("Bad manifest JSON: {e}"))?;
    manifest.addr = addr.to_string();
    manifest.link_type = link_type.to_string();
    manifest.rtt_ms = Some(started.elapsed().as_millis() as u64);
    Ok(manifest)
}

pub fn pick_least_busy_node(local: &NodeManifest, peers: &[NodeManifest]) -> NodeManifest {
    let mut candidates: Vec<&NodeManifest> = peers
        .iter()
        .filter(|p| !p.draining && p.node_role == "node")
        .collect();
    if !local.draining && local.node_role == "node" {
        candidates.push(local);
    }
    if candidates.is_empty() {
        candidates.extend(
            peers
                .iter()
                .filter(|p| !p.draining && p.node_role != "storage"),
        );
        if !local.draining && local.node_role != "storage" {
            candidates.push(local);
        }
    }
    candidates
        .into_iter()
        .min_by(|a, b| a.cpu_usage_pct.total_cmp(&b.cpu_usage_pct))
        .cloned()
        .unwrap_or_else(|| local.clone())
}

fn node_compute_weight(m: &NodeManifest) -> u64 {
    if m.draining || m.node_role == "storage" {
        return 0;
    }
    let arch_mult: u64 = match m.arch.as_str() {
        "x86_64" => 10,
        "aarch64" => 7,
        "x86" => 2,
        _ => 4,
    };
    let role_mult: u64 = if m.node_role == "terminal" { 6 } else { 10 };
    let idle_pct = (100.0 - m.cpu_usage_pct.clamp(0.0, 95.0)) as u64;
    ((m.cpu_cores as u64).max(1) * arch_mult * role_mult * idle_pct.max(10)) / 100
}

/// Splits a CPU range proportionally across eligible nodes and retries failed chunks automatically.
pub async fn dispatch_weighted_cpu_job(
    end: u64,
    local: Arc<Mutex<NodeManifest>>,
    peers: Vec<NodeManifest>,
) -> JobRecord {
    let started = Instant::now();
    let job_id = format!("job-{}", &Uuid::new_v4().to_string()[..8]);
    let local_m = local.lock().unwrap().clone();

    let mut workers: Vec<(NodeManifest, u64)> = Vec::new();
    let lw = node_compute_weight(&local_m);
    if lw > 0 {
        workers.push((local_m.clone(), lw));
    }
    for p in peers {
        let pw = node_compute_weight(&p);
        if pw > 0 {
            workers.push((p, pw));
        }
    }
    if workers.is_empty() {
        workers.push((local_m.clone(), 1));
    }

    let total_weight: u64 = workers.iter().map(|(_, w)| *w).sum::<u64>().max(1);
    let mut cursor: u64 = 0;
    let mut handles = Vec::new();
    let mut assigned_labels = Vec::new();

    for (idx, (node, weight)) in workers.iter().enumerate() {
        let chunk_end = if idx + 1 == workers.len() {
            end
        } else {
            let share = ((end as u128 * *weight as u128) / total_weight as u128) as u64;
            (cursor + share).min(end)
        };
        if cursor >= chunk_end {
            continue;
        }
        let range = (cursor, chunk_end);
        cursor = chunk_end;

        let pct = (((range.1 - range.0) as f64 / end.max(1) as f64) * 100.0).round() as u64;
        assigned_labels.push(format!("{} ({}%)", node.node_id, pct));

        let node_clone = node.clone();
        let local_addr = local_m.addr.clone();
        let local_ref = Arc::clone(&local);
        let tid = format!("{job_id}-c{idx}");

        handles.push(tokio::spawn(async move {
            let task = ComputeTask {
                task_id: tid,
                kind: TaskKind::SumSquaresRange {
                    start: range.0,
                    end: range.1,
                },
                token: None,
            };
            if node_clone.addr == local_addr {
                let r = tokio::task::spawn_blocking(move || execute_task_local(task, &local_ref))
                    .await
                    .unwrap();
                Ok((r.value, range))
            } else {
                match send_task_to_peer(&node_clone.addr, &task).await {
                    Ok(r) => Ok((r.value, range)),
                    Err(_) => Err(range),
                }
            }
        }));
    }

    let mut total_sum: u128 = 0;
    let mut failovers: u32 = 0;

    for h in handles {
        match h.await {
            Ok(Ok((val, _))) => total_sum = total_sum.wrapping_add(val),
            Ok(Err(failed_range)) => {
                failovers += 1;
                let retry_task = ComputeTask {
                    task_id: format!("{job_id}-failover-{failovers}"),
                    kind: TaskKind::SumSquaresRange {
                        start: failed_range.0,
                        end: failed_range.1,
                    },
                    token: None,
                };
                let local_ref = Arc::clone(&local);
                if let Ok(r) =
                    tokio::task::spawn_blocking(move || execute_task_local(retry_task, &local_ref))
                        .await
                {
                    total_sum = total_sum.wrapping_add(r.value);
                }
            }
            Err(_) => failovers += 1,
        }
    }

    JobRecord {
        job_id,
        kind: format!("Weighted CPU (0..{end})"),
        status: "completed".to_string(),
        nodes_used: assigned_labels,
        failovers,
        duration_ms: started.elapsed().as_millis() as u64,
        summary: format!("sum={total_sum} (failovers={failovers})"),
    }
}
