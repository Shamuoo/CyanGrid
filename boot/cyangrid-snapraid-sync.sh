#!/usr/bin/env bash
set -euo pipefail

MAX_DELETES="${CYANGRID_SNAPRAID_MAX_DELETES:-50}"

if [ ! -f /etc/snapraid.conf ]; then
  exit 0
fi

DIFF_OUT="$(snapraid diff 2>&1 || true)"
DELETED="$(echo "$DIFF_OUT" | awk '/removed/ {print $1}' | head -n 1)"
DELETED="${DELETED:-0}"

if [ "$DELETED" -gt "$MAX_DELETES" ]; then
  echo "[CyanGrid SnapRAID GUARD] ABORTED: ${DELETED} deleted files exceed limit (${MAX_DELETES}). Check for a missing or failing drive!" >&2
  exit 1
fi

snapraid sync
snapraid scrub -p 8 -o 7
