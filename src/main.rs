mod manifest;
mod net;
mod probe;
mod worker;

#[tokio::main]
async fn main() {
    let local_manifest = probe::collect_manifest();
    worker::print_node_summary(&local_manifest);

    if let Err(err) = net::start_discovery(&local_manifest) {
        eprintln!("Network discovery error: {err}");
    }
}
