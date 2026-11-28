#!/usr/bin/env bash
set -euo pipefail

if grep -qw "cyangrid.settings=1" /proc/cmdline; then
  /usr/local/bin/cyangrid-settings || true
fi

IP_ADDR="$(hostname -I 2>/dev/null | awk '{print $1}')"
IP_ADDR="${IP_ADDR:-127.0.0.1}"

clear
cat <<EOF
============================================================
  CyanGrid Cluster OS — Designed by Cyan Tech
============================================================
  Node IP       : ${IP_ADDR}
  Web Dashboard : http://${IP_ADDR}:7422
  Simple Config : http://${IP_ADDR}:7422/settings
  Settings Menu : Press Ctrl+Alt+S (or run: cyangrid-settings)
  Install to HD : Run: cyangrid-install
============================================================
EOF
