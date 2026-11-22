use crate::manifest::NodeManifest;
use crossterm::{
    execute,
    style::{Color, Print, ResetColor, SetForegroundColor},
};
use std::io::stdout;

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
