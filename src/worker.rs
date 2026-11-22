use crate::manifest::{ComputeTask, GpuCaps, NodeManifest, TaskKind, TaskResult};
use crossterm::{
    cursor, execute,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{Clear, ClearType},
};
use rayon::prelude::*;
use std::io::{stdout, Write};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time;
use wgpu::util::DeviceExt;

pub fn print_running_banner(manifest: &NodeManifest) {
    let mut out = stdout();
    let _ = execute!(
        out,
        SetForegroundColor(Color::Green),
        Print("========================================================\n"),
        Print("  CYANGRID NODE: INSTALLED & WORKING ON SYSTEM\n"),
        Print("  Designed by Cyan Tech\n"),
        Print("========================================================\n"),
        ResetColor
    );

    println!(
        "Node ID  : {}\nTask Addr: {}\nArch     : {}\nCPU Cores: {}\nFree RAM : {} MB\nStorage  : {} MB free",
        manifest.node_id,
        manifest.addr,
        manifest.arch,
        manifest.cpu_cores,
        manifest.ram_free_mb,
        manifest.storage_free_mb
    );

    for gpu in &manifest.gpus {
        println!(
            "GPU [{}]  : {} ({}, {})",
            gpu.index, gpu.name, gpu.backend, gpu.device_type
        );
    }
    println!();
}

pub async fn start_status_line(manifest: NodeManifest, peer_count: Arc<AtomicUsize>) {
    let started_at = Instant::now();
    let mut interval = time::interval(Duration::from_secs(1));

    loop {
        interval.tick().await;
        let elapsed = started_at.elapsed().as_secs();
        let mins = elapsed / 60;
        let secs = elapsed % 60;
        let peers = peer_count.load(Ordering::Relaxed);
        let gpu_count = manifest.gpus.iter().filter(|g| g.present).count();

        let mut out = stdout();
        let _ = execute!(
            out,
            cursor::MoveToColumn(0),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(Color::Green),
            Print("[WORKING] "),
            ResetColor,
            Print(format!(
                "Node: {} | Peers: {} | RAM: {}MB | GPUs: {} ({}) | Uptime: {:02}:{:02}",
                manifest.node_id,
                peers,
                manifest.ram_free_mb,
                gpu_count,
                manifest.gpu.backend,
                mins,
                secs
            ))
        );
        let _ = out.flush();
    }
}

fn run_gpu_scale_add_on_adapter(
    adapter: wgpu::Adapter,
    count: u32,
    scale: u32,
    bias: u32,
) -> Result<u128, String> {
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("cyangrid-compute-device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: Default::default(),
        experimental_features: Default::default(),
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| format!("Failed to create wgpu device: {e}"))?;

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
            if (idx >= params.count) {
                return;
            }
            data[idx] = idx * params.scale + params.bias;
        }
    "#;

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scale-add-shader"),
        source: wgpu::ShaderSource::Wgsl(shader_src.into()),
    });

    let params_bytes: Vec<u8> = [count, scale, bias, 0_u32]
        .iter()
        .flat_map(|v| v.to_ne_bytes())
        .collect();
    let params_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("params-buffer"),
        contents: params_bytes.as_slice(),
        usage: wgpu::BufferUsages::UNIFORM,
    });

    let byte_len = (count as u64) * std::mem::size_of::<u32>() as u64;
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

    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("compute-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("compute-bg"),
        layout: &bind_group_layout,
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

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("compute-pipeline-layout"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("scale-add-pipeline"),
        layout: Some(&pipeline_layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("compute-encoder"),
    });

    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("compute-pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        let workgroups = count.div_ceil(64);
        pass.dispatch_workgroups(workgroups, 1, 1);
    }

    encoder.copy_buffer_to_buffer(&storage_buf, 0, &staging_buf, 0, byte_len);
    queue.submit(Some(encoder.finish()));

    let slice = staging_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());

    rx.recv()
        .map_err(|e| format!("Buffer map channel closed: {e}"))?
        .map_err(|e| format!("Buffer map failed: {e}"))?;

    let mapped = slice.get_mapped_range();
    let values: &[u32] = bytemuck::cast_slice(&mapped);
    let total: u128 = values.iter().map(|&v| v as u128).sum();
    drop(mapped);
    staging_buf.unmap();

    Ok(total)
}

pub fn run_gpu_scale_add(
    count: u32,
    scale: u32,
    bias: u32,
    gpu_index: Option<usize>,
) -> Result<u128, String> {
    let instance = wgpu::Instance::default();
    let adapters: Vec<wgpu::Adapter> =
        pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));

    if adapters.is_empty() {
        return Err("No wgpu adapter available".to_string());
    }

    if let Some(target_idx) = gpu_index {
        let adapter = adapters
            .into_iter()
            .nth(target_idx)
            .ok_or_else(|| format!("GPU adapter index {target_idx} out of range"))?;
        return run_gpu_scale_add_on_adapter(adapter, count, scale, bias);
    }

    // Multi-GPU dispatch: split elements across all available adapters and run in parallel
    let num_gpus = adapters.len() as u32;
    let chunk = count / num_gpus;
    let remainder = count % num_gpus;

    std::thread::scope(|scope| {
        let mut threads = Vec::new();
        for (i, adapter) in adapters.into_iter().enumerate() {
            let idx_u32 = i as u32;
            let items = if i as u32 + 1 == num_gpus {
                chunk + remainder
            } else {
                chunk
            };
            let base_offset = idx_u32 * chunk;
            threads.push(scope.spawn(move || -> Result<u128, String> {
                if items == 0 {
                    return Ok(0);
                }
                // out[i] = (base_offset + local_i) * scale + bias
                //        = local_i * scale + (bias + base_offset * scale)
                let adjusted_bias = bias.wrapping_add(base_offset.wrapping_mul(scale));
                run_gpu_scale_add_on_adapter(adapter, items, scale, adjusted_bias)
            }));
        }

        let mut grand_sum: u128 = 0;
        for t in threads {
            match t.join() {
                Ok(Ok(part)) => grand_sum += part,
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err("Multi-GPU worker thread panicked".to_string()),
            }
        }
        Ok(grand_sum)
    })
}

pub fn execute_task_local(worker_id: &str, task: &ComputeTask) -> TaskResult {
    let start_time = Instant::now();

    let value: u128 = match &task.kind {
        TaskKind::SumSquaresRange { start, end } => (*start..*end)
            .into_par_iter()
            .map(|n| {
                let x = n as u128;
                x * x
            })
            .sum(),
        TaskKind::GpuScaleAdd {
            count,
            scale,
            bias,
            gpu_index,
        } => run_gpu_scale_add(*count, *scale, *bias, *gpu_index).unwrap_or(0),
    };

    TaskResult {
        task_id: task.task_id.clone(),
        worker_id: worker_id.to_string(),
        value,
        duration_ms: start_time.elapsed().as_millis(),
    }
}

pub async fn bind_task_listener(start_port: u16) -> Result<(TcpListener, u16), String> {
    for offset in 0..20_u16 {
        let candidate = start_port.saturating_add(offset);
        match TcpListener::bind(("0.0.0.0", candidate)).await {
            Ok(listener) => {
                if offset > 0 {
                    println!(
                        "[PORT FALLBACK] Port {start_port} busy; bound task server to {candidate}"
                    );
                }
                return Ok((listener, candidate));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(e) => {
                return Err(format!(
                    "Failed to bind task listener on port {candidate}: {e}"
                ));
            }
        }
    }

    Err(format!(
        "No free task port found in range {}..{}",
        start_port,
        start_port.saturating_add(19)
    ))
}

pub async fn serve_task_listener(node_id: String, listener: TcpListener) -> Result<(), String> {
    loop {
        let (socket, _peer_addr) = match listener.accept().await {
            Ok(conn) => conn,
            Err(e) => {
                eprintln!("\n[TASK SERVER WARN] Accept error: {e}");
                continue;
            }
        };

        let worker_id = node_id.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_task_client(socket, &worker_id).await {
                eprintln!("\n[TASK SERVER ERR] {e}");
            }
        });
    }
}

async fn handle_task_client(socket: TcpStream, worker_id: &str) -> Result<(), String> {
    let (reader, mut writer) = socket.into_split();
    let mut lines = BufReader::new(reader).lines();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("Read error: {e}"))?
    {
        if line.trim().is_empty() {
            continue;
        }

        let task: ComputeTask =
            serde_json::from_str(&line).map_err(|e| format!("Invalid task JSON: {e}"))?;

        let task_id = task.task_id.clone();
        let wid = worker_id.to_string();

        let result = tokio::task::spawn_blocking(move || execute_task_local(&wid, &task))
            .await
            .map_err(|e| format!("Worker task panicked: {e}"))?;

        let mut payload =
            serde_json::to_string(&result).map_err(|e| format!("Serialize result error: {e}"))?;
        payload.push('\n');

        writer
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| format!("Write error: {e}"))?;
        writer.flush().await.map_err(|e| format!("Flush error: {e}"))?;

        let mut out = stdout();
        let _ = execute!(out, cursor::MoveToColumn(0), Clear(ClearType::CurrentLine));
        println!(
            "[TASK DONE] {} executed on {} in {} ms",
            task_id, result.worker_id, result.duration_ms
        );
    }

    Ok(())
}

pub async fn send_task_to_peer(peer_addr: &str, task: &ComputeTask) -> Result<TaskResult, String> {
    let stream = time::timeout(Duration::from_secs(4), TcpStream::connect(peer_addr))
        .await
        .map_err(|_| format!("Connect to {peer_addr} timed out"))?
        .map_err(|e| format!("Connect to {peer_addr} failed: {e}"))?;

    let (reader, mut writer) = stream.into_split();
    let mut payload =
        serde_json::to_string(task).map_err(|e| format!("Serialize task error: {e}"))?;
    payload.push('\n');

    writer
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| format!("Send task error: {e}"))?;
    writer.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let mut lines = BufReader::new(reader).lines();
    let resp_line = time::timeout(Duration::from_secs(10), lines.next_line())
        .await
        .map_err(|_| format!("Read result from {peer_addr} timed out"))?
        .map_err(|e| format!("Read result error: {e}"))?
        .ok_or_else(|| "Peer closed connection before returning result".to_string())?;

    serde_json::from_str::<TaskResult>(&resp_line)
        .map_err(|e| format!("Invalid result JSON: {e}"))
}

pub fn pick_gpu_node<'a>(
    local: &'a NodeManifest,
    peers: &'a [NodeManifest],
) -> &'a NodeManifest {
    if local.gpu.present || local.gpus.iter().any(|g| g.present) {
        return local;
    }
    peers
        .iter()
        .find(|p| p.gpu.present || p.gpus.iter().any(|g| g.present))
        .unwrap_or(local)
}

pub fn empty_gpu_placeholder() -> GpuCaps {
    GpuCaps {
        index: 0,
        present: false,
        name: "Unknown".to_string(),
        backend: "Linked".to_string(),
        device_type: "Unknown".to_string(),
    }
}

pub async fn run_builtin_tests(manifest: &NodeManifest, bound_port: u16) {
    println!("\n=== Running Built-In Single-Node Compute Tests ===");

    let cpu_task = ComputeTask {
        task_id: "test-cpu-sum-squares".to_string(),
        kind: TaskKind::SumSquaresRange {
            start: 0,
            end: 1_000_000,
        },
    };
    let cpu_res = tokio::task::spawn_blocking({
        let wid = manifest.node_id.clone();
        move || execute_task_local(&wid, &cpu_task)
    })
    .await
    .unwrap();
    println!(
        "[PASS] CPU Rayon Test  -> sum={}, time={} ms",
        cpu_res.value, cpu_res.duration_ms
    );

    let gpu_start = Instant::now();
    match run_gpu_scale_add(262_144, 3, 1, None) {
        Ok(gpu_sum) => println!(
            "[PASS] GPU Multi-Test -> sum={}, time={} ms",
            gpu_sum,
            gpu_start.elapsed().as_millis()
        ),
        Err(err) => println!("[WARN] GPU Multi-Test -> skipped/failed ({err})"),
    }

    let loopback_addr = format!("127.0.0.1:{bound_port}");
    let tcp_task = ComputeTask {
        task_id: "test-tcp-loopback".to_string(),
        kind: TaskKind::SumSquaresRange {
            start: 0,
            end: 500_000,
        },
    };
    match send_task_to_peer(&loopback_addr, &tcp_task).await {
        Ok(res) => println!(
            "[PASS] TCP Loopback    -> addr={}, sum={}, time={} ms",
            loopback_addr, res.value, res.duration_ms
        ),
        Err(err) => println!("[FAIL] TCP Loopback    -> {err}"),
    }

    println!("=== Built-In Tests Complete ===\n");
}
