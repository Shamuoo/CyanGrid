#!/usr/bin/env bash
set -euo pipefail

TEMPLATE="${1:-}"
ARCH="$(uname -m)"

if [ "$ARCH" = "i686" ] || [ "$ARCH" = "i386" ]; then
  echo "Error: Docker templates are disabled on 32-bit i386 nodes."
  exit 1
fi

if [ -z "$TEMPLATE" ]; then
  echo "Usage: cyangrid-docker-deploy <jellyfin|homeassistant|ollama|syncthing>"
  exit 1
fi

# Install Docker on demand if missing
if ! command -v docker >/dev/null 2>&1; then
  echo "Installing docker.io and docker-compose-plugin..."
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq docker.io docker-compose-plugin
  systemctl enable --now docker
fi

STACK_DIR="/var/lib/cyangrid/docker/${TEMPLATE}"
CLUSTER_DIR="/mnt/cyangrid/cluster"
mkdir -p "$STACK_DIR/config" "$CLUSTER_DIR/media" "$CLUSTER_DIR/models" "$CLUSTER_DIR/sync"

case "$TEMPLATE" in
  jellyfin)
    cat > "$STACK_DIR/docker-compose.yml" <<EOF
services:
  jellyfin:
    image: jellyfin/jellyfin:latest
    container_name: cyangrid-jellyfin
    restart: unless-stopped
    ports:
      - "8096:8096"
    volumes:
      - ${STACK_DIR}/config:/config
      - ${STACK_DIR}/cache:/cache
      - ${CLUSTER_DIR}/media:/media
EOF
    ;;

  homeassistant)
    cat > "$STACK_DIR/docker-compose.yml" <<EOF
services:
  homeassistant:
    image: ghcr.io/home-assistant/home-assistant:stable
    container_name: cyangrid-homeassistant
    restart: unless-stopped
    network_mode: host
    volumes:
      - ${STACK_DIR}/config:/config
      - /etc/localtime:/etc/localtime:ro
EOF
    ;;

  ollama)
    cat > "$STACK_DIR/docker-compose.yml" <<EOF
services:
  ollama:
    image: ollama/ollama:latest
    container_name: cyangrid-ollama
    restart: unless-stopped
    ports:
      - "11434:11434"
    volumes:
      - ${CLUSTER_DIR}/models:/root/.ollama
EOF
    ;;

  syncthing)
    cat > "$STACK_DIR/docker-compose.yml" <<EOF
services:
  syncthing:
    image: lscr.io/linuxserver/syncthing:latest
    container_name: cyangrid-syncthing
    restart: unless-stopped
    ports:
      - "8384:8384"
      - "22000:22000/tcp"
      - "22000:22000/udp"
    volumes:
      - ${STACK_DIR}/config:/config
      - ${CLUSTER_DIR}/sync:/data
EOF
    ;;

  *)
    echo "Unknown template: $TEMPLATE"
    exit 1
    ;;
esac

cd "$STACK_DIR"
if docker compose version >/dev/null 2>&1; then
  docker compose up -d
else
  docker-compose up -d
fi

echo "Deployed ${TEMPLATE} successfully on $(hostname) (config: ${STACK_DIR})."
