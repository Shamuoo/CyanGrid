#!/usr/bin/env bash
set -euo pipefail

mkdir -p /mnt/disks

while read -r DEV FSTYPE UUID LABEL MOUNTPOINT; do
  [ -z "${DEV:-}" ] && continue
  [ -n "${MOUNTPOINT:-}" ] && continue
  [ -z "${UUID:-}" ] && continue

  case "$FSTYPE" in
    ext4|ext3|xfs|btrfs|ntfs|exfat) ;;
    *) continue ;;
  esac

  SAFE_NAME="${LABEL:-$UUID}"
  SAFE_NAME="$(echo "$SAFE_NAME" | tr -cd '[:alnum:]_-')"
  TARGET="/mnt/disks/${SAFE_NAME}"
  mkdir -p "$TARGET"

  if ! mountpoint -q "$TARGET"; then
    mount -o noatime,nofail "UUID=${UUID}" "$TARGET" 2>/dev/null || true
  fi
done < <(lsblk -rnpo NAME,FSTYPE,UUID,LABEL,MOUNTPOINT | awk '$2 != "" && $5 == ""')
