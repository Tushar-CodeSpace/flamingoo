# Starting and Operating flamingoo

This guide covers starting, stopping, verifying, and using `flamingoo` in both `systemd` deployments and local development.

## Managing Services with `systemd`

### Start, Stop, Restart, and Status

```bash
# Start services
sudo systemctl start flamingood.service
sudo systemctl start flamingoo-agent.service

# Enable on boot and start immediately
sudo systemctl enable --now flamingood.service flamingoo-agent.service

# Restart services
sudo systemctl restart flamingood.service
sudo systemctl restart flamingoo-agent.service

# Stop services cleanly
sudo systemctl stop flamingoo-agent.service
sudo systemctl stop flamingood.service

# Check status
sudo systemctl status flamingood.service flamingoo-agent.service
```

### View Logs

```bash
# Follow controller logs
sudo journalctl -u flamingood.service -f

# Follow worker logs
sudo journalctl -u flamingoo-agent.service -f

# Inspect the last 100 lines
sudo journalctl -u flamingood.service -n 100 --no-pager
```

### Health and Readiness Checks

```bash
# Liveness check (returns status and version)
curl -fsS http://127.0.0.1:8080/api/v1/healthz

# Readiness check (verifies SQLite connectivity)
curl -fsS http://127.0.0.1:8080/api/v1/readyz
```

## Starting in Foreground (Development / Testing)

### Controller Only

```bash
cargo run -p flamingood -- --config ./config/flamingood.local.toml --bind 127.0.0.1:8080
```

If `./config/flamingood.local.toml` does not exist, `flamingood` starts with defaults (`data_dir = "./data"`, `log_dir = "./data/logs"`, `ui_dist_dir = "./ui/dist"`, and an ephemeral `./data/master.key` with mode `0600`).

### Controller with Opt-In Embedded Shell Runner

```bash
./target/release/flamingood --bind 127.0.0.1:8080 --allow-embedded-shell
```

Use `--allow-embedded-shell` only for trusted local development. It executes commands under `flamingood`'s own UID with no secret isolation.

### Web UI Dev Server (Hot Reload)

Run `flamingood` on `127.0.0.1:8080`, then start Vite in another terminal (it proxies `/api` to `http://127.0.0.1:8080`):

```bash
cd ui
npm ci
npm run dev
```

Open `http://127.0.0.1:5173`.

### Worker Agent in Foreground

```bash
FLAMINGOO_SERVER=http://127.0.0.1:8080 \
FLAMINGOO_AGENT_TOKEN_FILE=/etc/flamingoo-worker/agent.token \
FLAMINGOO_WORKSPACE_ROOT=/var/lib/flamingoo-worker \
FLAMINGOO_CONCURRENCY=2 \
flamingoo-cli agent
```

Press `Ctrl+C` or send `SIGTERM` for graceful shutdown.

## Setting or Resetting the Admin Password

`flamingood` holds an exclusive `flock` on `<data_dir>/flamingood.lock`. Stop `flamingood.service` before running offline admin commands:

```bash
sudo systemctl stop flamingood.service

printf '%s\n' 'your-new-strong-password' \
  | sudo -u flamingoo flamingood --config /etc/flamingoo/flamingood.toml \
    set-admin-password --username admin

sudo systemctl start flamingood.service
```

Passing the password via stdin avoids recording it in shell history or process listings.

## Common CLI Operations

Export your server URL and an admin API token (`flg_...`, created via the UI or `POST /api/v1/api-tokens`):

```bash
export FLAMINGOO_SERVER="http://127.0.0.1:8080"
export FLAMINGOO_TOKEN="flg_..."
```

### Validate a Pipeline and Inspect Its DAG

```bash
flamingoo-cli validate pipeline.yml
flamingoo-cli dag pipeline.yml
```

### Trigger, Monitor, Cancel, and Read Logs for Runs

```bash
flamingoo-cli run trigger <pipeline-id-or-slug> --ref-name main --priority 50
flamingoo-cli run list
flamingoo-cli run status <run-id>
flamingoo-cli run logs <job-run-id> --from-seq 1
flamingoo-cli run cancel <run-id>
```

### Manage Secrets

```bash
# Set a global secret (value read from stdin)
printf '%s\n' 'my-secret-value' | flamingoo-cli secret set API_TOKEN --scope global

# Set a pipeline-scoped secret
printf '%s\n' 'my-pipeline-secret' \
  | flamingoo-cli secret set DEPLOY_KEY --scope pipeline --pipeline-id <pipeline-id>

flamingoo-cli secret list
flamingoo-cli secret rm <secret-id>
```

### Manage Runners

```bash
flamingoo-cli runner list
flamingoo-cli runner drain <runner-id>
flamingoo-cli runner undrain <runner-id>
```

### Trigger Storage Pruning

```bash
# Dry run first
curl -fsS -X POST http://127.0.0.1:8080/api/v1/system/prune \
  -H "Authorization: Bearer ${FLAMINGOO_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"dry_run":true}'
```

## Backups and Restore

Always back up `/etc/flamingoo/master.key` separately from the database. Without `master.key`, encrypted secrets in `flamingoo.db` cannot be decrypted.

```bash
BACKUP_DIR="/var/backups/flamingoo/$(date -u +%Y%m%dT%H%M%SZ)"
sudo install -d -m 0700 "$BACKUP_DIR"

# Consistent online SQLite snapshot (do not copy .db/.db-wal blindly while running)
sudo sqlite3 /var/lib/flamingoo/flamingoo.db ".backup '${BACKUP_DIR}/flamingoo.db'"

# Config, master key, and artifacts
sudo cp -a /etc/flamingoo/flamingood.toml /etc/flamingoo/master.key "$BACKUP_DIR/"
sudo tar -C /var/lib/flamingoo -czf "${BACKUP_DIR}/artifacts.tar.gz" artifacts
```

To restore: stop `flamingood.service`, restore `flamingoo.db`, `master.key` (`0600`), `flamingood.toml`, and `artifacts/`, ensure ownership is `flamingoo:flamingoo`, remove stale `-wal`/`-shm` files if restoring an older snapshot, and start `flamingood.service`.

## Troubleshooting

- **`another flamingood instance already holds lock`:** Another `flamingood` process is using the same `<data_dir>`. Stop `flamingood.service` before running `set-admin-password` or `init-local-agent`.
- **Master key permission error:** Ensure `master.key` is readable only by its owner (`chmod 0600 /etc/flamingoo/master.key`).
- **`flamingoo-cli supports http:// endpoints directly`:** Put TLS termination in front of `flamingood` (for example Caddy, nginx, WireGuard, or an SSH tunnel) and point `flamingoo-cli` at the local `http://` address.
- **Dashboard returns 404 on `/`:** Verify `ui_dist_dir` in `/etc/flamingoo/flamingood.toml` points to a built `ui/dist` directory containing `index.html` readable by the `flamingoo` user.
- **Worker stays offline:** Check `sudo journalctl -u flamingoo-agent.service -n 50`, confirm `FLAMINGOO_SERVER` is reachable from the worker, and verify `/etc/flamingoo-worker/agent.token` matches the registered runner.
- **Jobs remain queued:** Check `flamingoo-cli runner list` to confirm at least one runner is online, not drained, and advertises matching labels and executor kinds.
