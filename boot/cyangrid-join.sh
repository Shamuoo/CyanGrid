#!/usr/bin/env bash
set -euo pipefail

if [ $# -lt 1 ]; then
  echo "Usage: sudo cyangrid-join <coordinator-ip> [cluster_token]"
  echo "Example: sudo cyangrid-join 192.168.1.20 my-secret-token"
  exit 1
fi

COORD_IP="${1%%:*}"
TOKEN="${2:-}"
CFG_FILE="${CYANGRID_CONFIG_PATH:-/etc/cyangrid/cyangrid-config.json}"
WEB_PORT="${CYANGRID_WEB_PORT:-7422}"

mkdir -p "$(dirname "$CFG_FILE")"

# Update cluster_token in local config if provided
python3 -c '
import json, os, sys
cfg_path, token = sys.argv[1], sys.argv[2]
data = {}
if os.path.exists(cfg_path):
    try:
        data = json.load(open(cfg_path))
    except Exception:
        data = {}
if token:
    data["cluster_token"] = token
with open(cfg_path, "w") as f:
    json.dump(data, f, indent=2)
' "$CFG_FILE" "$TOKEN"

echo "[CyanGrid Join] Restarting local cyangrid service..."
systemctl restart cyangrid.service 2>/dev/null || true
sleep 2

LOCAL_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
TASK_PORT="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("task_port", 7421))' "$CFG_FILE" 2>/dev/null || echo 7421)"

echo "[CyanGrid Join] Linking ${LOCAL_IP}:${TASK_PORT} -> Coordinator ${COORD_IP}:${WEB_PORT}..."
curl -fsS -X POST "http://${COORD_IP}:${WEB_PORT}/api/link" -d "${LOCAL_IP}:${TASK_PORT}"
echo ""
echo "[CyanGrid Join] Linking Coordinator ${COORD_IP}:${TASK_PORT} -> Local..."
curl -fsS -X POST "http://127.0.0.1:${WEB_PORT}/api/link" -d "${COORD_IP}:${TASK_PORT}" || true
echo ""
echo "[CyanGrid Join] Done! Open http://${COORD_IP}:${WEB_PORT} to see this node."
