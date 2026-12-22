#!/usr/bin/env bash
set -euo pipefail

# Builds flamingood, flamingoo-cli, and flamingoo metapackage .deb archives plus SHA256SUMS.
# Mirrors rpm2's self-contained dpkg-deb staging approach and bundles ui/dist into flamingood.

if [ "$#" -lt 1 ]; then
    echo "Usage: $0 <version> [arch: amd64|arm64] [bin-dir] [ui-dist-dir] [output-dir]" >&2
    exit 1
fi

RAW_VERSION="$1"
VERSION="${RAW_VERSION#v}"
ARCH="${2:-$(dpkg --print-architecture)}"
BIN_DIR="${3:-target/release}"
UI_DIST_DIR="${4:-ui/dist}"
OUT_DIR="${5:-dist-deb}"

DAEMON_BIN="${BIN_DIR}/flamingood"
CLI_BIN="${BIN_DIR}/flamingoo-cli"

for f in "$DAEMON_BIN" "$CLI_BIN"; do
    if [ ! -f "$f" ]; then
        echo "Error: binary not found at $f" >&2
        exit 1
    fi
done

if [ ! -f "${UI_DIST_DIR}/index.html" ]; then
    echo "Error: built UI not found at ${UI_DIST_DIR}/index.html (run 'cd ui && npm ci && npm run build' first)" >&2
    exit 1
fi

mkdir -p "$OUT_DIR"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

# ---------------------------------------------------------------------------
# 1. flamingood (controller daemon + bundled web dashboard)
# ---------------------------------------------------------------------------
DAEMON_STAGE="${WORK_DIR}/flamingood"
mkdir -p \
    "${DAEMON_STAGE}/DEBIAN" \
    "${DAEMON_STAGE}/usr/bin" \
    "${DAEMON_STAGE}/lib/systemd/system" \
    "${DAEMON_STAGE}/etc/flamingoo" \
    "${DAEMON_STAGE}/usr/share/flamingoo/ui" \
    "${DAEMON_STAGE}/usr/share/doc/flamingood"

install -m 0755 "$DAEMON_BIN" "${DAEMON_STAGE}/usr/bin/flamingood"
install -m 0644 packaging/systemd/flamingood.service "${DAEMON_STAGE}/lib/systemd/system/flamingood.service"
install -m 0640 config/flamingood.example.toml "${DAEMON_STAGE}/etc/flamingoo/flamingood.toml"
cp -r "${UI_DIST_DIR}/." "${DAEMON_STAGE}/usr/share/flamingoo/ui/"
find "${DAEMON_STAGE}/usr/share/flamingoo/ui" -type d -exec chmod 0755 {} +
find "${DAEMON_STAGE}/usr/share/flamingoo/ui" -type f -exec chmod 0644 {} +
install -m 0644 README.md "${DAEMON_STAGE}/usr/share/doc/flamingood/README.md"

DAEMON_SIZE_KB="$(du -sk "${DAEMON_STAGE}/usr" "${DAEMON_STAGE}/lib" "${DAEMON_STAGE}/etc" | awk '{sum += $1} END {print sum}')"

cat > "${DAEMON_STAGE}/DEBIAN/control" <<EOF
Package: flamingood
Version: ${VERSION}
Section: devel
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${DAEMON_SIZE_KB}
Depends: libc6, ca-certificates, openssl, systemd
Maintainer: Tushar Kanti Acharyya <tushar.codespace@gmail.com>
Homepage: https://github.com/Tushar-CodeSpace/flamingoo
Description: Self-hosted local-first CI/CD controller daemon
 SQLite-backed automation controller with YAML DAG pipelines, encrypted secrets,
 indexed NDJSON logs, and bundled web dashboard.
EOF

cat > "${DAEMON_STAGE}/DEBIAN/conffiles" <<EOF
/etc/flamingoo/flamingood.toml
EOF

install -m 0755 packaging/debian/flamingood/postinst "${DAEMON_STAGE}/DEBIAN/postinst"
install -m 0755 packaging/debian/flamingood/prerm "${DAEMON_STAGE}/DEBIAN/prerm"
install -m 0755 packaging/debian/flamingood/postrm "${DAEMON_STAGE}/DEBIAN/postrm"
chmod 0644 "${DAEMON_STAGE}/DEBIAN/control" "${DAEMON_STAGE}/DEBIAN/conffiles"

find "$DAEMON_STAGE" -type d -exec chmod 0755 {} +
chmod 0750 "${DAEMON_STAGE}/etc/flamingoo"
DAEMON_DEB="${OUT_DIR}/flamingood_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$DAEMON_STAGE" "$DAEMON_DEB"

# ---------------------------------------------------------------------------
# 2. flamingoo-cli (CLI client + outbound polling worker agent)
# ---------------------------------------------------------------------------
CLI_STAGE="${WORK_DIR}/flamingoo-cli"
mkdir -p \
    "${CLI_STAGE}/DEBIAN" \
    "${CLI_STAGE}/usr/bin" \
    "${CLI_STAGE}/lib/systemd/system" \
    "${CLI_STAGE}/etc/flamingoo-worker" \
    "${CLI_STAGE}/usr/share/doc/flamingoo-cli"

install -m 0755 "$CLI_BIN" "${CLI_STAGE}/usr/bin/flamingoo-cli"
install -m 0644 packaging/systemd/flamingoo-agent.service "${CLI_STAGE}/lib/systemd/system/flamingoo-agent.service"
install -m 0640 packaging/etc/agent.toml "${CLI_STAGE}/etc/flamingoo-worker/agent.toml"
install -m 0644 README.md "${CLI_STAGE}/usr/share/doc/flamingoo-cli/README.md"

CLI_SIZE_KB="$(du -sk "${CLI_STAGE}/usr" "${CLI_STAGE}/lib" "${CLI_STAGE}/etc" | awk '{sum += $1} END {print sum}')"

cat > "${CLI_STAGE}/DEBIAN/control" <<EOF
Package: flamingoo-cli
Version: ${VERSION}
Section: devel
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${CLI_SIZE_KB}
Depends: libc6, ca-certificates, systemd
Maintainer: Tushar Kanti Acharyya <tushar.codespace@gmail.com>
Homepage: https://github.com/Tushar-CodeSpace/flamingoo
Description: flamingoo CLI client and outbound polling worker agent
 Command-line client for pipeline validation, run management, secrets, runners,
 and the flamingoo-agent worker daemon.
EOF

cat > "${CLI_STAGE}/DEBIAN/conffiles" <<EOF
/etc/flamingoo-worker/agent.toml
EOF

install -m 0755 packaging/debian/flamingoo-cli/postinst "${CLI_STAGE}/DEBIAN/postinst"
install -m 0755 packaging/debian/flamingoo-cli/prerm "${CLI_STAGE}/DEBIAN/prerm"
install -m 0755 packaging/debian/flamingoo-cli/postrm "${CLI_STAGE}/DEBIAN/postrm"
chmod 0644 "${CLI_STAGE}/DEBIAN/control" "${CLI_STAGE}/DEBIAN/conffiles"

find "$CLI_STAGE" -type d -exec chmod 0755 {} +
chmod 0750 "${CLI_STAGE}/etc/flamingoo-worker"
CLI_DEB="${OUT_DIR}/flamingoo-cli_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$CLI_STAGE" "$CLI_DEB"

# ---------------------------------------------------------------------------
# 3. flamingoo (meta-package for single-node controller + local worker)
# ---------------------------------------------------------------------------
META_STAGE="${WORK_DIR}/flamingoo"
mkdir -p "${META_STAGE}/DEBIAN"

cat > "${META_STAGE}/DEBIAN/control" <<EOF
Package: flamingoo
Version: ${VERSION}
Section: devel
Priority: optional
Architecture: all
Depends: flamingood (= ${VERSION}), flamingoo-cli (= ${VERSION})
Maintainer: Tushar Kanti Acharyya <tushar.codespace@gmail.com>
Homepage: https://github.com/Tushar-CodeSpace/flamingoo
Description: Self-hosted local-first Actions and automation server
 Meta-package installing flamingood controller daemon and flamingoo-cli worker agent.
EOF

install -m 0755 packaging/debian/flamingoo/postinst "${META_STAGE}/DEBIAN/postinst"
chmod 0644 "${META_STAGE}/DEBIAN/control"

find "$META_STAGE" -type d -exec chmod 0755 {} +
META_DEB="${OUT_DIR}/flamingoo_${VERSION}_all.deb"
dpkg-deb --root-owner-group --build "$META_STAGE" "$META_DEB"

# ---------------------------------------------------------------------------
# 4. SHA256 checksums
# ---------------------------------------------------------------------------
(
    cd "$OUT_DIR"
    sha256sum "flamingood_${VERSION}_${ARCH}.deb" \
              "flamingoo-cli_${VERSION}_${ARCH}.deb" \
              "flamingoo_${VERSION}_all.deb" > SHA256SUMS
)

echo "Built Debian packages in ${OUT_DIR}:"
ls -lh "$DAEMON_DEB" "$CLI_DEB" "$META_DEB" "${OUT_DIR}/SHA256SUMS"
