#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK_DIR="${WORK_DIR:-/tmp/cyangrid-iso-build}"
ROOTFS_DIR="$WORK_DIR/rootfs"
ISO_ROOT="$WORK_DIR/iso"
OUT_ISO="${OUT_ISO:-$REPO_DIR/cyangrid.iso}"

export PATH="$HOME/.cargo/bin:/usr/local/cargo/bin:$PATH"

echo "[CyanGrid ISO] Checking build dependencies..."
for tool in debootstrap mksquashfs xorriso grub-mkrescue cargo rustc; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool"
    echo "Install host tools on Debian/Ubuntu with:"
    echo "  sudo apt-get update && sudo apt-get install -y debootstrap squashfs-tools xorriso grub-pc-bin grub-efi-amd64-bin mtools"
    exit 1
  fi
done

echo "[CyanGrid ISO] Building release cyangrid binary..."
cd "$REPO_DIR"
cargo build --release

rm -rf "$WORK_DIR"
mkdir -p "$ROOTFS_DIR" "$ISO_ROOT/live" "$ISO_ROOT/boot/grub"

echo "[CyanGrid ISO] Bootstrapping Debian Bookworm base rootfs..."
sudo debootstrap --arch=amd64 --variant=minbase bookworm "$ROOTFS_DIR" http://deb.debian.org/debian

echo "[CyanGrid ISO] Installing kernel, live-boot, drivers, mergerfs, and UI tools..."
sudo tee "$ROOTFS_DIR/tmp/setup-chroot.sh" >/dev/null <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

apt-get update
apt-get install -y --no-install-recommends \
  linux-image-amd64 \
  live-boot \
  systemd \
  systemd-sysv \
  dbus \
  ca-certificates \
  curl \
  build-essential \
  pkg-config \
  libvulkan1 \
  libvulkan-dev \
  mesa-vulkan-drivers \
  libudev-dev \
  fuse3 \
  mergerfs \
  iproute2 \
  iputils-ping \
  whiptail \
  python3

mkdir -p /etc/cyangrid /mnt/cyangrid/pool /mnt/cyangrid/cache
systemctl enable systemd-networkd || true
systemctl enable cyangrid.service || true
systemctl enable cyangrid-hotkey.service || true

apt-get clean
rm -rf /var/lib/apt/lists/* /tmp/*
EOF

sudo cp "$REPO_DIR/target/release/cyangrid" "$ROOTFS_DIR/usr/local/bin/cyangrid"
sudo chmod 0755 "$ROOTFS_DIR/usr/local/bin/cyangrid"

if [ -f "$REPO_DIR/boot/launch-settings.sh" ]; then
  sudo cp "$REPO_DIR/boot/launch-settings.sh" "$ROOTFS_DIR/usr/local/bin/cyangrid-settings"
  sudo chmod 0755 "$ROOTFS_DIR/usr/local/bin/cyangrid-settings"
fi

if [ -f "$REPO_DIR/boot/cyangrid-hotkey.service" ]; then
  sudo cp "$REPO_DIR/boot/cyangrid-hotkey.service" "$ROOTFS_DIR/etc/systemd/system/cyangrid-hotkey.service"
fi

if [ -f "$REPO_DIR/boot/10-cyangrid-eth.network" ]; then
  sudo mkdir -p "$ROOTFS_DIR/etc/systemd/network"
  sudo cp "$REPO_DIR/boot/10-cyangrid-eth.network" "$ROOTFS_DIR/etc/systemd/network/10-cyangrid-eth.network"
fi

if [ -f "$REPO_DIR/boot/cyangrid.service" ]; then
  sudo cp "$REPO_DIR/boot/cyangrid.service" "$ROOTFS_DIR/etc/systemd/system/cyangrid.service"
fi

sudo chmod +x "$ROOTFS_DIR/tmp/setup-chroot.sh"
sudo chroot "$ROOTFS_DIR" /tmp/setup-chroot.sh

echo "[CyanGrid ISO] Extracting kernel and initrd for GRUB..."
KERNEL_SRC="$(ls -1 "$ROOTFS_DIR"/boot/vmlinuz-* | sort -V | tail -n 1)"
INITRD_SRC="$(ls -1 "$ROOTFS_DIR"/boot/initrd.img-* | sort -V | tail -n 1)"
sudo cp "$KERNEL_SRC" "$ISO_ROOT/live/vmlinuz"
sudo cp "$INITRD_SRC" "$ISO_ROOT/live/initrd.img"

echo "[CyanGrid ISO] Writing GRUB bootloader menu..."
cat > "$ISO_ROOT/boot/grub/grub.cfg" <<'EOF'
set default=0
set timeout=5

menuentry "CyanGrid OS (Auto-Cluster, 90% Resource Cap, mergerfs)" {
    linux /live/vmlinuz boot=live quiet splash
    initrd /live/initrd.img
}

menuentry "CyanGrid OS (Verbose Boot / Driver Debug)" {
    linux /live/vmlinuz boot=live
    initrd /live/initrd.img
}

menuentry "CyanGrid Boot Settings Menu" {
    linux /live/vmlinuz boot=live cyangrid.settings=1
    initrd /live/initrd.img
}
EOF

echo "[CyanGrid ISO] Packing rootfs into filesystem.squashfs..."
sudo mksquashfs "$ROOTFS_DIR" "$ISO_ROOT/live/filesystem.squashfs" -comp xz -e boot

echo "[CyanGrid ISO] Generating bootable ISO at $OUT_ISO..."
grub-mkrescue -o "$OUT_ISO" "$ISO_ROOT"

echo "[CyanGrid ISO] Done! Bootable ISO created at: $OUT_ISO"
