#!/usr/bin/env bash
set -euo pipefail

LOCAL_POOL="${LOCAL_POOL:-/mnt/cyangrid/pool}"
PEERS_DIR="/mnt/cyangrid/peers"
CLUSTER_MOUNT="/mnt/cyangrid/cluster"
WEB_PORT="${CYANGRID_WEB_PORT:-7422}"

mkdir -p "$LOCAL_POOL" "$PEERS_DIR" "$CLUSTER_MOUNT"

EXPORT_LINE="${LOCAL_POOL} *(rw,sync,no_subtree_check,no_root_squash,fsid=100)"
if ! grep -Fq "$LOCAL_POOL" /etc/exports 2>/dev/null; then
  echo "$EXPORT_LINE" >> /etc/exports
  exportfs -ra 2>/dev/null || true
fi

LAST_BRANCHES=""

while true; do
  PEER_ENTRIES="$(curl -fsS "http://127.0.0.1:${WEB_PORT}/api/status" 2>/dev/null | python3 -c '
import json, sys
try:
    data = json.load(sys.stdin)
    for p in data.get("peers", []):
        ip = p.get("addr", "").split(":")[0]
        nid = "".join(c if c.isalnum() or c in "-_" else "_" for c in p.get("node_id", "peer"))
        if ip and ip != "127.0.0.1":
            print(f"{nid} {ip}")
except Exception:
    pass
' || true)"

  BRANCHES="$LOCAL_POOL"
  while read -r NID IP; do
    [ -z "${NID:-}" ] && continue
    MNT="${PEERS_DIR}/${NID}"
    mkdir -p "$MNT"
    if ! mountpoint -q "$MNT"; then
      mount -t nfs -o soft,timeo=15,retrans=2 "${IP}:${LOCAL_POOL}" "$MNT" 2>/dev/null || true
    fi
    if mountpoint -q "$MNT"; then
      BRANCHES="${BRANCHES}:${MNT}"
    fi
  done <<< "$PEER_ENTRIES"

  if [ "$BRANCHES" != "$LAST_BRANCHES" ]; then
    fusermount3 -u "$CLUSTER_MOUNT" 2>/dev/null || true
    mergerfs -o "category.create=mfs,allow_other,use_ino" "$BRANCHES" "$CLUSTER_MOUNT" 2>/dev/null || true
    LAST_BRANCHES="$BRANCHES"
  fi

  sleep 10
done
