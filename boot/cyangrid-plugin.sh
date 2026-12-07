#!/usr/bin/env bash
set -euo pipefail

ACTION="${1:-}"
ARG1="${2:-}"
PLUGIN_ROOT="/var/lib/cyangrid/plugins"
STATE_FILE="/etc/cyangrid/plugins.json"
CLUSTER_DIR="/mnt/cyangrid/cluster"
ARCH="$(dpkg --print-architecture 2>/dev/null || uname -m)"

mkdir -p "$PLUGIN_ROOT" /etc/cyangrid
[ -f "$STATE_FILE" ] || echo "[]" > "$STATE_FILE"

ensure_docker() {
  if [ "$ARCH" = "i386" ] || [ "$ARCH" = "i686" ]; then
    echo "Error: Docker-based plugins are not supported on 32-bit i386 nodes." >&2
    exit 1
  fi
  if ! command -v docker >/dev/null 2>&1; then
    echo "Installing docker.io and docker-compose-plugin..."
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq docker.io docker-compose-plugin
    systemctl enable --now docker
  fi
}

compose_up() {
  local dir="$1"
  cd "$dir"
  if docker compose version >/dev/null 2>&1; then
    docker compose up -d
  else
    docker-compose up -d
  fi
}

compose_down() {
  local dir="$1"
  if [ -f "$dir/docker-compose.yml" ] && command -v docker >/dev/null 2>&1; then
    cd "$dir"
    if docker compose version >/dev/null 2>&1; then
      docker compose down || true
    else
      docker-compose down || true
    fi
  fi
}

record_plugin() {
  python3 - "$STATE_FILE" "$1" "$2" "$3" "$4" "$5" "$6" <<'PY'
import json, sys
path, pid, name, ver, cat, port, cap = sys.argv[1:8]
try:
    data = json.load(open(path))
except Exception:
    data = []
data = [x for x in data if x.get("id") != pid]
data.append({
    "id": pid,
    "name": name,
    "version": ver,
    "category": cat,
    "port": int(port) if port.isdigit() else 0,
    "capability": cap,
    "status": "installed"
})
with open(path, "w") as f:
    json.dump(data, f, indent=2)
PY
}

remove_plugin_record() {
  python3 - "$STATE_FILE" "$1" <<'PY'
import json, sys
path, pid = sys.argv[1], sys.argv[2]
try:
    data = json.load(open(path))
except Exception:
    data = []
data = [x for x in data if x.get("id") != pid]
with open(path, "w") as f:
    json.dump(data, f, indent=2)
PY
}

case "$ACTION" in
  list)
    cat "$STATE_FILE"
    ;;

  install)
    PID="$ARG1"
    if [[ ! "$PID" =~ ^[a-zA-Z0-9_-]+$ ]]; then
      echo "Error: Invalid plugin ID." >&2
      exit 1
    fi
    PDIR="${PLUGIN_ROOT}/${PID}"
    mkdir -p "$PDIR/config" "$CLUSTER_DIR/media" "$CLUSTER_DIR/models" "$CLUSTER_DIR/sync" "$CLUSTER_DIR/captures"

    case "$PID" in
      arm-ripper)
        ensure_docker
        DEV_LINES=""
        for d in /dev/sr* /dev/sg*; do
          [ -e "$d" ] && DEV_LINES="${DEV_LINES}      - ${d}:${d}"$'\n'
        done
        if [ -z "$DEV_LINES" ]; then
          DEV_LINES="      - /dev/null:/dev/null"$'\n'
        fi
        mkdir -p "$PDIR/music" "$PDIR/logs" "$PDIR/raw" "$CLUSTER_DIR/media/ripped"
        cat > "$PDIR/docker-compose.yml" <<EOF
services:
  arm:
    image: automaticrippingmachine/automatic-ripping-machine:latest
    container_name: cyangrid-plugin-arm
    restart: unless-stopped
    privileged: true
    ports:
      - "8080:8080"
    environment:
      - ARM_UID=0
      - ARM_GID=0
    volumes:
      - ${PDIR}/config:/etc/arm/config
      - ${PDIR}/logs:/home/arm/logs
      - ${PDIR}/raw:/home/arm/media/raw
      - ${PDIR}/music:/home/arm/music
      - ${CLUSTER_DIR}/media/ripped:/home/arm/media/completed
    devices:
${DEV_LINES}
EOF
        compose_up "$PDIR"
        record_plugin "arm-ripper" "Automatic Ripping Machine (ARM)" "latest" "Media & Disc" "8080" "optical_ripper"
        echo "Installed Automatic Ripping Machine on $(hostname) (WebUI: :8080, output: ${CLUSTER_DIR}/media/ripped)."
        ;;

      jellyfin)
        ensure_docker
        DRI_BLOCK=""
        if [ -d /dev/dri ]; then
          DRI_BLOCK=$'    devices:\n      - /dev/dri:/dev/dri'
        fi
        cat > "$PDIR/docker-compose.yml" <<EOF
services:
  jellyfin:
    image: jellyfin/jellyfin:latest
    container_name: cyangrid-plugin-jellyfin
    restart: unless-stopped
    ports:
      - "8096:8096"
    volumes:
      - ${PDIR}/config:/config
      - ${PDIR}/cache:/cache
      - ${CLUSTER_DIR}/media:/media
${DRI_BLOCK}
EOF
        compose_up "$PDIR"
        record_plugin "jellyfin" "Jellyfin Media Server" "latest" "Media & Disc" "8096" "media_server"
        echo "Installed Jellyfin on $(hostname) (WebUI: :8096)."
        ;;

      v4l2-nvr)
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq
        apt-get install -y -qq --no-install-recommends v4l-utils ffmpeg
        cat > "$PDIR/list-inputs.sh" <<'EOF'
#!/usr/bin/env bash
v4l2-ctl --list-devices 2>/dev/null || ls -la /dev/video* 2>/dev/null || echo "No V4L2 capture devices found."
EOF
        chmod +x "$PDIR/list-inputs.sh"
        record_plugin "v4l2-nvr" "Capture & RF NVR Bridge (V4L2/FFmpeg)" "1.0.0" "Hardware & Capture" "0" "rf_nvr"
        echo "Installed V4L2/FFmpeg capture toolkit on $(hostname). Detected inputs:"
        "$PDIR/list-inputs.sh"
        ;;

      searxng)
        ensure_docker
        cat > "$PDIR/docker-compose.yml" <<EOF
services:
  searxng:
    image: searxng/searxng:latest
    container_name: cyangrid-plugin-searxng
    restart: unless-stopped
    ports:
      - "8085:8080"
    volumes:
      - ${PDIR}/config:/etc/searxng
EOF
        compose_up "$PDIR"
        record_plugin "searxng" "SearXNG Local Search Engine" "latest" "AI & Search" "8085" "local_search"
        echo "Installed SearXNG on $(hostname) (WebUI: :8085 — paste http://<ip>:8085/search?q= into Hardware Inventory)."
        ;;

      ollama)
        ensure_docker
        cat > "$PDIR/docker-compose.yml" <<EOF
services:
  ollama:
    image: ollama/ollama:latest
    container_name: cyangrid-plugin-ollama
    restart: unless-stopped
    ports:
      - "11434:11434"
    volumes:
      - ${CLUSTER_DIR}/models:/root/.ollama
EOF
        compose_up "$PDIR"
        record_plugin "ollama" "Ollama Local AI" "latest" "AI & Search" "11434" "local_ai"
        echo "Installed Ollama on $(hostname) (API: :11434)."
        ;;

      homeassistant)
        ensure_docker
        cat > "$PDIR/docker-compose.yml" <<EOF
services:
  homeassistant:
    image: ghcr.io/home-assistant/home-assistant:stable
    container_name: cyangrid-plugin-homeassistant
    restart: unless-stopped
    network_mode: host
    volumes:
      - ${PDIR}/config:/config
      - /etc/localtime:/etc/localtime:ro
EOF
        compose_up "$PDIR"
        record_plugin "homeassistant" "Home Assistant" "stable" "Smart Home & Sync" "8123" "smart_home"
        echo "Installed Home Assistant on $(hostname) (WebUI: :8123)."
        ;;

      syncthing)
        ensure_docker
        cat > "$PDIR/docker-compose.yml" <<EOF
services:
  syncthing:
    image: lscr.io/linuxserver/syncthing:latest
    container_name: cyangrid-plugin-syncthing
    restart: unless-stopped
    ports:
      - "8384:8384"
      - "22000:22000/tcp"
      - "22000:22000/udp"
    volumes:
      - ${PDIR}/config:/config
      - ${CLUSTER_DIR}/sync:/data
EOF
        compose_up "$PDIR"
        record_plugin "syncthing" "Syncthing File Sync" "latest" "Smart Home & Sync" "8384" "file_sync"
        echo "Installed Syncthing on $(hostname) (WebUI: :8384)."
        ;;

      usbip-host)
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq
        apt-get install -y -qq --no-install-recommends usbip || true
        modprobe usbip-core 2>/dev/null || true
        modprobe usbip-host 2>/dev/null || true
        nohup usbipd -D >/dev/null 2>&1 || true
        record_plugin "usbip-host" "USB/IP Hardware Sharer" "1.0.0" "Hardware & Capture" "3240" "usbip_host"
        echo "Installed and started USB/IP host daemon on $(hostname)."
        ;;

      *)
        echo "Error: Unknown App Store plugin ID: $PID" >&2
        exit 1
        ;;
    esac
    ;;

  install-url)
    URL="$ARG1"
    if [[ ! "$URL" =~ ^https?:// ]]; then
      echo "Error: Custom plugin URL must start with http:// or https://" >&2
      exit 1
    fi
    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT
    echo "Downloading custom plugin bundle from $URL..."
    curl -fsSL "$URL" -o "${TMP_DIR}/bundle.tar.gz"
    tar -xzf "${TMP_DIR}/bundle.tar.gz" -C "$TMP_DIR"

    MANIFEST="$(find "$TMP_DIR" -maxdepth 2 -name 'plugin.json' | head -n 1)"
    if [ -z "$MANIFEST" ]; then
      echo "Error: Bundle is missing plugin.json" >&2
      exit 1
    fi
    BUNDLE_DIR="$(dirname "$MANIFEST")"

    read -r PID PNAME PVER PCAT PPORT PCAP < <(python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
print(
    d.get("id", "custom-plugin"),
    d.get("name", "Custom Plugin").replace(" ", "_"),
    d.get("version", "1.0.0"),
    d.get("category", "Custom").replace(" ", "_"),
    d.get("port", 0),
    d.get("capability", "custom")
)
' "$MANIFEST")

    PDIR="${PLUGIN_ROOT}/${PID}"
    rm -rf "$PDIR"
    mkdir -p "$PDIR"
    cp -a "${BUNDLE_DIR}/." "$PDIR/"
    if [ -f "$PDIR/install.sh" ]; then
      chmod +x "$PDIR/install.sh"
      (cd "$PDIR" && ./install.sh)
    elif [ -f "$PDIR/docker-compose.yml" ]; then
      ensure_docker
      compose_up "$PDIR"
    fi
    record_plugin "$PID" "${PNAME//_/ }" "$PVER" "${PCAT//_/ }" "$PPORT" "$PCAP"
    echo "Installed custom plugin '${PID}' on $(hostname)."
    ;;

  uninstall)
    PID="$ARG1"
    if [[ ! "$PID" =~ ^[a-zA-Z0-9_-]+$ ]]; then
      echo "Error: Invalid plugin ID." >&2
      exit 1
    fi
    PDIR="${PLUGIN_ROOT}/${PID}"
    if [ -f "$PDIR/uninstall.sh" ]; then
      chmod +x "$PDIR/uninstall.sh"
      (cd "$PDIR" && ./uninstall.sh) || true
    fi
    compose_down "$PDIR"
    remove_plugin_record "$PID"
    echo "Uninstalled plugin '${PID}' from $(hostname) (config preserved in ${PDIR})."
    ;;

  *)
    echo "Usage: cyangrid-plugin <list|install <id>|install-url <url>|uninstall <id>>" >&2
    exit 1
    ;;
esac
