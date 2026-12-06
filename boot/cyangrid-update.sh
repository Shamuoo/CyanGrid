#!/usr/bin/env bash
set -euo pipefail

CFG_FILE="${CYANGRID_CONFIG_PATH:-/etc/cyangrid/cyangrid-config.json}"
ARCH="$(dpkg --print-architecture 2>/dev/null || uname -m)"
case "$ARCH" in
  x86_64) ARCH="amd64" ;;
  i686|i386) ARCH="i386" ;;
  aarch64) ARCH="arm64" ;;
esac

# Read github_repo (e.g. "owner/CyanGrid") and optional github_token from config
read -r GH_REPO GH_TOKEN WEB_PORT < <(python3 -c '
import json, sys
try:
    d = json.load(open(sys.argv[1]))
    print(d.get("github_repo", ""), d.get("github_token", ""), d.get("web_port", 7422))
except Exception:
    print("", "", 7422)
' "$CFG_FILE")

if [ -z "$GH_REPO" ]; then
  echo "Error: Set github_repo (e.g. \"YourUser/CyanGrid\") in $CFG_FILE first."
  exit 1
fi

AUTH_ARGS=()
if [ -n "$GH_TOKEN" ]; then
  AUTH_ARGS=(-H "Authorization: Bearer ${GH_TOKEN}")
fi

ASSET_NAME="cyangrid-update-${ARCH}.tar.gz"
API_URL="https://api.github.com/repos/${GH_REPO}/releases/latest"

echo "[CyanGrid Update] Checking ${GH_REPO} for ${ASSET_NAME}..."
RELEASE_JSON="$(curl -fsSL -H "Accept: application/vnd.github+json" "${AUTH_ARGS[@]}" "$API_URL")"

read -r TAG ASSET_ID < <(echo "$RELEASE_JSON" | python3 -c '
import json, sys
d = json.load(sys.stdin)
tag = d.get("tag_name", "unknown")
target = sys.argv[1]
aid = ""
for a in d.get("assets", []):
    if a.get("name") == target:
        aid = str(a.get("id", ""))
        break
print(tag, aid)
' "$ASSET_NAME")

if [ -z "$ASSET_ID" ]; then
  echo "Error: Asset ${ASSET_NAME} not found in release ${TAG}."
  exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "[CyanGrid Update] Downloading ${ASSET_NAME} (${TAG})..."
curl -fsSL -L \
  -H "Accept: application/octet-stream" \
  "${AUTH_ARGS[@]}" \
  -o "${TMP_DIR}/${ASSET_NAME}" \
  "https://api.github.com/repos/${GH_REPO}/releases/assets/${ASSET_ID}"

tar -xzf "${TMP_DIR}/${ASSET_NAME}" -C "$TMP_DIR"

# Atomic swap with backup
if [ -f /usr/local/bin/cyangrid ]; then
  cp /usr/local/bin/cyangrid /usr/local/bin/cyangrid.bak
fi

install -m 0755 "${TMP_DIR}/cyangrid" /usr/local/bin/cyangrid
for script in cyangrid-cluster-storage cyangrid-run cyangrid-settings cyangrid-automount cyangrid-snapraid-sync cyangrid-update; do
  if [ -f "${TMP_DIR}/${script}" ]; then
    install -m 0755 "${TMP_DIR}/${script}" "/usr/local/bin/${script}"
  fi
done

echo "[CyanGrid Update] Restarting cyangrid service..."
systemctl restart cyangrid.service || true
sleep 3

# Health check + auto-rollback
if curl -fsS "http://127.0.0.1:${WEB_PORT}/api/status" >/dev/null 2>&1; then
  rm -f /usr/local/bin/cyangrid.bak
  echo "[CyanGrid Update] Success! Running ${TAG}."
else
  echo "[CyanGrid Update] Health check failed — rolling back!"
  if [ -f /usr/local/bin/cyangrid.bak ]; then
    mv /usr/local/bin/cyangrid.bak /usr/local/bin/cyangrid
    systemctl restart cyangrid.service || true
  fi
  exit 1
fi
