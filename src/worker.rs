use crate::manifest::NodeManifest;

pub fn print_node_summary(manifest: &NodeManifest) {
    println!("=== Quilter Node Ready ===");
    println!(
        "{}",
        serde_json::to_string_pretty(manifest).unwrap_or_else(|_| "Invalid manifest".to_string())
    );
}
