#!/usr/bin/env bash
set -euo pipefail

ACTION="${1:-}"
ARG1="${2:-}"
ARG2="${3:-}"

case "$ACTION" in
  format)
    DEV="$ARG1"
    LABEL="${ARG2:-cyangrid_disk}"
    if [[ ! "$DEV" =~ ^/dev/[a-zA-Z0-9_-]+$ ]]; then
      echo "Error: Invalid block device path: $DEV" >&2
      exit 1
    fi
    if mount | grep -q "^${DEV}[0-9]* "; then
      echo "Error: Device $DEV has mounted partitions. Unmount it first." >&2
      exit 1
    fi
    SAFE_LABEL="$(echo "$LABEL" | tr -cd '[:alnum:]_-' | cut -c1-16)"
    echo "Formatting $DEV as ext4 (label: $SAFE_LABEL)..."
    mkfs.ext4 -F -L "$SAFE_LABEL" "$DEV"
    mkdir -p "/mnt/disks/${SAFE_LABEL}"
    UUID="$(blkid -s UUID -o value "$DEV" || true)"
    if [ -n "$UUID" ]; then
      mount -o noatime,nofail "UUID=${UUID}" "/mnt/disks/${SAFE_LABEL}"
    else
      mount -o noatime,nofail "$DEV" "/mnt/disks/${SAFE_LABEL}"
    fi
    echo "Formatted and mounted $DEV at /mnt/disks/${SAFE_LABEL}"
    ;;

  evacuate)
    SRC_MOUNT="$ARG1"
    DEST_POOL="${ARG2:-/mnt/cyangrid/cluster}"
    if [ -z "$SRC_MOUNT" ] || [ ! -d "$SRC_MOUNT" ]; then
      echo "Error: Source mount path not found: $SRC_MOUNT" >&2
      exit 1
    fi
    if [ ! -d "$DEST_POOL" ]; then
      DEST_POOL="/mnt/cyangrid/pool"
    fi
    if [ "$SRC_MOUNT" = "$DEST_POOL" ]; then
      echo "Error: Source and destination cannot be identical." >&2
      exit 1
    fi
    echo "Evacuating files from $SRC_MOUNT -> $DEST_POOL..."
    rsync -aHAX --remove-source-files --exclude='snapraid.content*' --exclude='.cyangrid*' "${SRC_MOUNT}/" "${DEST_POOL}/"
    find "$SRC_MOUNT" -mindepth 1 -type d -empty -delete 2>/dev/null || true
    echo "Evacuation finished for $SRC_MOUNT. You can now remove it from the pool and unmount."
    ;;

  rebuild)
    DISK_NAME="${ARG1:-}"
    if [ ! -f /etc/snapraid.conf ]; then
      echo "Error: /etc/snapraid.conf not found on this node." >&2
      exit 1
    fi
    if [ -n "$DISK_NAME" ]; then
      if [[ ! "$DISK_NAME" =~ ^[a-zA-Z0-9_-]+$ ]]; then
        echo "Error: Invalid SnapRAID disk name: $DISK_NAME" >&2
        exit 1
      fi
      echo "Running SnapRAID fix for disk: $DISK_NAME..."
      snapraid fix -d "$DISK_NAME"
    else
      echo "Running SnapRAID fix for missing/corrupted files..."
      snapraid fix -m
    fi
    ;;

  balance)
    TARGET="${ARG1:-/mnt/cyangrid/pool}"
    if ! command -v mergerfs.balance >/dev/null 2>&1; then
      echo "Error: mergerfs.balance (mergerfs-tools) is not installed on this node." >&2
      exit 1
    fi
    if ! mountpoint -q "$TARGET"; then
      echo "Error: $TARGET is not a mounted mergerfs pool." >&2
      exit 1
    fi
    echo "Balancing mergerfs pool at $TARGET (this may take a while)..."
    nohup mergerfs.balance "$TARGET" >/var/log/cyangrid-balance.log 2>&1 &
    echo "Started mergerfs.balance in background (log: /var/log/cyangrid-balance.log)."
    ;;

  *)
    echo "Usage: cyangrid-drive-lifecycle <format|evacuate|rebuild|balance> [args...]" >&2
    exit 1
    ;;
esac
