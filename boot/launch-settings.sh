#!/usr/bin/env bash
set -euo pipefail

CFG_FILE="${CYANGRID_CONFIG_PATH:-/etc/cyangrid/cyangrid-config.json}"
mkdir -p "$(dirname "$CFG_FILE")"

if [ ! -f "$CFG_FILE" ]; then
  cat > "$CFG_FILE" <<'EOF'
{
  "node_name": "",
  "node_role": "node",
  "cluster_token": "",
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

get_val() {
  python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d.get(sys.argv[2], sys.argv[3])
print(str(v).lower() if isinstance(v, bool) else v)
' "$CFG_FILE" "$1" "$2" 2>/dev/null || echo "$2"
}

set_val() {
  python3 -c '
import json, sys
path, key, val, kind = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
d = json.load(open(path))
if kind == "int":
    d[key] = int(val)
elif kind == "cap":
    d[key] = max(10, min(95, int(val)))
elif kind == "bool":
    d[key] = val.lower() in ("true", "1", "yes", "on")
else:
    d[key] = val
json.dump(d, open(path, "w"), indent=2)
' "$CFG_FILE" "$1" "$2" "$3"
}

if command -v whiptail >/dev/null 2>&1; then
  while true; do
    NAME="$(get_val node_name "$(hostname)")"
    CAP="$(get_val resource_cap_pct 90)"
    TPORT="$(get_val task_port 7421)"
    WPORT="$(get_val web_port 7422)"
    POLICY="$(get_val merge_policy mfs)"
    TOKEN="$(get_val cluster_token "")"
    IP_ADDR="$(hostname -I 2>/dev/null | awk '{print $1}')"
    IP_ADDR="${IP_ADDR:-127.0.0.1}"

    CHOICE="$(whiptail --title "CyanGrid Node Settings (${IP_ADDR})" \
      --menu "Use Arrow Keys + Enter:" 18 68 8 \
      "1" "Node Name            : ${NAME}" \
      "2" "Resource Cap (%)     : ${CAP}% (10-95%)" \
      "3" "Cluster Token        : ${TOKEN:-<open>}" \
      "4" "Task / Web Ports     : ${TPORT} / ${WPORT}" \
      "5" "Storage Merge Policy : ${POLICY}" \
      "6" "Restart CyanGrid Service" \
      "7" "Install to Hard Drive (cyangrid-install)" \
      "8" "Exit" \
      3>&1 1>&2 2>&3 || echo "8")"

    case "$CHOICE" in
      1) V="$(whiptail --inputbox "Node name:" 9 54 "$NAME" 3>&1 1>&2 2>&3 || echo "$NAME")"; set_val node_name "$V" str ;;
      2) V="$(whiptail --inputbox "Resource cap % (10-95):" 9 54 "$CAP" 3>&1 1>&2 2>&3 || echo "$CAP")"; set_val resource_cap_pct "$V" cap ;;
      3) V="$(whiptail --inputbox "Cluster security token (blank = open):" 9 58 "$TOKEN" 3>&1 1>&2 2>&3 || echo "$TOKEN")"; set_val cluster_token "$V" str ;;
      4)
        TP="$(whiptail --inputbox "Task port:" 9 50 "$TPORT" 3>&1 1>&2 2>&3 || echo "$TPORT")"
        WP="$(whiptail --inputbox "Web UI port:" 9 50 "$WPORT" 3>&1 1>&2 2>&3 || echo "$WPORT")"
        set_val task_port "$TP" int; set_val web_port "$WP" int ;;
      5)
        P="$(whiptail --radiolist "mergerfs policy:" 12 54 3 "mfs" "Most Free Space" ON "epmfs" "Existing Path MFS" OFF "ff" "First Found" OFF 3>&1 1>&2 2>&3 || echo "$POLICY")"
        set_val merge_policy "$P" str ;;
      6) systemctl restart cyangrid.service 2>/dev/null || true ;;
      7) /usr/local/bin/cyangrid-install || true ;;
      *) break ;;
    esac
  done
else
  echo "Edit $CFG_FILE or open http://127.0.0.1:7422/settings"
fi
