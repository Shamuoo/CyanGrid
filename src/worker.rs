use crate::manifest::{ComputeTask, NodeManifest, TaskKind, TaskResult};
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

pub fn print_running_banner(manifest: &NodeManifest) {
    let mut out = stdout();
    let _ = execute!(
        out,
        SetForegroundColor(Color::Green),
        Print("========================================================\n"),
        Print("  QUILTER NODE: INSTALLED & WORKING ON SYSTEM\n"),
        Print("========================================================\n"),
        ResetColor
    );

    println!(
        "Node ID  : {}\nTask Addr: {}\nArch     : {}\nCPU Cores: {}\nFree RAM : {} MB\nGPU      : {} ({})\n",
        manifest.node_id,
        manifest.addr,
        manifest.arch,
        manifest.cpu_cores,
        manifest.ram_free_mb,
        manifest.gpu.name,
        manifest.gpu.backend
    );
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

        let mut out = stdout();
        let _ = execute!(
            out,
            cursor::MoveToColumn(0),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(Color::Green),
            Print("[WORKING] "),
            ResetColor,
            Print(format!(
                "Node: {} | Peers: {} | RAM: {}MB | GPU: {} | Uptime: {:02}:{:02}",
                manifest.node_id, peers, manifest.ram_free_mb, manifest.gpu.backend, mins, secs
            ))
        );
        let _ = out.flush();
    }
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
    };

    TaskResult {
        task_id: task.task_id.clone(),
        worker_id: worker_id.to_string(),
        value,
        duration_ms: start_time.elapsed().as_millis(),
    }
}

pub async fn start_task_server(node_id: String, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|e| format!("Failed to bind task listener on port {port}: {e}"))?;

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
    let stream = TcpStream::connect(peer_addr)
        .await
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
    let resp_line = lines
        .next_line()
        .await
        .map_err(|e| format!("Read result error: {e}"))?
        .ok_or_else(|| "Peer closed connection before returning result".to_string())?;

    serde_json::from_str::<TaskResult>(&resp_line)
        .map_err(|e| format!("Invalid result JSON: {e}"))
}
