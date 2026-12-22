# Updating and Uninstalling flamingoo

This guide explains how to safely update `flamingoo`, verify the upgrade, handle rollback considerations, and uninstall cleanly.

## Before You Update

1. **Read the release notes** for the target version on [GitHub Releases](https://github.com/Tushar-CodeSpace/flamingoo/releases).
2. **Back up the database and master key** before upgrading the controller:

   ```bash
   BACKUP_DIR="/var/backups/flamingoo/pre-upgrade-$(date -u +%Y%m%dT%H%M%SZ)"
   sudo install -d -m 0700 "$BACKUP_DIR"
   sudo sqlite3 /var/lib/flamingoo/flamingoo.db ".backup '${BACKUP_DIR}/flamingoo.db'"
   sudo cp -a /etc/flamingoo/flamingood.toml /etc/flamingoo/master.key "$BACKUP_DIR/"
   ```

3. **Optionally drain workers** if you want running jobs to finish before restarting the worker agents:

   ```bash
   flamingoo-cli runner drain <runner-id>
   ```

SQLite migrations run automatically when `flamingood` starts and are forward-only. On restart, `flamingood` executes startup reconciliation, preserving in-flight remote worker leases within `remote_lease_startup_grace_secs` while finalizing orphaned embedded jobs.

## Quick Update (One-Line Installer)

Re-running the installer downloads the latest verified `.deb` release, preserves your config/keys/data, keeps your configured port, and verifies `/api/v1/healthz`:

```bash
curl -fsSL https://raw.githubusercontent.com/Tushar-CodeSpace/flamingoo/main/scripts/install.sh | sudo bash
```

## Updating via APT Repository

```bash
sudo apt-get update
sudo apt-get upgrade -y flamingoo flamingood flamingoo-cli
```

On upgrade, Debian packages:

- Preserve `/etc/flamingoo/master.key`, `/etc/flamingoo/flamingood.toml`, `/etc/flamingoo-worker/agent.token`, `/etc/flamingoo-worker/agent.env`, `/var/lib/flamingoo`, and `/var/log/flamingoo`.
- Restart `flamingood.service` and `flamingoo-agent.service` via `systemctl try-restart` only if they were running.
- Prompt if you edited a packaged conffile (`/etc/flamingoo/flamingood.toml`).

## Updating via Downloaded `.deb` Packages

Download the new release `.deb` files, then upgrade in place:

```bash
# Single-node (controller + local worker)
sudo apt-get install -y ./flamingood_*.deb ./flamingoo-cli_*.deb ./flamingoo_*_all.deb

# Controller only
sudo apt-get install -y ./flamingood_*.deb

# Remote worker only
sudo apt-get install -y ./flamingoo-cli_*.deb
```

## Updating from Source

```bash
cd /path/to/flamingoo
git fetch --tags
git checkout <target-tag-or-branch>

# Rebuild binaries and dashboard
cargo build --release --workspace
cd ui && npm ci && npm run build && cd ..

# Stop services before swapping binaries
sudo systemctl stop flamingoo-agent.service flamingood.service

# Install updated binaries and UI assets
sudo install -m 0755 target/release/flamingood /usr/local/bin/flamingood
sudo install -m 0755 target/release/flamingoo-cli /usr/local/bin/flamingoo-cli
sudo rm -rf /usr/share/flamingoo/ui/*
sudo cp -r ui/dist/. /usr/share/flamingoo/ui/
sudo chown -R root:flamingoo /usr/share/flamingoo/ui

# Start controller first, then worker
sudo systemctl start flamingood.service
sudo systemctl start flamingoo-agent.service
```

## Updating Remote Worker Agents

Update `flamingoo-cli` on each remote worker host (via APT, `.deb`, or rebuilding the binary). Because remote leases are extended during controller restarts (`remote_lease_startup_grace_secs`, default `60` seconds), update the controller first and then roll through worker hosts.

If you drained a runner before updating, re-enable it afterward:

```bash
flamingoo-cli runner undrain <runner-id>
```

## Post-Update Verification

```bash
# Verify service state
sudo systemctl status flamingood.service flamingoo-agent.service --no-pager

# Confirm reported version and DB readiness
curl -fsS http://127.0.0.1:8080/api/v1/healthz
curl -fsS http://127.0.0.1:8080/api/v1/readyz

# Check startup reconciliation and migrations in logs
sudo journalctl -u flamingood.service -n 50 --no-pager

# Confirm workers resumed heartbeats
flamingoo-cli runner list
```

## Rollback

Because SQLite migrations are forward-only:

1. Stop `flamingood.service` (and `flamingoo-agent.service` on single-node hosts).
2. Reinstall the previous `flamingood` and `flamingoo-cli` binary or `.deb` version.
3. Restore the pre-upgrade `flamingoo.db` backup (and remove stale `flamingoo.db-wal` and `flamingoo.db-shm` files).
4. Ensure `/etc/flamingoo/master.key` matches the backup and remains owned by `flamingoo:flamingoo` with mode `0600`.
5. Start `flamingood.service` and `flamingoo-agent.service` and run the verification checks above.

## Uninstalling

### Keep Data and Keys (`apt remove`)

Removes binaries and services while keeping `/etc/flamingoo`, `/var/lib/flamingoo`, `/var/log/flamingoo`, `/etc/flamingoo-worker`, and `/var/lib/flamingoo-worker`:

```bash
sudo apt-get remove flamingoo flamingood flamingoo-cli
```

### Delete All Data and Keys (`apt purge`)

Irreversibly deletes binaries, configuration, `master.key`, SQLite database, logs, and artifacts:

```bash
sudo apt-get purge flamingoo flamingood flamingoo-cli
```

For source installs, stop and disable the `systemd` units, remove `/usr/local/bin/flamingood`, `/usr/local/bin/flamingoo-cli`, `/usr/share/flamingoo/ui`, and the unit files under `/etc/systemd/system/`. Only delete `/etc/flamingoo` and `/var/lib/flamingoo` when you are certain you no longer need the data or `master.key`.
