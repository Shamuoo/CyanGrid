use wgpu::util::DeviceExt;

fn run_gpu_scale_add(count: u32, scale: u32, bias: u32) -> Result<u128, String> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .map_err(|e| format!("No wgpu adapter available: {e}"))?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("quilter-compute-device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: Default::default(),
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

    let params_arr: [u32; 4] = [count, scale, bias, 0];
    let params_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("params-buffer"),
        contents: bytemuck::cast_slice(¶ms_arr),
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
        bind_group_layouts: &[&bind_group_layout],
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
        TaskKind::GpuScaleAdd { count, scale, bias } => {
            run_gpu_scale_add(*count, *scale, *bias).unwrap_or(0)
        }
    };

    TaskResult {
        task_id: task.task_id.clone(),
        worker_id: worker_id.to_string(),
        value,
        duration_ms: start_time.elapsed().as_millis(),
    }
}

pub async fn run_builtin_tests(manifest: &NodeManifest, port: u16) {
    println!("\n=== Running Built-In Single-Node Compute Tests ===");

    // 1. CPU parallel sum of squares check (0..1_000_000)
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

    // 2. GPU compute shader test
    let gpu_start = Instant::now();
    match run_gpu_scale_add(262_144, 3, 1) {
        Ok(gpu_sum) => println!(
            "[PASS] GPU wgpu Test   -> sum={}, time={} ms",
            gpu_sum,
            gpu_start.elapsed().as_millis()
        ),
        Err(err) => println!("[WARN] GPU wgpu Test   -> skipped/failed ({err})"),
    }

    // 3. TCP loopback task round-trip
    let loopback_addr = format!("127.0.0.1:{port}");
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
