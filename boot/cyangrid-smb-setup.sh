#!/usr/bin/env bash
set -euo pipefail

CLUSTER_MOUNT="/mnt/cyangrid/cluster"
mkdir -p "$CLUSTER_MOUNT/.RecycleBin"
chmod 0777 "$CLUSTER_MOUNT" "$CLUSTER_MOUNT/.RecycleBin" 2>/dev/null || true

if ! grep -q '^\[cluster\]' /etc/samba/smb.conf 2>/dev/null; then
  cat >> /etc/samba/smb.conf <<'EOF'

[cluster]
   comment = CyanGrid Unified Cluster NAS
   path = /mnt/cyangrid/cluster
   browseable = yes
   read only = no
   guest ok = yes
   create mask = 0664
   directory mask = 0775
   force user = root
   vfs objects = recycle
   recycle:repository = .RecycleBin/%U
   recycle:keeptree = yes
   recycle:versions = yes
   recycle:touch = yes
   recycle:exclude = *.tmp, *.temp, ~$*
EOF
fi

systemctl enable --now smbd nmbd 2>/dev/null || systemctl restart smbd 2>/dev/null || true
