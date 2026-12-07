#!/usr/bin/env bash
set -euo pipefail

if ! command -v ethtool >/dev/null 2>&1; then
  exit 0
fi

for iface_path in /sys/class/net/en* /sys/class/net/eth*; do
  [ -e "$iface_path" ] || continue
  iface="$(basename "$iface_path")"
  ethtool -s "$iface" wol g 2>/dev/null || true
done
