# flamingoo

`flamingoo` is a self-hosted, local-first CI/CD and automation server written in Rust with a plain JavaScript React dashboard.

It replaces heavy external automation stacks with a single SQLite-backed controller daemon (`flamingood`), an outbound polling worker agent and CLI (`flamingoo-cli`), and a web UI (`ui/`) for managing YAML pipelines, deterministic DAG runs, encrypted secrets, artifacts, logs, and runners.

## Status

Current release line: `v0.1.2` (Linux-first).

## Key Features

- **YAML Pipelines and Deterministic DAGs:** Strict schema validation (`deny_unknown_fields`), Kahn topological layering, conditional expressions (`if:`), step/job outputs (`needs.<job>.outputs.<key>`), and cycle detection.
- **Authoritative SQLite Queue:** WAL-mode SQLite database with forward-only `sqlx` migrations, guarded state transitions, lease TTLs, heartbeat tracking, and startup crash reconciliation.
- **Separated Controller and Worker UIDs:** `flamingood.service` (`flamingoo` user) owns `master.key` and `flamingoo.db`, while `flamingoo-agent.service` (`flamingoo-worker` user) executes jobs over outbound long-polling. Embedded `LocalShell` stays opt-in (`--allow-embedded-shell`).
- **Security Baseline:** `XChaCha20-Poly1305` secret encryption with an external master key, streaming secret redaction before log persistence or SSE streaming, Argon2id password hashing, constant-time token and HMAC webhook verification, CSRF header enforcement, and path-traversal guards on workspaces and tar archives.
- **Indexed NDJSON Logs:** Append-only log files on disk (never stored inside SQLite) with per-line (`64 KiB`) and per-job (`50 MiB`) caps, plus live SSE streaming.
- **Web Dashboard:** Vite + React UI (plain JavaScript) for login, pipelines, DAG visualization, live run/job logs, artifacts, runners, and secrets.

## Repository Layout

| Path | Description |
| --- | --- |
| `crates/flamingoo-core` | Domain models, YAML parser, DAG planner, state machine, SQLite storage, crypto/redaction, workspace/artifact handling, and runners (`LocalShell`, `DockerContainer`). |
| `crates/flamingood` | Controller daemon (`Axum` API, scheduler, dispatcher, startup recovery, janitor, optional embedded runner, static UI serving). |
| `crates/flamingoo-cli` | CLI client and outbound polling worker agent (`flamingoo-cli agent`). |
| `ui/` | Vite + React web dashboard (`.js`/`.jsx` only). |
| `migrations/` | Sequential immutable SQLite migrations embedded via `sqlx::migrate!`. |
| `config/` | Sample controller configuration (`flamingood.example.toml`). |
| `packaging/` | `systemd` units, Debian maintainer scripts, and metapackage metadata. |
| `docs/` | Operator guides for installation, starting/operating, and updating. |

## Documentation

- [Install Guide](docs/install.md) — `.deb` release packages, APT repository, building from source, remote worker setup, and configuration reference.
- [Start and Operate Guide](docs/operations.md) — Starting/stopping services, health checks, admin credentials, first pipeline run, remote agents, backups, and troubleshooting.
- [SSH and Ansible Automation](docs/automation.md) — Remote SSH execution, SCP copy, pre-loaded Ansible modules (`ping`, `apt`, `systemd`, `module`), and playbooks using encrypted secrets.
- [Update Guide](docs/update.md) — Upgrading via APT, `.deb`, or source, post-update verification, rollback notes, and uninstalling.
- [Security Policy](SECURITY.md) — Vulnerability reporting and core security boundaries.
- [Requirements](REQUIREMENTS.md) — Functional requirements and canonical pipeline YAML specification.
- [Architecture](ARCHITECTURE.md) — Detailed system design, SQLite schema, state machines, and threat model.
- [Operating Guide for Contributors](AGENTS.md) — Repository boundaries, coding conventions, invariants, and verification commands.

## Quick Install (Debian / Ubuntu)

One line (downloads verified release `.deb` packages, bundles the web dashboard, picks a free port if `8080` is busy, and verifies health):

```bash
curl -fsSL https://raw.githubusercontent.com/Tushar-CodeSpace/flamingoo/main/scripts/install.sh | sudo bash
```

Optional flags: `--role controller|worker|all`, `--port 8085`, `--version vX.Y.Z`, or `--local-dir <dir>` for offline installs.

When the signed APT Pages repository is enabled:

```bash
curl -fsSL https://tushar-codespace.github.io/flamingoo/install-apt.sh | sudo bash
```

## Quick Start (From Source)

Prerequisites: Linux, Rust `1.82+` (`cargo`), and Node.js `20+` (`npm`).

```bash
# 1. Build the Rust workspace
cargo build --release --workspace

# 2. Build the web dashboard
cd ui && npm ci && npm run build && cd ..

# 3. Start the controller locally (auto-creates ./data, ./data/flamingoo.db, and ./data/master.key)
./target/release/flamingood --bind 127.0.0.1:8080 --allow-embedded-shell
```

Open `http://127.0.0.1:8080` and sign in with the default bootstrap credentials (`admin` / `admin`).

Before exposing `flamingood` beyond localhost, stop the server and set a strong admin password:

```bash
./target/release/flamingood --config ./config/flamingood.local.toml set-admin-password
```

To validate a pipeline YAML file locally without starting the controller:

```bash
./target/release/flamingoo-cli validate path/to/pipeline.yml
./target/release/flamingoo-cli dag path/to/pipeline.yml
```

See [docs/install.md](docs/install.md) for production installation and [docs/operations.md](docs/operations.md) for day-to-day commands.

## Development Checks

```bash
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cd ui && npm ci && npm run build
```

Docker integration tests require `/var/run/docker.sock`:

```bash
cargo test --workspace -- --ignored docker
```

## License

MIT. See [Cargo.toml](Cargo.toml).
