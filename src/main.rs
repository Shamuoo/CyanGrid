mod manifest;
mod net;
mod probe;
mod worker;

#[tokio::main]
async fn main() {
    let local_manifest = probe::collect_manifest();
    worker::print_running_banner(&local_manifest);

    if let Err(err) = net::start_discovery(&local_manifest) {
        eprintln!("[ERROR] Network discovery failed: {err}");
    }
}
