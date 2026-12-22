#!/usr/bin/env bash
set -euo pipefail

APT_BASE_URL="${FLAMINGOO_APT_URL:-https://tushar-codespace.github.io/flamingoo}"
KEYRING_PATH="/etc/apt/keyrings/flamingoo.gpg"
LIST_PATH="/etc/apt/sources.list.d/flamingoo.list"
PKG_NAME="${FLAMINGOO_PKG:-flamingoo}"

if [ "$(id -u)" -ne 0 ]; then
    echo "Please run as root (e.g. curl -fsSL ${APT_BASE_URL}/install-apt.sh | sudo bash)" >&2
    exit 1
fi

command -v curl >/dev/null 2>&1 || { echo "curl is required" >&2; exit 1; }
command -v apt-get >/dev/null 2>&1 || { echo "apt-get is required (Debian/Ubuntu)" >&2; exit 1; }

echo "[flamingoo-apt] Installing repository signing key to ${KEYRING_PATH}..."
mkdir -p /etc/apt/keyrings /etc/apt/sources.list.d
curl -fsSL "${APT_BASE_URL}/flamingoo-archive-keyring.gpg" -o "$KEYRING_PATH"
chmod 0644 "$KEYRING_PATH"

echo "[flamingoo-apt] Configuring ${LIST_PATH}..."
echo "deb [signed-by=${KEYRING_PATH}] ${APT_BASE_URL} stable main" > "$LIST_PATH"

echo "[flamingoo-apt] Updating apt cache and installing ${PKG_NAME}..."
apt-get update
apt-get install -y "$PKG_NAME"

echo ""
echo "[flamingoo-apt] Installed successfully!"
echo "  Services: sudo systemctl status flamingood.service flamingoo-agent.service"
echo "  Health  : curl -fsS http://127.0.0.1:8080/api/v1/healthz"
echo "  Upgrade : sudo apt update && sudo apt upgrade"
