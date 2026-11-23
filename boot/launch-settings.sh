#!/usr/bin/env bash
set -euo pipefail

CFG_FILE="${CYANGRID_CONFIG_PATH:-/etc/cyangrid/cyangrid-config.json}"
mkdir -p "$(dirname "$CFG_FILE")"

if [ ! -f "$CFG_FILE" ]; then
  cat > "$CFG_FILE" <<'EOF'
{
  "resource_cap_pct": 90,
  "task_port": 7421,
  "web_port": 7422,
  "default_cpu_end": 10000000,
  "auto_install_rust": true,
  "hotkey_combo": "Ctrl+Alt+S (or F2)"
}
EOF
fi

CURRENT_CAP="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("resource_cap_pct", 90))' "$CFG_FILE" 2>/dev/null || echo 90)"

if command -v whiptail >/dev/null 2>&1; then
  NEW_CAP="$(whiptail --title "CyanGrid Boot Settings" --inputbox "Set system resource allocation cap (10-95%, default 90%):" 10 60 "$CURRENT_CAP" 3>&1 1>&2 2>&3 || echo "$CURRENT_CAP")"
  python3 -c '
import json, sys
p, cap = sys.argv[1], max(10, min(95, int(sys.argv[2])))
d = json.load(open(p))
d["resource_cap_pct"] = cap
json.dump(d, open(p, "w"), indent=2)
' "$CFG_FILE" "$NEW_CAP"
  whiptail --title "CyanGrid Settings Saved" --msgbox "Saved resource cap: ${NEW_CAP}%\nWeb Dashboard: http://localhost:7422" 9 50
else
  echo "=== CyanGrid Boot Settings (Current Resource Cap: ${CURRENT_CAP}%) ==="
  read -r -p "New resource cap % [10-95, Enter to keep ${CURRENT_CAP}]: " INPUT_CAP
  NEW_CAP="${INPUT_CAP:-$CURRENT_CAP}"
  python3 -c '
import json, sys
p, cap = sys.argv[1], max(10, min(95, int(sys.argv[2])))
d = json.load(open(p))
d["resource_cap_pct"] = cap
json.dump(d, open(p, "w"), indent=2)
' "$CFG_FILE" "$NEW_CAP"
  echo "Saved resource_cap_pct=${NEW_CAP}% to $CFG_FILE"
fi
