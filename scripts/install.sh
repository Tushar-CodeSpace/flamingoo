#!/usr/bin/env bash
set -euo pipefail

# One-line installer and updater for flamingoo on Debian/Ubuntu Linux.
# Downloads verified .deb packages from GitHub Releases (or uses --local-dir),
# configures a free local port when 8080 is already occupied, and verifies health.

REPO="Tushar-CodeSpace/flamingoo"
ROLE="all"
VERSION="${FLAMINGOO_VERSION:-latest}"
REQ_PORT=""
LOCAL_DIR=""

usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --role <all|controller|worker>  Component to install (default: all)
  --version <tag|latest>          Release tag such as v0.1.2 (default: latest)
  --port <port>                   Controller port on 127.0.0.1 (default: auto, prefers 8080)
  --local-dir <dir>               Install .deb files from a local directory (offline/dev)
  -h, --help                      Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --role)
            ROLE="${2:-}"
            shift 2
            ;;
        --version)
            VERSION="${2:-}"
            shift 2
            ;;
        --port)
            REQ_PORT="${2:-}"
            shift 2
            ;;
        --local-dir)
            LOCAL_DIR="${2:-}"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

case "$ROLE" in
    all|controller|worker) ;;
    *)
        echo "Error: invalid --role '$ROLE' (expected all, controller, or worker)" >&2
        exit 1
        ;;
esac

if [ "$(id -u)" -ne 0 ]; then
    echo "Please run as root (for example: curl -fsSL https://raw.githubusercontent.com/${REPO}/main/scripts/install.sh | sudo bash)" >&2
    exit 1
fi

command -v apt-get >/dev/null 2>&1 || { echo "Error: apt-get is required (Debian/Ubuntu)" >&2; exit 1; }
command -v dpkg >/dev/null 2>&1 || { echo "Error: dpkg is required" >&2; exit 1; }

ARCH="$(dpkg --print-architecture)"
case "$ARCH" in
    amd64|arm64) ;;
    *)
        echo "Error: unsupported architecture '${ARCH}' (supported: amd64, arm64)" >&2
        exit 1
        ;;
esac

is_flamingoo_listening() {
    local port="$1"
    curl -fsS --max-time 2 "http://127.0.0.1:${port}/api/v1/healthz" 2>/dev/null \
        | grep -q '"status":"ok"'
}

is_port_free() {
    local port="$1"
    if command -v ss >/dev/null 2>&1; then
        ! ss -H -tln "sport = :${port}" 2>/dev/null | grep -q .
    elif command -v python3 >/dev/null 2>&1; then
        python3 - "$port" <<'PY'
import socket, sys
port = int(sys.argv[1])
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
try:
    s.bind(("127.0.0.1", port))
except OSError:
    sys.exit(1)
finally:
    s.close()
PY
    else
        return 0
    fi
}

choose_controller_port() {
    if [ -n "$REQ_PORT" ]; then
        echo "$REQ_PORT"
        return 0
    fi
    if [ -f /etc/flamingoo/flamingood.toml ]; then
        local existing_port
        existing_port="$(sed -n 's/^bind_addr *= *"[^"]*:\([0-9][0-9]*\)".*/\1/p' /etc/flamingoo/flamingood.toml | head -n1)"
        if [ -n "$existing_port" ] && (is_flamingoo_listening "$existing_port" || is_port_free "$existing_port"); then
            echo "$existing_port"
            return 0
        fi
    fi
    for p in 8080 8085 8086 8087 8088 8089 8090 8484 8787; do
        if is_flamingoo_listening "$p" || is_port_free "$p"; then
            echo "$p"
            return 0
        fi
    done
    echo "8080"
}

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

if [ -n "$LOCAL_DIR" ]; then
    DEB_DIR="$LOCAL_DIR"
    echo "[flamingoo] Installing from local directory: ${DEB_DIR}"
else
    command -v curl >/dev/null 2>&1 || { echo "Error: curl is required" >&2; exit 1; }
    if [ "$VERSION" = "latest" ]; then
        TAG="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
            | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n1)"
        if [ -z "$TAG" ]; then
            echo "Error: failed to determine latest release tag from GitHub" >&2
            exit 1
        fi
    else
        TAG="$VERSION"
    fi
    VER="${TAG#v}"
    BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
    DEB_DIR="$TMP_DIR"
    echo "[flamingoo] Downloading release ${TAG} (${ARCH})..."

    download_file() {
        local name="$1"
        curl -fsSL "${BASE_URL}/${name}" -o "${DEB_DIR}/${name}"
    }

    if [ "$ROLE" = "all" ] || [ "$ROLE" = "controller" ]; then
        if curl -fsSLI "${BASE_URL}/flamingood_${VER}_${ARCH}.deb" >/dev/null 2>&1; then
            download_file "flamingood_${VER}_${ARCH}.deb"
        else
            download_file "flamingood_${VER}-1_${ARCH}.deb"
        fi
    fi
    if [ "$ROLE" = "all" ] || [ "$ROLE" = "worker" ]; then
        if curl -fsSLI "${BASE_URL}/flamingoo-cli_${VER}_${ARCH}.deb" >/dev/null 2>&1; then
            download_file "flamingoo-cli_${VER}_${ARCH}.deb"
        else
            download_file "flamingoo-cli_${VER}-1_${ARCH}.deb"
        fi
    fi
    if [ "$ROLE" = "all" ]; then
        if curl -fsSLI "${BASE_URL}/flamingoo_${VER}_all.deb" >/dev/null 2>&1; then
            download_file "flamingoo_${VER}_all.deb"
        else
            download_file "flamingoo_${VER}-1_all.deb"
        fi
    fi

    if curl -fsSL "${BASE_URL}/SHA256SUMS" -o "${DEB_DIR}/SHA256SUMS" 2>/dev/null; then
        echo "[flamingoo] Verifying SHA256SUMS..."
        (
            cd "$DEB_DIR"
            sha256sum --ignore-missing -c SHA256SUMS
        )
    fi
fi

# Resolve package files to install
PKGS=()
shopt -s nullglob
case "$ROLE" in
    all)
        PKGS=("${DEB_DIR}"/flamingood_*_"${ARCH}".deb "${DEB_DIR}"/flamingoo-cli_*_"${ARCH}".deb "${DEB_DIR}"/flamingoo_*_all.deb)
        ;;
    controller)
        PKGS=("${DEB_DIR}"/flamingood_*_"${ARCH}".deb)
        ;;
    worker)
        PKGS=("${DEB_DIR}"/flamingoo-cli_*_"${ARCH}".deb)
        ;;
esac
shopt -u nullglob

if [ "${#PKGS[@]}" -eq 0 ]; then
    echo "Error: no matching .deb packages found in ${DEB_DIR} for role '${ROLE}' (${ARCH})" >&2
    exit 1
fi

echo "[flamingoo] Installing packages via apt-get..."
apt-get install -y --reinstall "${PKGS[@]}"

# Ensure config ownership even when upgrading over an older package revision.
if [ "$ROLE" = "all" ] || [ "$ROLE" = "controller" ]; then
    if [ -f /etc/flamingoo/flamingood.toml ]; then
        chown root:flamingoo /etc/flamingoo/flamingood.toml
        chmod 0640 /etc/flamingoo/flamingood.toml
    fi
fi
if [ "$ROLE" = "all" ] || [ "$ROLE" = "worker" ]; then
    if [ -f /etc/flamingoo-worker/agent.toml ]; then
        chown root:flamingoo-worker /etc/flamingoo-worker/agent.toml
        chmod 0640 /etc/flamingoo-worker/agent.toml
    fi
fi

SELECTED_PORT=""
if [ "$ROLE" = "all" ] || [ "$ROLE" = "controller" ]; then
    SELECTED_PORT="$(choose_controller_port)"
    if [ -f /etc/flamingoo/flamingood.toml ]; then
        CURRENT_BIND="$(sed -n 's/^bind_addr *= *"\([^"]*\)".*/\1/p' /etc/flamingoo/flamingood.toml | head -n1)"
        TARGET_BIND="127.0.0.1:${SELECTED_PORT}"
        if [ "$CURRENT_BIND" != "$TARGET_BIND" ] && { [ -n "$REQ_PORT" ] || [ "$SELECTED_PORT" != "8080" ]; }; then
            echo "[flamingoo] Port adjusted: setting bind_addr = \"${TARGET_BIND}\" in /etc/flamingoo/flamingood.toml"
            sed -i "s|^bind_addr *= *.*|bind_addr = \"${TARGET_BIND}\"|" /etc/flamingoo/flamingood.toml
        fi
    fi

    if [ "$ROLE" = "all" ] && [ -f /etc/flamingoo-worker/agent.env ]; then
        TARGET_SERVER="http://127.0.0.1:${SELECTED_PORT}"
        if grep -q '^FLAMINGOO_SERVER=' /etc/flamingoo-worker/agent.env; then
            sed -i "s|^FLAMINGOO_SERVER=.*|FLAMINGOO_SERVER=${TARGET_SERVER}|" /etc/flamingoo-worker/agent.env
        else
            printf 'FLAMINGOO_SERVER=%s\n' "$TARGET_SERVER" >> /etc/flamingoo-worker/agent.env
        fi
        chown flamingoo-worker:flamingoo-worker /etc/flamingoo-worker/agent.env
        chmod 0600 /etc/flamingoo-worker/agent.env
    fi

    systemctl enable flamingood.service >/dev/null 2>&1 || true
    systemctl restart flamingood.service

    if [ "$ROLE" = "all" ] && [ -f /etc/flamingoo-worker/agent.token ]; then
        systemctl enable flamingoo-agent.service >/dev/null 2>&1 || true
        systemctl restart flamingoo-agent.service
    fi

    echo "[flamingoo] Waiting for controller health check on http://127.0.0.1:${SELECTED_PORT}/api/v1/healthz..."
    HEALTH_OK=0
    for _ in $(seq 1 20); do
        if is_flamingoo_listening "$SELECTED_PORT"; then
            HEALTH_OK=1
            break
        fi
        sleep 1
    done

    if [ "$HEALTH_OK" -ne 1 ]; then
        echo "Warning: flamingood did not respond on port ${SELECTED_PORT}. Recent logs:" >&2
        journalctl -u flamingood.service -n 25 --no-pager >&2 || true
        exit 1
    fi
fi

if [ -z "$LOCAL_DIR" ]; then
    APT_BASE_URL="${FLAMINGOO_APT_URL:-https://tushar-codespace.github.io/flamingoo}"
    KEYRING_PATH="/etc/apt/keyrings/flamingoo.gpg"
    LIST_PATH="/etc/apt/sources.list.d/flamingoo.list"
    if curl -fsSLI "${APT_BASE_URL}/flamingoo-archive-keyring.gpg" >/dev/null 2>&1; then
        echo "[flamingoo] Configuring signed APT repository for future 'sudo apt upgrade' updates..."
        mkdir -p /etc/apt/keyrings /etc/apt/sources.list.d
        curl -fsSL "${APT_BASE_URL}/flamingoo-archive-keyring.gpg" -o "$KEYRING_PATH"
        chmod 0644 "$KEYRING_PATH"
        echo "deb [signed-by=${KEYRING_PATH} arch=${ARCH}] ${APT_BASE_URL} stable main" > "$LIST_PATH"
    fi
fi

echo ""
echo "[flamingoo] Installed and running!"
if [ "$ROLE" = "all" ] || [ "$ROLE" = "controller" ]; then
    echo "  Dashboard : http://127.0.0.1:${SELECTED_PORT}"
    echo "  Health    : http://127.0.0.1:${SELECTED_PORT}/api/v1/healthz"
    echo "  Login     : admin / admin (change before exposing beyond localhost)"
    echo "  Config    : /etc/flamingoo/flamingood.toml"
    echo "  Service   : sudo systemctl status flamingood.service"
fi
if [ "$ROLE" = "all" ]; then
    echo "  Agent     : sudo systemctl status flamingoo-agent.service"
elif [ "$ROLE" = "worker" ]; then
    echo "  Next step : configure /etc/flamingoo-worker/agent.token and agent.env, then:"
    echo "              sudo systemctl enable --now flamingoo-agent.service"
fi
if [ -f /etc/apt/sources.list.d/flamingoo.list ]; then
    echo "  Update    : sudo apt update && sudo apt upgrade"
else
    echo "  Update    : curl -fsSL https://raw.githubusercontent.com/${REPO}/main/scripts/install.sh | sudo bash"
fi
