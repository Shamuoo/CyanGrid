#!/usr/bin/env bash
set -euo pipefail

[ "$(id -u)" -ne 0 ] && { echo "Run as root: sudo cyangrid-install"; exit 1; }

SQUASHFS="/run/live/medium/live/filesystem.squashfs"
[ ! -f "$SQUASHFS" ] && { echo "Boot from the CyanGrid ISO to install."; exit 1; }

mapfile -t DISKS < <(lsblk -dnpo NAME,SIZE,MODEL | awk '$1 !~ /loop|sr|ram/ {print $1 " " $2 "_" $3}')
[ ${#DISKS[@]} -eq 0 ] && { echo "No installable disks found."; exit 1; }

MENU_ARGS=()
for item in "${DISKS[@]}"; do
  MENU_ARGS+=("${item%% *}" "${item#* }")
done

TARGET_DISK="$(whiptail --title "CyanGrid Bare-Metal Installer" \
  --menu "Select target disk (ALL DATA WILL BE ERASED):" 16 68 6 \
  "${MENU_ARGS[@]}" 3>&1 1>&2 2>&3)"

whiptail --title "Confirm Wipe" --yesno "Erase ${TARGET_DISK} and install CyanGrid OS?" 9 60 || exit 0

parted -s "$TARGET_DISK" mklabel gpt
parted -s "$TARGET_DISK" mkpart bios_grub 1MiB 3MiB
parted -s "$TARGET_DISK" set 1 bios_grub on
parted -s "$TARGET_DISK" mkpart EFI fat32 3MiB 515MiB
parted -s "$TARGET_DISK" set 2 esp on
parted -s "$TARGET_DISK" mkpart cyangrid_root ext4 515MiB 100%
partprobe "$TARGET_DISK"
sleep 2

if [[ "$TARGET_DISK" == *"nvme"* || "$TARGET_DISK" == *"mmcblk"* ]]; then
  EFI_PART="${TARGET_DISK}p2"; ROOT_PART="${TARGET_DISK}p3"
else
  EFI_PART="${TARGET_DISK}2"; ROOT_PART="${TARGET_DISK}3"
fi

mkfs.vfat -F32 "$EFI_PART"
mkfs.ext4 -F -L cyangrid-root "$ROOT_PART"

MNT="/mnt/cyangrid-install"
mkdir -p "$MNT"
mount "$ROOT_PART" "$MNT"
mkdir -p "$MNT/boot/efi"
mount "$EFI_PART" "$MNT/boot/efi"

unsquashfs -f -d "$MNT" "$SQUASHFS"

ROOT_UUID="$(blkid -s UUID -o value "$ROOT_PART")"
EFI_UUID="$(blkid -s UUID -o value "$EFI_PART")"
cat > "$MNT/etc/fstab" <<EOF
UUID=${ROOT_UUID} / ext4 errors=remount-ro 0 1
UUID=${EFI_UUID} /boot/efi vfat umask=0077 0 1
EOF

for d in dev proc sys run; do mount --bind "/$d" "$MNT/$d"; done
chroot "$MNT" /bin/bash -c "
  set -e
  if [ -d /sys/firmware/efi ]; then
    grub-install --target=x86_64-efi --efi-directory=/boot/efi --bootloader-id=CyanGrid --recheck || true
  fi
  grub-install --target=i386-pc '${TARGET_DISK}' || true
  update-grub
"
for d in run sys proc dev; do umount -lf "$MNT/$d" || true; done
umount -lf "$MNT/boot/efi" "$MNT" || true

whiptail --title "Complete" --msgbox "CyanGrid OS installed on ${TARGET_DISK}. Remove USB and reboot." 9 58
