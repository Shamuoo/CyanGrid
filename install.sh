#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export PATH="$HOME/.cargo/bin:/usr/local/cargo/bin:$PATH"

echo "========================================================"
echo "  CyanGrid Installer — Designed by Cyan Tech"
echo "========================================================"

if command -v apt-get >/dev/null 2>&1; then
  echo "[1/6] Installing system dependencies via apt..."
  sudo apt-get update -y
  sudo apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    build-essential \
    pkg-config \
    libvulkan1 \
    libvulkan-dev \
    libudev-dev \
    fuse3 \
    mergerfs \
    snapraid \
    smartmontools \
    hdparm \
    rsync \
    samba \
    nfs-kernel-server \
    nfs-common \
    ethtool \
    pciutils \
    usbutils \
    zram-tools \
    systemd-timesyncd \
    iproute2 \
    iputils-ping \
    whiptail \
    python3
  sudo apt-get install -y --no-install-recommends mergerfs-tools 2>/dev/null || true
else
  echo "[WARN] apt-get not found. Ensure Rust, fuse3, mergerfs, snapraid, smartmontools, hdparm, rsync, samba, ethtool, pciutils, usbutils, zram-tools, and NFS are installed."
fi

if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
  echo "[2/6] Installing rustup & stable toolchain..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  export PATH="$HOME/.cargo/bin:$PATH"
else
  echo "[2/6] Found Rust: $(rustc --version)"
fi

echo "[3/6] Building CyanGrid (--release)..."
cd "$REPO_DIR"
cargo build --release

echo "[4/6] Installing binaries, scripts, and systemd services..."
sudo mkdir -p \
  /usr/local/bin \
  /etc/cyangrid \
  /var/lib/cyangrid \
  /etc/systemd/system \
  /etc/systemd/network \
  /mnt/disks \
  /mnt/cyangrid/pool \
  /mnt/cyangrid/cache \
  /mnt/cyangrid/cluster \
  /mnt/cyangrid/peers

sudo install -m 0755 "$REPO_DIR/target/release/cyangrid" /usr/local/bin/cyangrid

for pair in \
  "boot/launch-settings.sh:/usr/local/bin/cyangrid-settings:0755" \
  "boot/cyangrid-boot-init.sh:/usr/local/bin/cyangrid-boot-init:0755" \
  "boot/cyangrid-cluster-storage.sh:/usr/local/bin/cyangrid-cluster-storage:0755" \
  "boot/cyangrid-run.sh:/usr/local/bin/cyangrid-run:0755" \
  "boot/cyangrid-install.sh:/usr/local/bin/cyangrid-install:0755" \
  "boot/cyangrid-join.sh:/usr/local/bin/cyangrid-join:0755" \
  "boot/cyangrid-update.sh:/usr/local/bin/cyangrid-update:0755" \
  "boot/cyangrid-automount.sh:/usr/local/bin/cyangrid-automount:0755" \
  "boot/cyangrid-snapraid-sync.sh:/usr/local/bin/cyangrid-snapraid-sync:0755" \
  "boot/cyangrid-smb-setup.sh:/usr/local/bin/cyangrid-smb-setup:0755" \
  "boot/cyangrid-cache-mover.sh:/usr/local/bin/cyangrid-cache-mover:0755" \
  "boot/cyangrid-time-sync.sh:/usr/local/bin/cyangrid-time-sync:0755" \
  "boot/cyangrid-docker-deploy.sh:/usr/local/bin/cyangrid-docker-deploy:0755" \
  "boot/cyangrid-wol-enable.sh:/usr/local/bin/cyangrid-wol-enable:0755" \
  "boot/cyangrid-drive-lifecycle.sh:/usr/local/bin/cyangrid-drive-lifecycle:0755" \
  "boot/cyangrid-hw-probe.sh:/usr/local/bin/cyangrid-hw-probe:0755" \
  "boot/cyangrid-plugin.sh:/usr/local/bin/cyangrid-plugin:0755" \
  "boot/cyangrid.service:/etc/systemd/system/cyangrid.service:0644" \
  "boot/cyangrid-hotkey.service:/etc/systemd/system/cyangrid-hotkey.service:0644" \
  "boot/cyangrid-storage.service:/etc/systemd/system/cyangrid-storage.service:0644" \
  "boot/cyangrid-automount.service:/etc/systemd/system/cyangrid-automount.service:0644" \
  "boot/cyangrid-snapraid.service:/etc/systemd/system/cyangrid-snapraid.service:0644" \
  "boot/cyangrid-snapraid.timer:/etc/systemd/system/cyangrid-snapraid.timer:0644" \
  "boot/cyangrid-cache-mover.service:/etc/systemd/system/cyangrid-cache-mover.service:0644" \
  "boot/cyangrid-cache-mover.timer:/etc/systemd/system/cyangrid-cache-mover.timer:0644" \
  "boot/cyangrid-time-sync.service:/etc/systemd/system/cyangrid-time-sync.service:0644" \
  "boot/cyangrid-wol-enable.service:/etc/systemd/system/cyangrid-wol-enable.service:0644" \
  "boot/cyangrid-update.service:/etc/systemd/system/cyangrid-update.service:0644" \
  "boot/cyangrid-update.timer:/etc/systemd/system/cyangrid-update.timer:0644" \
  "boot/10-cyangrid-eth.network:/etc/systemd/network/10-cyangrid-eth.network:0644"
do
  SRC="${pair%%:*}"
  REST="${pair#*:}"
  DST="${REST%%:*}"
  MODE="${REST#*:}"
  if [ -f "$REPO_DIR/$SRC" ]; then
    sudo install -m "$MODE" "$REPO_DIR/$SRC" "$DST"
  fi
done

echo "[5/6] Configuring FUSE, zram, and default CyanGrid settings..."
if [ -f /etc/fuse.conf ]; then
  sudo sed -i 's/^#user_allow_other/user_allow_other/' /etc/fuse.conf
  if ! grep -q '^user_allow_other' /etc/fuse.conf; then
    echo "user_allow_other" | sudo tee -a /etc/fuse.conf >/dev/null
  fi
else
  echo "user_allow_other" | sudo tee /etc/fuse.conf >/dev/null
fi

sudo tee /etc/default/zramswap >/dev/null <<'ZRAM'
ALGO=lz4
PERCENT=50
PRIORITY=100
ZRAM

sudo tee /etc/sysctl.d/99-cyangrid-zram.conf >/dev/null <<'SYSCTL'
vm.swappiness=100
vm.page-cluster=0
vm.vfs_cache_pressure=50
SYSCTL

CFG_FILE="/etc/cyangrid/cyangrid-config.json"
if [ ! -f "$CFG_FILE" ]; then
  NODE_HOST="$(hostname -s 2>/dev/null || echo cyangrid-node)"
  sudo tee "$CFG_FILE" >/dev/null <<EOF
{
  "node_name": "${NODE_HOST}",
  "location": "",
  "node_role": "node",
  "cluster_token": "",
  "github_repo": "Shamuoo/CyanGrid",
  "github_token": "",
  "resource_cap_pct": 90,
  "task_port": 7421,
  "web_port": 7422,
  "default_cpu_end": 10000000,
  "auto_install_rust": true,
  "hotkey_combo": "Ctrl+Alt+S (or F2)",
  "pool_mount_path": "/mnt/cyangrid/pool",
  "cache_mount_path": "/mnt/cyangrid/cache",
  "merge_policy": "mfs",
  "disks": []
}
EOF
fi

echo "[6/6] Enabling systemd services and SMB share..."
if [ -x /usr/local/bin/cyangrid-smb-setup ]; then
  sudo /usr/local/bin/cyangrid-smb-setup || true
fi

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
  sudo systemctl daemon-reload
  sudo systemctl enable --now zramswap || true
  sudo systemctl enable --now systemd-timesyncd || true
  sudo systemctl enable --now cyangrid-time-sync.service || true
  sudo systemctl enable --now cyangrid-wol-enable.service || true
  sudo systemctl enable --now nfs-server || true
  sudo systemctl enable --now cyangrid-automount.service || true
  sudo systemctl enable --now cyangrid.service || true
  sudo systemctl enable --now cyangrid-storage.service || true
  sudo systemctl enable --now cyangrid-snapraid.timer || true
  sudo systemctl enable --now cyangrid-cache-mover.timer || true
  sudo systemctl enable --now cyangrid-update.timer || true
fi

IP_ADDR="$(hostname -I 2>/dev/null | awk '{print $1}')"
IP_ADDR="${IP_ADDR:-127.0.0.1}"

echo "========================================================"
echo "  CyanGrid Installation Complete!"
echo "========================================================"
echo "  Web Console    : http://${IP_ADDR}:7422"
echo "  Node Settings  : http://${IP_ADDR}:7422/settings"
echo "  SMB Share      : \\\\${IP_ADDR}\\cluster"
echo "  Local Pool     : /mnt/cyangrid/pool"
echo "  Cluster Drive  : /mnt/cyangrid/cluster"
echo "  OTA Updater    : sudo cyangrid-update (auto every 6h)"
echo "========================================================"
