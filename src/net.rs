use crate::manifest::NodeManifest;
use crossterm::{
    execute,
    style::{Color, Print, ResetColor, SetForegroundColor},
};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::io::stdout;

const SERVICE_TYPE: &str = "_quilter._udp.local.";
const DEFAULT_PORT: u16 = 7420;

pub fn start_discovery(local_manifest: &NodeManifest) -> Result<(), String> {
    let mdns = ServiceDaemon::new().map_err(|e| format!("Failed to create mDNS daemon: {e}"))?;

    let mut properties = HashMap::new();
    let manifest_json = serde_json::to_string(local_manifest)
        .map_err(|e| format!("Failed to serialize manifest: {e}"))?;
    properties.insert("manifest".to_string(), manifest_json);

    let host_name = format!("{}.local.", local_manifest.node_id);
    let service_info = ServiceInfo::new(
        SERVICE_TYPE,
        &local_manifest.node_id,
        &host_name,
        "",
        DEFAULT_PORT,
        Some(properties),
    )
    .map_err(|e| format!("Failed to build service info: {e}"))?
    .enable_addr_auto();

    mdns.register(service_info)
        .map_err(|e| format!("Failed to register mDNS service: {e}"))?;

    let receiver = mdns
        .browse(SERVICE_TYPE)
        .map_err(|e| format!("Failed to browse mDNS service: {e}"))?;

    let mut out = stdout();
    let _ = execute!(
        out,
        SetForegroundColor(Color::Cyan),
        Print("[STATUS: WORKING] Broadcasting on LAN & listening for peers...\n\n"),
        ResetColor
    );

    while let Ok(event) = receiver.recv() {
        if let ServiceEvent::ServiceResolved(info) = event {
            if let Some(raw_manifest) = info.get_property_val_str("manifest") {
                if let Ok(peer) = serde_json::from_str::<NodeManifest>(raw_manifest) {
                    if peer.node_id != local_manifest.node_id {
                        let _ = execute!(
                            out,
                            SetForegroundColor(Color::Green),
                            Print("[PEER WORKING] "),
                            ResetColor
                        );
                        println!(
                            "{} ({}) | Cores: {} | Free RAM: {} MB | GPU: {} [{}]",
                            peer.node_id,
                            peer.arch,
                            peer.cpu_cores,
                            peer.ram_free_mb,
                            peer.gpu.name,
                            peer.gpu.backend
                        );
                    }
                }
            }
        }
    }

    Ok(())
}
