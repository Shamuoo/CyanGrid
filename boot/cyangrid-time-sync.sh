#!/usr/bin/env bash
set -euo pipefail

# Enable NTP via systemd-timesyncd if available
timedatectl set-ntp true 2>/dev/null || true
systemctl restart systemd-timesyncd 2>/dev/null || true

YEAR="$(date +%Y)"
if [ "$YEAR" -ge 2025 ]; then
  exit 0
fi

echo "[CyanGrid Time] System clock is behind (${YEAR}, likely dead CMOS battery). Syncing via HTTP Date..."
HTTP_DATE="$(curl -fsSI --max-time 8 http://deb.debian.org/debian/ 2>/dev/null | awk -F': ' 'tolower($1)=="date"{print $2; exit}' | tr -d '\r' || true)"

if [ -n "$HTTP_DATE" ]; then
  date -u -s "$HTTP_DATE" >/dev/null 2>&1 || true
  hwclock --systohc 2>/dev/null || true
  echo "[CyanGrid Time] Clock synced to: $(date -u)"
else
  echo "[CyanGrid Time] Could not reach network time yet; will retry via NTP."
fi
