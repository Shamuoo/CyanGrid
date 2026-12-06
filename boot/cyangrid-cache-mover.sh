#!/usr/bin/env bash
set -euo pipefail

CACHE_DIR="${CYANGRID_CACHE_DIR:-/mnt/cyangrid/cache}"
POOL_DIR="${CYANGRID_POOL_DIR:-/mnt/cyangrid/pool}"

if ! mountpoint -q "$POOL_DIR" || [ ! -d "$CACHE_DIR" ]; then
  exit 0
fi

if [ -z "$(ls -A "$CACHE_DIR" 2>/dev/null)" ]; then
  exit 0
fi

echo "[CyanGrid Cache Mover] Flushing ${CACHE_DIR} -> ${POOL_DIR}..."
rsync -aHAX --remove-source-files --exclude='.cyangrid*' "${CACHE_DIR}/" "${POOL_DIR}/"
find "$CACHE_DIR" -mindepth 1 -type d -empty -delete 2>/dev/null || true
echo "[CyanGrid Cache Mover] Done."
