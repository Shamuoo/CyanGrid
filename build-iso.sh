#!/usr/bin/env bash
set -euo pipefail

TARGET_ARCH="${1:-amd64}"
EDITION="${2:-node}" # "node" (headless) or "terminal" (XFCE desktop)
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK_DIR="${WORK_DIR:-/tmp/cyangrid-iso-build-${EDITION}-${TARGET_ARCH}}"
ROOTFS_DIR="$WORK_DIR/rootfs"
ISO_ROOT="$WORK_DIR/iso"
OUT_ISO="${OUT_ISO:-$REPO_DIR/cyangrid-${EDITION}-${TARGET_ARCH}.iso}"

export PATH="$HOME/.cargo/bin:/usr/local/cargo/bin:$PATH"

if [ "$EDITION" != "node" ] && [ "$EDITION" != "terminal" ]; then
  echo "Unsupported edition: $EDITION (use: node or terminal)"
  exit 1
fi

if [ "$EDITION" = "terminal" ]; then
  DEFAULT_CAP=70
else
  DEFAULT_CAP=90
fi

case "$TARGET_ARCH" in
  amd64)
    DEBIAN_SUITE="trixie"
    KERNEL_PKG="linux-image-amd64"
    RUST_TARGET="x86_64-unknown-linux-gnu"
    CHROOT_GRUB_PKG="grub-pc-bin grub-efi-amd64-bin"
    ;;
  i386)
    DEBIAN_SUITE="bookworm"
    KERNEL_PKG="linux-image-686-pae"
    RUST_TARGET="i686-unknown-linux-gnu"
    CHROOT_GRUB_PKG="grub-pc-bin grub-efi-ia32-bin"
    ;;
  arm64)
    DEBIAN_SUITE="trixie"
    KERNEL_PKG="linux-image-arm64"
    RUST_TARGET="aarch64-unknown-linux-gnu"
    CHROOT_GRUB_PKG="grub-efi-arm64-bin"
    ;;
  *)
    echo "Unsupported arch: $TARGET_ARCH (amd64, i386, arm64)"
    exit 1
    ;;
esac

if [ ! -f "/usr/share/debootstrap/scripts/$DEBIAN_SUITE" ]; then
  sudo ln -s sid "/usr/share/debootstrap/scripts/$DEBIAN_SUITE"
fi

sudo rm -rf "$WORK_DIR"
mkdir -p "$ROOTFS_DIR" "$ISO_ROOT/live" "$ISO_ROOT/boot/grub"

cd "$REPO_DIR"
if [ "$TARGET_ARCH" = "amd64" ]; then
  cargo build --release --target "$RUST_TARGET"
  BIN_PATH="$REPO_DIR/target/$RUST_TARGET/release/cyangrid"
elif [ "$TARGET_ARCH" = "arm64" ]; then
  rustup target add "$RUST_TARGET"
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    cargo build --release --target "$RUST_TARGET"
  BIN_PATH="$REPO_DIR/target/$RUST_TARGET/release/cyangrid"
else
  # Cross-compile for i386 inside a native 64-bit Debian 12 (Bookworm) container
  docker run --rm \
    -v "$REPO_DIR:/src" -w /src \
    rust:1-bookworm \
    bash -c '
      set -euo pipefail
      export PATH="/usr/local/cargo/bin:$PATH"
      apt-get update -qq
      apt-get install -y -qq --no-install-recommends gcc-i686-linux-gnu libc6-dev-i386-cross
      rustup target add i686-unknown-linux-gnu
      CARGO_TARGET_I686_UNKNOWN_LINUX_GNU_LINKER=i686-linux-gnu-gcc \
        cargo build --release --target i686-unknown-linux-gnu --target-dir /src/target-i386
    '
  BIN_PATH="$REPO_DIR/target-i386/i686-unknown-linux-gnu/release/cyangrid"
fi

echo "[CyanGrid ISO] Bootstrapping Debian $DEBIAN_SUITE ($TARGET_ARCH) rootfs..."
if [ "$TARGET_ARCH" = "arm64" ]; then
  sudo debootstrap --arch=arm64 --foreign --variant=minbase "$DEBIAN_SUITE" "$ROOTFS_DIR" http://deb.debian.org/debian
  QEMU_BIN="$(command -v qemu-aarch64-static || command -v qemu-aarch64 || true)"
  if [ -n "$QEMU_BIN" ]; then
    sudo cp "$QEMU_BIN" "$ROOTFS_DIR/usr/bin/"
  fi
  sudo chroot "$ROOTFS_DIR" /debootstrap/debootstrap --second-stage
else
  sudo debootstrap --arch="$TARGET_ARCH" --variant=minbase "$DEBIAN_SUITE" "$ROOTFS_DIR" http://deb.debian.org/debian
fi

echo "[CyanGrid ISO] Copying CyanGrid binary, scripts, and boot services..."
sudo mkdir -p \
  "$ROOTFS_DIR/usr/local/bin" \
  "$ROOTFS_DIR/etc/systemd/system" \
  "$ROOTFS_DIR/etc/systemd/network" \
  "$ROOTFS_DIR/etc/cyangrid" \
  "$ROOTFS_DIR/var/lib/cyangrid" \
  "$ROOTFS_DIR/mnt/disks" \
  "$ROOTFS_DIR/mnt/cyangrid/pool" \
  "$ROOTFS_DIR/mnt/cyangrid/cache" \
  "$ROOTFS_DIR/mnt/cyangrid/cluster" \
  "$ROOTFS_DIR/mnt/cyangrid/peers"

sudo cp "$BIN_PATH" "$ROOTFS_DIR/usr/local/bin/cyangrid"
sudo chmod 0755 "$ROOTFS_DIR/usr/local/bin/cyangrid"

for pair in \
  "boot/launch-settings.sh:usr/local/bin/cyangrid-settings:0755" \
  "boot/cyangrid-boot-init.sh:usr/local/bin/cyangrid-boot-init:0755" \
  "boot/cyangrid-cluster-storage.sh:usr/local/bin/cyangrid-cluster-storage:0755" \
  "boot/cyangrid-run.sh:usr/local/bin/cyangrid-run:0755" \
  "boot/cyangrid-install.sh:usr/local/bin/cyangrid-install:0755" \
  "boot/cyangrid-join.sh:usr/local/bin/cyangrid-join:0755" \
  "boot/cyangrid-update.sh:usr/local/bin/cyangrid-update:0755" \
  "boot/cyangrid-automount.sh:usr/local/bin/cyangrid-automount:0755" \
  "boot/cyangrid-snapraid-sync.sh:usr/local/bin/cyangrid-snapraid-sync:0755" \
  "boot/cyangrid-smb-setup.sh:usr/local/bin/cyangrid-smb-setup:0755" \
  "boot/cyangrid-cache-mover.sh:usr/local/bin/cyangrid-cache-mover:0755" \
  "boot/cyangrid-time-sync.sh:usr/local/bin/cyangrid-time-sync:0755" \
  "boot/cyangrid-docker-deploy.sh:usr/local/bin/cyangrid-docker-deploy:0755" \
  "boot/cyangrid-wol-enable.sh:usr/local/bin/cyangrid-wol-enable:0755" \
  "boot/cyangrid-drive-lifecycle.sh:usr/local/bin/cyangrid-drive-lifecycle:0755" \
  "boot/cyangrid-hw-probe.sh:usr/local/bin/cyangrid-hw-probe:0755" \
  "boot/cyangrid-plugin.sh:usr/local/bin/cyangrid-plugin:0755" \
  "boot/cyangrid.service:etc/systemd/system/cyangrid.service:0644" \
  "boot/cyangrid-hotkey.service:etc/systemd/system/cyangrid-hotkey.service:0644" \
  "boot/cyangrid-storage.service:etc/systemd/system/cyangrid-storage.service:0644" \
  "boot/cyangrid-automount.service:etc/systemd/system/cyangrid-automount.service:0644" \
  "boot/cyangrid-snapraid.service:etc/systemd/system/cyangrid-snapraid.service:0644" \
  "boot/cyangrid-snapraid.timer:etc/systemd/system/cyangrid-snapraid.timer:0644" \
  "boot/cyangrid-cache-mover.service:etc/systemd/system/cyangrid-cache-mover.service:0644" \
  "boot/cyangrid-cache-mover.timer:etc/systemd/system/cyangrid-cache-mover.timer:0644" \
  "boot/cyangrid-time-sync.service:etc/systemd/system/cyangrid-time-sync.service:0644" \
  "boot/cyangrid-wol-enable.service:etc/systemd/system/cyangrid-wol-enable.service:0644" \
  "boot/cyangrid-update.service:etc/systemd/system/cyangrid-update.service:0644" \
  "boot/cyangrid-update.timer:etc/systemd/system/cyangrid-update.timer:0644" \
  "boot/10-cyangrid-eth.network:etc/systemd/network/10-cyangrid-eth.network:0644"
do
  SRC="${pair%%:*}"
  REST="${pair#*:}"
  DST="${REST%%:*}"
  MODE="${REST#*:}"
  if [ -f "$REPO_DIR/$SRC" ]; then
    sudo cp "$REPO_DIR/$SRC" "$ROOTFS_DIR/$DST"
    sudo chmod "$MODE" "$ROOTFS_DIR/$DST"
  fi
done

echo "[CyanGrid ISO] Installing $KERNEL_PKG, firmware, NAS tools, and edition packages..."
sudo tee "$ROOTFS_DIR/tmp/setup-chroot.sh" >/dev/null <<EOF
#!/usr/bin/env bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

echo "cyangrid-${EDITION}-${TARGET_ARCH}" > /etc/hostname

# Enable non-free-firmware for legacy Realtek/3Com/Broadcom NICs and PCI controllers
sed -i 's/main$/main contrib non-free-firmware/' /etc/apt/sources.list || true

apt-get update
apt-get install -y --no-install-recommends \
  ${KERNEL_PKG} \
  ${CHROOT_GRUB_PKG} \
  live-boot \
  systemd \
  systemd-sysv \
  dbus \
  firmware-linux-free \
  firmware-realtek \
  firmware-misc-nonfree \
  ca-certificates \
  curl \
  libvulkan1 \
  mesa-vulkan-drivers \
  libudev1 \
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
  parted \
  dosfstools \
  e2fsprogs \
  squashfs-tools \
  grub2-common \
  iproute2 \
  iputils-ping \
  whiptail \
  python3 \
  sudo

apt-get install -y --no-install-recommends mergerfs-tools 2>/dev/null || true

# Enable allow_other for mergerfs pools
if [ -f /etc/fuse.conf ]; then
  sed -i 's/^#user_allow_other/user_allow_other/' /etc/fuse.conf
  if ! grep -q '^user_allow_other' /etc/fuse.conf; then
    echo "user_allow_other" >> /etc/fuse.conf
  fi
else
  echo "user_allow_other" > /etc/fuse.conf
fi

# Configure zram compressed RAM swap (50% of RAM, lz4 for low CPU overhead on vintage chips)
cat > /etc/default/zramswap <<'ZRAM'
ALGO=lz4
PERCENT=50
PRIORITY=100
ZRAM

cat > /etc/sysctl.d/99-cyangrid-zram.conf <<'SYSCTL'
vm.swappiness=100
vm.page-cluster=0
vm.vfs_cache_pressure=50
SYSCTL

# Write edition-specific default config
cat > /etc/cyangrid/cyangrid-config.json <<'CFG'
{
  "node_name": "cyangrid-${EDITION}-${TARGET_ARCH}",
  "location": "",
  "node_role": "${EDITION}",
  "cluster_token": "",
  "github_repo": "Shamuoo/CyanGrid",
  "github_token": "",
  "resource_cap_pct": ${DEFAULT_CAP},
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
CFG

if [ "${EDITION}" = "terminal" ]; then
  apt-get install -y --no-install-recommends \
    xorg \
    xfce4 \
    xfce4-terminal \
    thunar \
    lightdm \
    lightdm-gtk-greeter \
    network-manager-gnome \
    firefox-esr \
    calamares \
    calamares-settings-debian

  if ! id -u cyangrid >/dev/null 2>&1; then
    useradd -m -s /bin/bash -G sudo,video,render cyangrid
    echo "cyangrid:cyangrid" | chpasswd
    echo "cyangrid ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/cyangrid
  fi

  mkdir -p /etc/lightdm/lightdm.conf.d
  cat > /etc/lightdm/lightdm.conf.d/50-cyangrid-autologin.conf <<'LIGHTDM'
[Seat:*]
autologin-user=cyangrid
autologin-user-timeout=0
user-session=xfce
LIGHTDM

  mkdir -p /home/cyangrid/Desktop
  cat > /home/cyangrid/Desktop/CyanGrid-Cluster.desktop <<'DESK1'
[Desktop Entry]
Type=Application
Name=CyanGrid Cluster Console
Exec=firefox-esr http://127.0.0.1:7422
Icon=network-workgroup
Terminal=false
DESK1

  cat > /home/cyangrid/Desktop/CyanGrid-Settings.desktop <<'DESK2'
[Desktop Entry]
Type=Application
Name=CyanGrid Node Settings
Exec=firefox-esr http://127.0.0.1:7422/settings
Icon=preferences-system
Terminal=false
DESK2

  cat > /home/cyangrid/Desktop/CyanGrid-Pool.desktop <<'DESK3'
[Desktop Entry]
Type=Application
Name=Cluster Storage Pool
Exec=thunar /mnt/cyangrid/cluster
Icon=folder-remote
Terminal=false
DESK3

  cat > /home/cyangrid/Desktop/Install-CyanGrid.desktop <<'DESK4'
[Desktop Entry]
Type=Application
Name=Install CyanGrid OS
Comment=Install CyanGrid Terminal OS permanently to your hard drive
Exec=sudo calamares
Icon=drive-harddisk
Terminal=false
DESK4

  chmod +x /home/cyangrid/Desktop/*.desktop
  chown -R cyangrid:cyangrid /home/cyangrid/Desktop
  systemctl set-default graphical.target
  systemctl enable lightdm || true
else
  mkdir -p /etc/systemd/system/getty@tty1.service.d
  cat > /etc/systemd/system/getty@tty1.service.d/autologin.conf <<'AUTOLOGIN'
[Service]
ExecStart=
ExecStart=-/sbin/agetty --autologin root --noclear %I \$TERM
AUTOLOGIN

  cat > /root/.profile <<'PROFILE'
if [ "\$(tty)" = "/dev/tty1" ] && [ -x /usr/local/bin/cyangrid-boot-init ]; then
  /usr/local/bin/cyangrid-boot-init
fi
PROFILE
  systemctl set-default multi-user.target
fi

systemctl enable systemd-networkd || true
systemctl enable zramswap || true
systemctl enable systemd-timesyncd || true
systemctl enable cyangrid-time-sync.service || true
systemctl enable cyangrid-wol-enable.service || true
systemctl enable nfs-server || true
systemctl enable cyangrid-automount.service || true
systemctl enable cyangrid.service || true
systemctl enable cyangrid-hotkey.service || true
systemctl enable cyangrid-storage.service || true
systemctl enable cyangrid-snapraid.timer || true
systemctl enable cyangrid-cache-mover.timer || true
systemctl enable cyangrid-update.timer || true

apt-get clean
rm -rf /var/lib/apt/lists/* /tmp/*
EOF

sudo chmod +x "$ROOTFS_DIR/tmp/setup-chroot.sh"
sudo chroot "$ROOTFS_DIR" /tmp/setup-chroot.sh

if [ "$TARGET_ARCH" = "arm64" ]; then
  sudo rm -f "$ROOTFS_DIR/usr/bin/qemu-aarch64-static" "$ROOTFS_DIR/usr/bin/qemu-aarch64"
fi

echo "[CyanGrid ISO] Extracting kernel and initrd for GRUB..."
KERNEL_SRC="$(ls -1 "$ROOTFS_DIR"/boot/vmlinuz-* | sort -V | tail -n 1)"
INITRD_SRC="$(ls -1 "$ROOTFS_DIR"/boot/initrd.img-* | sort -V | tail -n 1)"
sudo cp "$KERNEL_SRC" "$ISO_ROOT/live/vmlinuz"
sudo cp "$INITRD_SRC" "$ISO_ROOT/live/initrd.img"

echo "[CyanGrid ISO] Writing GRUB bootloader menu..."
cat > "$ISO_ROOT/boot/grub/grub.cfg" <<EOF
set default=0
set timeout=5

menuentry "CyanGrid ${EDITION} OS (${TARGET_ARCH} — Auto-Cluster)" {
    linux /live/vmlinuz boot=live quiet
    initrd /live/initrd.img
}

menuentry "CyanGrid ${EDITION} OS (${TARGET_ARCH} — Vintage Safe Mode: nomodeset acpi=off)" {
    linux /live/vmlinuz boot=live nomodeset acpi=off noapic nolapic
    initrd /live/initrd.img
}

menuentry "CyanGrid ${EDITION} OS (${TARGET_ARCH} — Verbose Boot / Driver Debug)" {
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
if [ "$TARGET_ARCH" = "arm64" ]; then
  xorriso -as mkisofs -o "$OUT_ISO" -V "CYANGRID_ARM64" -J -R "$ISO_ROOT"
else
  grub-mkrescue -o "$OUT_ISO" "$ISO_ROOT"
fi

echo "[CyanGrid ISO] Done! Bootable ISO created at: $OUT_ISO"
