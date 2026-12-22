# Installing flamingoo

This guide covers installing `flamingoo` on Linux using Debian packages (`.deb`), an APT repository (when enabled for a release), or from source.

## Requirements

- **Operating System:** Linux (`systemd` recommended for production service management).
- **Controller (`flamingood`):** Writable data/log directories and a `0600` master key file.
- **Worker (`flamingoo-cli agent`):** Network access to the controller HTTP endpoint (use a local reverse proxy or VPN/tunnel for TLS). Optional Docker Engine only for jobs using Docker containers.
- **Building from source:** Rust `1.82+`, `cargo`, Node.js `20+`, and `npm`.
- **Building `.deb` packages locally:** `cargo-deb` and `dpkg-deb`.

## Method 1: One-Line Installer (Recommended)

Installs `flamingood` (with the built web dashboard bundled at `/usr/share/flamingoo/ui`), `flamingoo-cli`, and the `flamingoo` metapackage from GitHub Releases, verifies `SHA256SUMS`, automatically picks a free local port if `8080` is already busy, starts both `systemd` services, and waits for `/api/v1/healthz`:

```bash
curl -fsSL https://raw.githubusercontent.com/Tushar-CodeSpace/flamingoo/main/scripts/install.sh | sudo bash
```

Pass flags after `bash -s --` when needed:

```bash
# Controller only on a specific port
curl -fsSL https://raw.githubusercontent.com/Tushar-CodeSpace/flamingoo/main/scripts/install.sh \
  | sudo bash -s -- --role controller --port 8085

# Worker agent only
curl -fsSL https://raw.githubusercontent.com/Tushar-CodeSpace/flamingoo/main/scripts/install.sh \
  | sudo bash -s -- --role worker

# Offline / local directory install
sudo ./scripts/install.sh --local-dir dist-deb
```

## Method 2: Install from GitHub Release `.deb` Packages

Tagged releases publish three Debian packages plus `SHA256SUMS`:

- `flamingood_<version>_amd64.deb` — Controller daemon, bundled web dashboard (`/usr/share/flamingoo/ui`), `flamingood.service`, and `/etc/flamingoo/flamingood.toml`.
- `flamingoo-cli_<version>_amd64.deb` — CLI and worker agent, `flamingoo-agent.service`, and reference `/etc/flamingoo-worker/agent.toml`.
- `flamingoo_<version>_all.deb` — Metapackage installing both `flamingood` and `flamingoo-cli` and auto-provisioning a local worker runner on install when `/etc/flamingoo-worker/agent.token` does not exist.

Download the `.deb` assets for the release you want from [GitHub Releases](https://github.com/Tushar-CodeSpace/flamingoo/releases), then install:

### Single-Node Install (Controller + Local Worker)

```bash
sudo apt-get install -y ./flamingood_*.deb ./flamingoo-cli_*.deb ./flamingoo_*_all.deb
```

On a fresh install, the maintainer scripts automatically:

1. Create system users and groups `flamingoo` and `flamingoo-worker`.
2. Create `/etc/flamingoo` (`0750`), `/var/lib/flamingoo` (`0750`), `/var/log/flamingoo` (`0750`), `/etc/flamingoo-worker` (`0750`), and `/var/lib/flamingoo-worker` (`0750`).
3. Ensure `/etc/flamingoo/flamingood.toml` is `root:flamingoo` (`0640`) and `/etc/flamingoo-worker/agent.toml` is `root:flamingoo-worker` (`0640`) without overwriting edits.
4. Generate `/etc/flamingoo/master.key` (`0600`, owned by `flamingoo:flamingoo`) if it does not already exist.
5. Register a local worker runner using `flamingood init-local-agent` and write `/etc/flamingoo-worker/agent.token` and `/etc/flamingoo-worker/agent.env` (`0600`, owned by `flamingoo-worker:flamingoo-worker`).
6. Enable and start `flamingood.service` and `flamingoo-agent.service`.

### Controller Only

```bash
sudo apt-get install -y ./flamingood_*.deb
```

### Remote Worker Only

```bash
sudo apt-get install -y ./flamingoo-cli_*.deb
```

See [Configuring a Remote Worker](#configuring-a-remote-worker) below to connect the worker to your controller.

## Method 3: Install via APT Repository

When a release publishes the signed APT repository to GitHub Pages, use the one-line APT setup:

```bash
curl -fsSL https://tushar-codespace.github.io/flamingoo/install-apt.sh | sudo bash
```

Or configure the keyring and source list manually:

```bash
APT_BASE_URL="https://tushar-codespace.github.io/flamingoo"
curl -fsSL "${APT_BASE_URL}/flamingoo-archive-keyring.gpg" \
  | sudo tee /usr/share/keyrings/flamingoo-archive-keyring.gpg >/dev/null

echo "deb [signed-by=/usr/share/keyrings/flamingoo-archive-keyring.gpg arch=amd64] ${APT_BASE_URL} stable main" \
  | sudo tee /etc/apt/sources.list.d/flamingoo.list >/dev/null

sudo apt-get update
sudo apt-get install -y flamingoo
```

Install `flamingood` alone for a controller-only host, or `flamingoo-cli` alone for a remote worker host.

## Method 4: Build and Install from Source

```bash
git clone https://github.com/Tushar-CodeSpace/flamingoo.git
cd flamingoo
git checkout v0.1.2   # optional: pin a specific release tag

# Build binaries and dashboard
cargo build --release --workspace
cd ui && npm ci && npm run build && cd ..
```

### Install Binaries System-Wide (Optional)

```bash
sudo install -m 0755 target/release/flamingood /usr/local/bin/flamingood
sudo install -m 0755 target/release/flamingoo-cli /usr/local/bin/flamingoo-cli
```

### Create Users, Directories, Key, and Config

```bash
sudo addgroup --system flamingoo
sudo adduser --system --ingroup flamingoo --home /var/lib/flamingoo --shell /usr/sbin/nologin flamingoo

sudo install -d -o root -g flamingoo -m 0750 /etc/flamingoo
sudo install -d -o flamingoo -g flamingoo -m 0750 \
  /var/lib/flamingoo /var/lib/flamingoo/artifacts /var/lib/flamingoo/logs /var/log/flamingoo

sudo install -o root -g flamingoo -m 0640 config/flamingood.example.toml /etc/flamingoo/flamingood.toml

sudo sh -c 'umask 077 && openssl rand -base64 32 > /etc/flamingoo/master.key'
sudo chown flamingoo:flamingoo /etc/flamingoo/master.key
sudo chmod 0600 /etc/flamingoo/master.key

# Copy built UI assets
sudo install -d -o root -g flamingoo -m 0750 /usr/share/flamingoo/ui
sudo cp -r ui/dist/. /usr/share/flamingoo/ui/
sudo chown -R root:flamingoo /usr/share/flamingoo/ui
```

Edit `/etc/flamingoo/flamingood.toml` and set:

```toml
ui_dist_dir = "/usr/share/flamingoo/ui"
```

### Set the Admin Password Before First Start

```bash
printf '%s\n' 'replace-with-a-strong-password' \
  | sudo -u flamingoo /usr/local/bin/flamingood \
    --config /etc/flamingoo/flamingood.toml \
    set-admin-password --username admin
```

### Install the `systemd` Unit (Source Install)

Copy `packaging/systemd/flamingood.service` to `/etc/systemd/system/flamingood.service`, update `ExecStart` to `/usr/local/bin/flamingood --config /etc/flamingoo/flamingood.toml`, then run:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now flamingood.service
```

## Method 5: Build `.deb` Packages Locally

Build all three `.deb` packages (with the web dashboard bundled inside `flamingood`) plus `SHA256SUMS`:

```bash
cargo build --release --workspace
cd ui && npm ci && npm run build && cd ..
./scripts/build-deb.sh v0.1.2 amd64 target/release ui/dist dist-deb
```

Inspect or install the built packages:

```bash
dpkg-deb -I dist-deb/*.deb
dpkg-deb -c dist-deb/*.deb
sudo ./scripts/install.sh --local-dir dist-deb
```

## Configuring a Remote Worker

On the controller, register a new runner (via the UI Runners page or API) and save the returned runner ID and plaintext token (`flr_...`):

```bash
curl -fsS -X POST http://127.0.0.1:8080/api/v1/runners \
  -H "Authorization: Bearer <admin-api-token>" \
  -H "Content-Type: application/json" \
  -d '{"name":"worker-01","labels":["self-hosted","linux","shell"],"max_concurrency":2,"executor_kinds":["shell"]}'
```

On the remote worker host (after installing `flamingoo-cli`):

```bash
sudo sh -c 'umask 077 && printf "%s\n" "<flr_token>" > /etc/flamingoo-worker/agent.token'
sudo chown flamingoo-worker:flamingoo-worker /etc/flamingoo-worker/agent.token
sudo chmod 0600 /etc/flamingoo-worker/agent.token

sudo tee /etc/flamingoo-worker/agent.env >/dev/null <<'EOF'
FLAMINGOO_SERVER=http://10.0.0.10:8080
FLAMINGOO_RUNNER_ID=<runner-uuid>
FLAMINGOO_AGENT_TOKEN_FILE=/etc/flamingoo-worker/agent.token
FLAMINGOO_WORKSPACE_ROOT=/var/lib/flamingoo-worker
FLAMINGOO_CONCURRENCY=2
RUST_LOG=info
EOF
sudo chown flamingoo-worker:flamingoo-worker /etc/flamingoo-worker/agent.env
sudo chmod 0600 /etc/flamingoo-worker/agent.env

sudo systemctl enable --now flamingoo-agent.service
```

> Note: `flamingoo-cli` reads configuration from CLI flags and environment variables (`/etc/flamingoo-worker/agent.env`), not from `agent.toml`.

## Configuration Reference

### Controller (`flamingood`)

CLI flags:

| Flag | Default | Description |
| --- | --- | --- |
| `--config <PATH>` | `/etc/flamingoo/flamingood.toml` | Path to TOML config file. If missing, built-in defaults are used. |
| `--bind <ADDR>` | `127.0.0.1:8080` | Overrides `bind_addr` from config. |
| `--allow-embedded-shell` | `false` | Enables the embedded `LocalShell` runner (opt-in; shares controller UID). |

Subcommands:

| Subcommand | Description |
| --- | --- |
| `init-local-agent [--db PATH] [--name NAME]` | Registers a local worker runner and prints `FLAMINGOO_RUNNER_ID` and `FLAMINGOO_AGENT_TOKEN`. Run with `flamingood.service` stopped. |
| `set-admin-password [--username USER] [--password PASS]` | Sets or resets the admin password (reads from stdin if `--password` is omitted). Run with `flamingood.service` stopped. |

Environment variables:

| Variable | Effect |
| --- | --- |
| `FLAMINGOO_MASTER_KEY` | Base64-encoded 32-byte master key (takes precedence over `master_key_file`). |
| `FLAMINGOO_MASTER_KEY_FILE` | Overrides `master_key_file`. |
| `FLAMINGOO_BIND_ADDR` | Overrides `bind_addr`. |
| `FLAMINGOO_DATA_DIR` | Overrides `data_dir` and sets `log_dir` to `<data_dir>/logs`. |
| `FLAMINGOO_ADMIN_USERNAME` | Bootstrap admin username on fresh database initialization (default `admin`). |
| `FLAMINGOO_ADMIN_PASSWORD` | Bootstrap admin password on fresh database initialization (default `admin`). |
| `RUST_LOG` | Tracing log filter (default `info`). |

TOML keys (see [config/flamingood.example.toml](../config/flamingood.example.toml)):

- Top-level: `instance_id`, `bind_addr`, `data_dir`, `log_dir`, `ui_dist_dir`, `master_key_file`, `allow_embedded_shell`.
- `[scheduler]`: `global_active_cap`, `lease_ttl_secs`, `heartbeat_offline_secs`, `remote_lease_startup_grace_secs`, `poll_timeout_secs`.
- `[retention]`: `artifact_default_days`, `log_default_days`, `failed_workspace_hours`, `max_storage_bytes`, `janitor_interval_secs`, `docker_image_prune_max_age_days`.
- `[limits]`: `max_yaml_bytes`, `max_webhook_bytes`, `max_log_line_bytes`, `max_job_log_bytes`, `max_artifact_bytes`, `max_extracted_bytes`, `default_image_pull_timeout_secs`, `cancel_grace_secs`.

### Worker and CLI (`flamingoo-cli`)

| Flag | Environment Variable | Default | Description |
| --- | --- | --- | --- |
| `--server <URL>` | `FLAMINGOO_SERVER` | `http://127.0.0.1:8080` | Controller HTTP base URL. |
| `--token <TOKEN>` | `FLAMINGOO_TOKEN` | none | Bearer token (API token `flg_...` or runner token `flr_...`). |
| `agent --runner-id` | `FLAMINGOO_RUNNER_ID` | auto-discovered | Runner UUID; if omitted, queried from `/api/v1/runners/self`. |
| `agent --token-file` | `FLAMINGOO_AGENT_TOKEN_FILE` | none | File containing the runner token. |
| `agent --workspace-root` | `FLAMINGOO_WORKSPACE_ROOT` | `/var/lib/flamingoo-worker` | Directory for ephemeral job workspaces. |
| `agent --concurrency` | `FLAMINGOO_CONCURRENCY` | `2` | Maximum concurrent jobs on this worker. |

## Security Checklist

- Keep `/etc/flamingoo/master.key` at mode `0600`, owned by `flamingoo:flamingoo`, and never commit it to git.
- Change the default bootstrap credentials (`admin` / `admin`) before exposing `flamingood` beyond `127.0.0.1`.
- Terminate TLS at a local reverse proxy (for example Caddy or nginx) or private tunnel (WireGuard/SSH). `flamingoo-cli` speaks plain `http://` directly.
- Leave `allow_embedded_shell = false` in production; use the separate `flamingoo-worker` agent or Docker isolation instead.
- Do not automatically add `flamingoo` or `flamingoo-worker` to the `docker` group unless you explicitly accept root-equivalent container access on that host.
