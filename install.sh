#!/usr/bin/env bash
set -euo pipefail

BIN_NAME="quilter"
INSTALL_PATH="/usr/local/bin/${BIN_NAME}"
SERVICE_PATH="/etc/systemd/system/${BIN_NAME}.service"
INSTALL_SERVICE=false

for arg in "$@"; do
  case "$arg" in
    --service)
      INSTALL_SERVICE=true
      ;;
    --help|-h)
      echo "Usage: ./install.sh [--service]"
      echo "  --service   Also install and enable a systemd service for background startup"
      exit 0
      ;;
  esac
done

echo "=== Project Quilter Installer ==="

# 1. Check for cargo / rustc
if ! command -v cargo >/dev/null 2>&1; then
  echo "[ERROR] cargo/Rust not found. Install Rust first: https://rustup.rs"
  exit 1
fi

# 2. Build release binary
echo "[1/3] Building release binary..."
cargo build --release

TARGET_BIN="target/release/${BIN_NAME}"
if [ ! -f "$TARGET_BIN" ]; then
  echo "[ERROR] Build failed: $TARGET_BIN not found."
  exit 1
fi

# 3. Install binary to /usr/local/bin
echo "[2/3] Installing to ${INSTALL_PATH}..."
sudo install -m 0755 "$TARGET_BIN" "$INSTALL_PATH"

# 4. Optional systemd service
if [ "$INSTALL_SERVICE" = true ]; then
  echo "[3/3] Installing systemd service at ${SERVICE_PATH}..."
  sudo tee "$SERVICE_PATH" >/dev/null <<EOF
[Unit]
Description=Project Quilter Cluster Compute Node
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=${INSTALL_PATH}
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
EOF

  sudo systemctl daemon-reload
  sudo systemctl enable --now "${BIN_NAME}.service"
  echo "Service ${BIN_NAME}.service started. View logs with: journalctl -u ${BIN_NAME} -f"
else
  echo "[3/3] Skipping systemd service (pass --service to enable auto-start)."
fi

echo ""
echo "========================================================"
echo "  QUILTER INSTALLED: Run '${BIN_NAME}' from anywhere"
echo "========================================================"
