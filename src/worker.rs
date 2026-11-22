use crate::manifest::NodeManifest;
use crossterm::{
    cursor, execute,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{Clear, ClearType},
};
use std::io::{stdout, Write};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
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
        "Node ID  : {}\nArch     : {}\nCPU Cores: {}\nFree RAM : {} MB\nGPU      : {} ({})\n",
        manifest.node_id,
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
