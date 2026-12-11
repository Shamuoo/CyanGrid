#!/usr/bin/env bash
set -euo pipefail

CFG_FILE="${CYANGRID_CONFIG_PATH:-/etc/cyangrid/cyangrid-config.json}"
VER_FILE="/var/lib/cyangrid/version"
mkdir -p /var/lib/cyangrid

# Sync clock first so vintage PCs with dead CMOS batteries pass HTTPS/TLS
if [ -x /usr/local/bin/cyangrid-time-sync ]; then
  /usr/local/bin/cyangrid-time-sync || true
fi

ARCH="$(dpkg --print-architecture 2>/dev/null || uname -m)"
case "$ARCH" in
  x86_64) ARCH="amd64" ;;
  i686|i386) ARCH="i386" ;;
  aarch64) ARCH="arm64" ;;
esac

read -r GH_REPO GH_TOKEN WEB_PORT < <(python3 -c '
import json, sys
try:
    d = json.load(open(sys.argv[1]))
    repo = d.get("github_repo", "").strip() or "Shamuoo/CyanGrid"
    print(repo, d.get("github_token", ""), d.get("web_port", 7422))
except Exception:
    print("Shamuoo/CyanGrid", "", 7422)
' "$CFG_FILE")

AUTH_ARGS=()
if [ -n "$GH_TOKEN" ]; then
  AUTH_ARGS=(-H "Authorization: Bearer ${GH_TOKEN}")
fi

ASSET_NAME="cyangrid-update-${ARCH}.tar.gz"
API_URL="https://api.github.com/repos/${GH_REPO}/releases/latest"

RELEASE_JSON="$(curl -fsSL -H "Accept: application/vnd.github+json" "${AUTH_ARGS[@]}" "$API_URL")"

read -r TAG ASSET_ID < <(echo "$RELEASE_JSON" | python3 -c '
import json, sys
d = json.load(sys.stdin)
tag = d.get("tag_name", "")
target = sys.argv[1]
aid = ""
for a in d.get("assets", []):
    if a.get("name") == target:
        aid = str(a.get("id", ""))
        break
print(tag, aid)
' "$ASSET_NAME")

if [ -z "$TAG" ] || [ -z "$ASSET_ID" ]; then
  echo "[CyanGrid Update] Release ${TAG:-unknown} does not have ${ASSET_NAME} yet; skipping."
  exit 0
fi

CURRENT_TAG="$(cat "$VER_FILE" 2>/dev/null || echo "")"
if [ "$TAG" = "$CURRENT_TAG" ] && [ "${1:-}" != "--force" ]; then
  echo "[CyanGrid Update] Already up to date (${CURRENT_TAG})."
  exit 0
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "[CyanGrid Update] Updating ${CURRENT_TAG:-none} -> ${TAG} (${ASSET_NAME})..."
curl -fsSL -L \
  -H "Accept: application/octet-stream" \
  "${AUTH_ARGS[@]}" \
  -o "${TMP_DIR}/${ASSET_NAME}" \
  "https://api.github.com/repos/${GH_REPO}/releases/assets/${ASSET_ID}"

tar -xzf "${TMP_DIR}/${ASSET_NAME}" -C "$TMP_DIR"

if [ -f /usr/local/bin/cyangrid ]; then
  cp /usr/local/bin/cyangrid /usr/local/bin/cyangrid.bak
fi

install -m 0755 "${TMP_DIR}/cyangrid" /usr/local/bin/cyangrid
for script in \
  cyangrid-cluster-storage \
  cyangrid-run \
  cyangrid-settings \
  cyangrid-join \
  cyangrid-automount \
  cyangrid-snapraid-sync \
  cyangrid-smb-setup \
  cyangrid-cache-mover \
  cyangrid-time-sync \
  cyangrid-docker-deploy \
  cyangrid-wol-enable \
  cyangrid-drive-lifecycle \
  cyangrid-hw-probe \
  cyangrid-plugin \
  cyangrid-update
do
  if [ -f "${TMP_DIR}/${script}" ]; then
    install -m 0755 "${TMP_DIR}/${script}" "/usr/local/bin/${script}"
  fi
done

systemctl restart cyangrid.service || true
sleep 3

if curl -fsS "http://127.0.0.1:${WEB_PORT}/api/status" >/dev/null 2>&1; then
  rm -f /usr/local/bin/cyangrid.bak
  echo "$TAG" > "$VER_FILE"
  echo "[CyanGrid Update] Success! Now running ${TAG}."
else
  echo "[CyanGrid Update] Health check failed — rolling back!"
  if [ -f /usr/local/bin/cyangrid.bak ]; then
    mv /usr/local/bin/cyangrid.bak /usr/local/bin/cyangrid
    systemctl restart cyangrid.service || true
  fi
  exit 1
fi
