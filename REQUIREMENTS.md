# flamingoo v1 Requirements Specification

## 1. Product Overview

`flamingoo` is a self-hosted, local-first Actions and automation server written in Rust. It combines the operational model of a lightweight Jenkins controller (persistent build queue, labeled worker agents, workspace/artifact management, single-node reliability) with GitHub Actions-style declarative YAML DAG pipelines and a dedicated plain-JavaScript web dashboard.

Primary deliverables in v1:
- `flamingood`: controller daemon binary serving the REST/SSE API, cron scheduler, dispatch queue, embedded local runner, and built web dashboard.
- `flamingoo-core`: shared Rust library crate containing domain models, YAML parser, DAG planner, SQLite persistence, encryption/redaction, workspace/artifact handling, and runner implementations.
- `flamingoo-cli`: CLI client for pipeline validation, run triggering/cancellation, log tailing, secret management, and remote polling agent execution (`flamingoo-cli agent`).
- `ui/`: Vite + React dashboard written in plain JavaScript (no TypeScript), built to static assets and optionally embedded into `flamingood`.

Target baseline environment:
- Single Ubuntu Linux laptop or server (2+ CPU cores, 4+ GB RAM, local SSD/ext4) acting as both controller and embedded local executor.
- Optional remote worker agents running on Linux hosts, connecting outbound to `flamingood` over HTTP/HTTPS.

Design priorities (in order):
1. Correctness and crash resilience on a single node (WAL durability, process-group cleanup, startup reconciliation).
2. Security by default (encrypted secrets, streaming log redaction, HMAC webhook verification, path traversal rejection).
3. Operational simplicity (single SQLite file, filesystem artifacts/logs, zero external message brokers or databases).
4. Low resource overhead (idle controller memory target <= 60 MB RSS excluding Docker daemon).

---

## 2. v1 Scope vs. Non-Goals

### 2.1 In Scope (v1)

| Area | Included Capability | Concrete v1 Default |
|---|---|---|
| Pipeline Definition | Declarative YAML workflow files registered via UI, API, or CLI | Stored versioned in SQLite (`pipelines` + SHA-256 content hash); optional sync from local git working directory path |
| Triggers | Manual (UI/API/CLI), Cron scheduler, Git webhook ingress | Cron evaluated in UTC with 6-field (seconds optional) or standard 5-field syntax; GitHub/Gitea-compatible HMAC-SHA256 webhook verification |
| DAG Execution | Directed acyclic graph of jobs with `needs` dependencies, topological scheduling, parallel independent jobs | Static DAG computed at run creation; cycle detection rejects pipeline at save/parse time |
| Concurrency & Queue | Persistent FIFO priority build queue, global controller cap, per-runner slot cap, pipeline `concurrency` groups with `cancel_in_progress` | Default global cap = 4 jobs; default local runner slots = 2; priority range `0..=100` (default `50`) |
| Executors | `LocalShell` (bash/sh process groups) and `DockerContainer` (Docker Engine API via socket) | Default local `flamingoo-agent.service` (`flamingoo-worker` UID) advertises `["self-hosted", "linux", "shell"]`, plus `"docker"` when granted socket access; embedded `LocalShell` inside `flamingood` is opt-in (`--allow-embedded-shell`) |
| Labeled / Remote Agents | Remote worker agent via `flamingoo-cli agent` polling controller outbound | Long-poll HTTP/HTTPS (`POST /api/v1/runners/{id}/poll`), token auth, heartbeats every 10s, lease timeout 45s |
| Artifacts & Workspaces | Upload/download build artifacts per job, pass artifacts to downstream jobs via `needs`, workspace retention and disk pruning | Filesystem storage under `<data_dir>/artifacts` and `<data_dir>/workspaces`; default retention 14 days / 20 GB cap |
| Logs & Observability | Structured step-scoped log streaming (SSE) with replay via `Last-Event-ID`, audit event log | Append-only NDJSON log files on disk; 30-day default retention |
| Secrets | Encrypted-at-rest secrets (global or per-pipeline scope), injected as env vars, redacted in logs | `XChaCha20-Poly1305` with external master key; masking across chunk boundaries |
| Auth | Single-admin local login (Argon2id + stateless HMAC-SHA256-signed session cookie checked against cached `session_epoch`), static API bearer tokens, per-runner tokens | Fail-closed when unauthenticated; loopback-only bind (`127.0.0.1:8080`) by default |
| Dashboard (`ui/`) | Pipelines, Queue/Runs, DAG & Live Log Viewer, Artifacts, Runners, Secrets | Plain JS Vite + React + `@xyflow/react` |
| Linux APT Packaging | Signed Debian/Ubuntu `.deb` packages and APT repository for install and upgrade | Linux only (`amd64`, `arm64`); `sudo apt install flamingoo` and `sudo apt update && sudo apt upgrade` via GitHub Pages GPG-signed APT repo |

### 2.2 Explicit Non-Goals (Out of Scope for v1)

- **Multi-tenant RBAC / SSO / OIDC / LDAP**: v1 assumes a single operator or small trusted team sharing admin access. Fine-grained per-project ACLs are deferred to v2.
- **GitHub Actions Marketplace / `uses:` Action Resolution**: No downloading third-party JS/Docker actions from GitHub URLs. Steps execute shell commands inside the selected runner (`LocalShell` or `DockerContainer`).
- **Interactive Web Terminal / PTY over WebSocket**: Log streaming is unidirectional via SSE. Live shell attach is out of scope.
- **Matrix Strategy Expansion (`strategy.matrix`)**: Static job definitions only in v1; users may define distinct jobs or invoke parallel scripts.
- **High-Availability Multi-Controller Clustering**: Single active `flamingood` instance per data directory, enforced by an exclusive `flock` lock file.
- **Windows / macOS Native Controller Support**: Primary support is Ubuntu Linux (POSIX process groups, `flock`, `/proc` PID verification, Unix domain socket for Docker). Remote shell execution on non-Linux hosts is deferred.
- **SSH Target Executor**: The `Runner` trait accommodates future `SshExecutor` implementations, but SSH execution is optional and not required for v1 acceptance.
- **Dynamic Runtime Pipeline Generation**: Pipelines cannot spawn new DAG jobs mid-run.
- **Built-in Package Registry or Container Registry**: Artifacts are immutable zip/tar.gz blobs scoped to a run.
- **Git Clone Credential Vault / Full SCM App Integration**: Pipelines may invoke `git` using injected secrets or local paths; `flamingoo` does not act as a GitHub App exchanging installation tokens in v1.

### 2.3 Key v1 Trade-Off Decisions

| Decision | Chosen Default | Alternative Considered | Rationale / Trade-Off |
|---|---|---|---|
| Database | SQLite (WAL mode, `sqlx`) | PostgreSQL | Zero ops and single-file backup on one Ubuntu box. Trade-off: single writer serialized via `max_connections = 1` writer pool; sufficient for tens of runs/minute. |
| Log Storage | Append-only NDJSON files on disk | SQLite BLOB/TEXT rows | Avoids WAL bloat and checkpoint stalls on multi-MB build logs. Trade-off: backup must archive `<data_dir>` as a whole, not just the `.db` file. |
| Live Streaming | Server-Sent Events (SSE) | WebSockets | Unidirectional logs and events map directly to SSE with native `Last-Event-ID` reconnect and proxy friendliness. Trade-off: no bidirectional terminal input. |
| Remote Agent Transport | Outbound HTTP long-poll | Inbound gRPC / reverse SSH | Remote workers behind NAT require zero inbound firewall rules and share the existing Axum REST stack. Trade-off: minor extra HTTP overhead vs persistent HTTP/2 stream. |
| YAML Parser | `serde_yaml_ng` + `serde_json` canonical snapshot | Archived `serde_yaml` 0.9 | Avoids relying on an archived upstream crate while retaining `serde` compatibility and strict `deny_unknown_fields` validation. |
| Frontend Stack | Vite + React plain JS (`.jsx`/`.js`) + CSS Modules | TypeScript + Tailwind | Matches explicit constraint, minimizes toolchain complexity, fast incremental builds. Trade-off: no compile-time static type checking in UI (mitigated by JSDoc prop shapes and API contract tests). |
| Secret Key Storage | External key file or env var | Key stored in SQLite | Prevents database backup leaks from exposing plaintext secrets. Trade-off: operator must back up the master key separately. |
| Linux Distribution | GitHub Pages GPG-signed APT repo + `cargo-deb` | Launchpad PPA / Cloudsmith / tarball-only | Zero external vendor cost, integrates with GitHub Releases, enables native `sudo apt install` and `sudo apt update && sudo apt upgrade` on Debian/Ubuntu. Trade-off: one-time keyring + sources.list setup; operator manages one APT signing GPG key in GitHub Secrets. |

---

## 3. Functional Requirements

Every requirement has a unique ID, testable acceptance criteria, and priority (`MUST` for v1 release, `SHOULD` for v1.1 hardening).

### 3.1 Pipeline Definition and Validation

- **FR-01 (`MUST`) — Strict YAML Parsing:** `flamingoo-core` must parse pipeline YAML into typed structs using `#[serde(deny_unknown_fields)]`. Unknown keys, missing required fields, duplicate job IDs, invalid identifiers (must match `^[a-zA-Z][a-zA-Z0-9_-]{0,63}$`), and YAML exceeding 256 KB must be rejected with structured errors including field path and line/column when available.
- **FR-02 (`MUST`) — Pipeline Versioning:** Updating a pipeline's YAML via UI/API/CLI creates a new row in `pipeline_versions` with a monotonic integer `version`, `yaml_source`, SHA-256 `content_hash`, canonical `definition_json`, and precomputed `dag_plan_json`. Runs reference `(pipeline_id, pipeline_version)` rather than duplicating YAML/JSON blobs per run, guaranteeing queued and running runs execute against their exact trigger-time version.
- **FR-03 (`MUST`) — DAG Validation & Cycle Detection:** `DagPlanner` must verify that every entry in `jobs.<id>.needs` references a defined job in the same pipeline, self-dependencies are rejected, and the graph is acyclic (Kahn's algorithm). Maximum supported graph size in v1 is 128 jobs and 512 edges per pipeline.
- **FR-04 (`MUST`) — Pipeline Enable/Disable:** Operators can pause a pipeline (`enabled = false`). Disabled pipelines reject new cron and webhook triggers (returning HTTP `409 Conflict` for webhooks with audit entry) and remain viewable in history.

### 3.2 Triggers and Run Creation

- **FR-05 (`MUST`) — Manual Trigger:** Authenticated users/CLI can trigger a run for any enabled pipeline with optional `inputs` (key/value string map validated against declared `on.manual.inputs`), optional `ref_name`, and optional queue `priority` (`0..=100`).
- **FR-06 (`MUST`) — Cron Scheduler:** Pipelines declaring `on.schedule` cron expressions are scheduled in UTC by `flamingood`. Both 5-field (`m h dom mon dow`) and 6-field (`s m h dom mon dow`) expressions are accepted; 5-field expressions are normalized to 6-field by prepending `0 ` before parsing with the `cron` crate. Duplicate ticks within the same scheduled window are prevented by storing `next_run_at` in `triggers` and recording an idempotency key (`cron:<trigger_id>:<scheduled_epoch>`). Missed ticks during downtime are skipped by default (no thundering herd on restart) and recorded as an audit event.
- **FR-07 (`MUST`) — Webhook Ingress with HMAC Verification:** `POST /api/v1/webhooks/{pipeline_id}` (or `{slug}`) must verify HMAC-SHA256 signatures over the raw request body using constant-time comparison against the trigger's decrypted webhook secret (configured via the Trigger API attaching `triggers.secret_id`) before parsing JSON payloads. If `triggers.secret_id IS NULL` (including after secret deletion), webhook ingress MUST fail closed (`401 Unauthorized`). Supported signature headers: `X-Flamingoo-Signature-256` and `X-Hub-Signature-256` (format `sha256=<64 lowercase hex chars>`). Missing or invalid signatures return `401 Unauthorized` and log an audit event without leaking secret data.
- **FR-08 (`MUST`) — Webhook Deduplication & Event Filtering:** Duplicate delivery IDs (`X-Flamingoo-Delivery` or `X-GitHub-Delivery`) within the retention window are deduplicated via `runs.idempotency_key` (returning `200 OK` with the existing `run_id` and `deduplicated: true`). Event name is read from `X-Flamingoo-Event`, `X-GitHub-Event`, or `X-Gitea-Event` (in that precedence order). Webhook triggers filter by event name (e.g., `push`, `pull_request`) and branch glob patterns (e.g., `refs/heads/main`, `refs/tags/v*`). For `push`, match against payload `ref`. For `pull_request`, trigger only for allowed actions (default `["opened", "synchronize", "reopened"]`; ignoring `closed`, `labeled`, etc.) and match against `refs/heads/<pull_request.base.ref>`.
- **FR-09 (`MUST`) — Concurrency Group Enforcement:** If a pipeline specifies `concurrency.group` (supporting template substitution for `${{ trigger.ref_name }}` and `${{ trigger.type }}`; an empty `trigger.ref_name` renders as `"default"`):
  - When `cancel_in_progress: true`, creating a new run transitions existing `queued` runs in the same group directly to `cancelled` and existing `running` runs to `cancelling`, while queuing the new run once cancellation is recorded.
  - When `cancel_in_progress: false` (default), at most `max_parallel` (default `1`) runs in the group may occupy active slots, defined strictly as `state IN ('running', 'cancelling') OR (state = 'queued' AND wait_reason IS NULL)`. Excess runs remain in `queued` state with `wait_reason = "concurrency_group"`, and **all** of their `job_runs` remain in `blocked` state until the run-finalizing SQLite write transaction atomically promotes the next eligible waiting run (FIFO `priority DESC, queued_at ASC, id ASC`), clears `wait_reason`, and moves its root jobs `blocked -> queued`.

### 3.3 Scheduling, Queueing, and DAG Execution

- **FR-10 (`MUST`) — Persistent Build Queue:** All runnable jobs are persisted in SQLite (`job_runs` with `state = 'queued'`). Dispatcher selects queued jobs ordered by `priority DESC, queued_at ASC, id ASC`. An in-memory dispatch index of queued `(job_run_id, required_labels, priority, queued_at)` is rebuilt from SQLite on boot to avoid `O(Q)` JSON scans on the single writer connection; SQLite remains the sole authoritative source of truth.
- **FR-11 (`MUST`) — Label Matching & Executor Validation:** Every job specifies `runs_on` labels (non-empty list). If `image` is set and `runs_on` is omitted, `runs_on` defaults to `["self-hosted", "linux", "docker"]`; otherwise `["self-hosted", "linux", "shell"]`. Setting `executor: shell` alongside `image` or `executor: docker` without `image` is rejected at parse time. A job may only be leased to a runner with `status IN ('online', 'busy')`, available slot (`derived_active_jobs < max_concurrency`), and whose **server-stored** `runners.labels_json` is a superset of the job's `runs_on` labels. Client-supplied labels in `/poll` are never trusted.
- **FR-12 (`MUST`) — Dependency Resolution & Failure Propagation:**
  - Root jobs (empty `needs`) enter `queued` when their parent run is eligible (not waiting on `concurrency_group`); dependent jobs enter `blocked`.
  - When all upstream `needs` jobs reach `succeeded`, a `blocked` job transitions to `queued`.
  - If any upstream job reaches `failed`, `timed_out`, or `cancelled`, downstream `blocked` jobs transition to `skipped` unless the downstream job declares `if: always()` or `if: failure()`.
- **FR-13 (`MUST`) — Conditional Step and Job Execution:** v1 supports a small, deterministic expression evaluator (no arbitrary JS/eval) supporting `success()`, `failure()` (matches both `failed` and `timed_out`), `always()`, `cancelled()`, string equality (`==`, `!=`), `&&`, `||`, `!`, and references to `env.<NAME>`, `inputs.<NAME>`, `trigger.type`, `trigger.ref_name`.
- **FR-14 (`MUST`) — Step Execution Semantics:** Steps execute sequentially inside the job's workspace. Each step records `started_at`, `finished_at`, `exit_code`, and `state`. A non-zero exit code fails the step and stops subsequent steps unless `continue_on_error: true` or a subsequent step uses `if: always()` / `if: failure()`. Default step timeout is `1800` seconds; default job timeout is `3600` seconds.
- **FR-15 (`MUST`) — Cancellation:** Operators can cancel a run or an individual job via API/UI/CLI. Cancelling a `queued` run transitions it directly to `cancelled` and marks all its `blocked`/`queued` jobs `cancelled`. Cancelling a `running` run transitions it to `cancelling`, marks `blocked`/`queued` jobs `cancelled`, transitions `running`/`assigned` jobs to `cancelling`, sends process-group `SIGTERM` (5s grace) then `SIGKILL` for local jobs, stops/removes Docker containers for container jobs, and signals remote runners via heartbeat response (`cancel_job_ids`).

### 3.4 Executors and Remote Agents

- **FR-16 (`MUST`) — LocalShell Executor & Isolation Boundary:** Executes each step via `/bin/bash -euo pipefail -c <script>` (configurable shell, e.g., `/bin/sh`) inside a freshly created ephemeral job workspace `<workspace_root>/<run_id>/<job_run_id>`, spawned in its own POSIX process group (`process_group(0)`). In default Linux APT installs, `LocalShell` executes inside a separate `flamingoo-agent.service` running as unprivileged user `flamingoo-worker` (isolated from `flamingood`'s UID, `/etc/flamingoo/master.key`, and `flamingoo.db`). Running embedded `LocalShell` inside `flamingood` requires explicit opt-in (`--allow-embedded-shell`) and provides zero secret isolation from the controller.
- **FR-17 (`MUST`) — DockerContainer Executor:** Runs the job inside an isolated Docker container created via Docker Engine API (`bollard`) using the job's declared `image`. Image pulls use a dedicated `image_pull_timeout_seconds` (default `300s`) separate from `job.timeout_seconds`. Mounts only the ephemeral job workspace at `/workspace` (read-write) and optional read-only artifact downloads directory. Container is labeled with `flamingoo.instance_id`, `flamingoo.run_id`, and `flamingoo.job_run_id` and removed after job completion (unless `keep_failed_container` is explicitly enabled in config for debugging).
- **FR-18 (`MUST`) — Runner Lifecycle & Draining:** Runners support registration (enrollment token or admin API), periodic heartbeats (10s default, executed on an independent background task decoupled from step execution and artifact uploads), manual `drain` (stops leasing new jobs while finishing in-flight jobs), `enable`/`disable`, and automatic transition to `offline` after missing 3 consecutive heartbeats (30s grace; active lease expires at 45s, extended by a 60s startup grace window after controller restart/upgrade).

### 3.5 Artifacts, Logs, and Retention

- **FR-19 (`MUST`) — Artifact Upload & Download:** Jobs declaring `artifacts.upload` archive matched files relative to the job workspace (using `globset`, rejecting traversal outside workspace) into a gzipped tar archive (`<data_dir>/artifacts/<run_id>/<artifact_id>.tar.gz`) with recorded `sha256`, `size_bytes`, and `expires_at`. Single-artifact default size limit is `250 MB` (configurable). Uploads stream directly to disk while hashing and validate tar entry safety (rejecting `..`, absolute paths, symlinks/hardlinks, devices, and decompression bombs) **on upload** before finalizing metadata. Runner download requests are strictly scoped to active leases declaring that artifact in `artifacts.download`.
- **FR-20 (`MUST`) — Live Log Streaming, Caps & Replay:** Stdout and stderr lines are tagged with `seq` (monotonic per `job_run`), `timestamp_ms`, `stream` (`stdout` | `stderr` | `system`), `step_id`, and redacted `text`. Defaults enforce a `64 KiB` per-line cap and `50 MB` per-job total log cap (emitting a system truncation notice rather than exhausting disk; after hitting the cap, runners MUST keep draining child stdout/stderr to a discard sink without redacting/persisting to prevent `SIGPIPE` or pipe-buffer deadlocks). Remote log batch uploads are idempotent via monotonic `seq > last_accepted_seq` filtering. Logs write a fixed-width 16-byte `(seq, byte_offset)` sidecar `.idx` file every 100 lines (flushed strictly after `.log.ndjson`) for `O(1)` reconnect seeking; SSE subscribers (`GET /api/v1/job-runs/{id}/logs/stream`) tail the NDJSON file using `tokio::sync::Notify` wakes with `Last-Event-ID: <seq>` or `?from_seq=<seq>`.
- **FR-21 (`MUST`) — Workspace & Disk Pruning:** A periodic janitor task runs every 15 minutes (configurable) and on manual API trigger to:
  1. Remove ephemeral job workspaces after completion (default: immediate cleanup on success, retain failed workspaces for 24 hours).
  2. Delete expired artifacts past `expires_at` and expired logs past `log_expires_at` (marking `deleted_at` / `log_deleted_at`).
  3. Prune oldest non-running artifacts/logs when total `<data_dir>` artifact+log usage exceeds `max_storage_bytes` (default `20 GB`), recording pruning counts in `audit_events`.
  4. Optionally prune unused Docker images pulled by `flamingoo` older than `docker_image_prune_max_age_days` (default `14` days, opt-in when Docker executor is enabled).
  5. Never delete workspaces or artifacts belonging to `running`, `assigned`, or `cancelling` jobs.

### 3.6 Secrets and Audit

- **FR-22 (`MUST`) — Encrypted Secret Management:** Operators can create, rotate (overwrite value), list metadata (never plaintext), and delete secrets scoped either globally (`scope = 'global'`) or to a single pipeline (`scope = 'pipeline'`). Pipeline-scoped secrets override global secrets of the same name during job env injection.
- **FR-23 (`MUST`) — Automatic Log Redaction:** Before any stdout/stderr byte is persisted to disk or emitted over SSE, all injected secret values for that `job_run` must be replaced with `[REDACTED]`. Secrets shorter than `6` bytes are rejected unless `allow_short_secret: true` is passed (values `< 8` bytes emit a warning to avoid noisy false-positive redactions). Redaction covers raw bytes, standard and URL-safe base64 (padded and unpadded), lower/uppercase percent-encoding, JSON-escaped variants (`\"`, `\\`, `\n`), and non-trivial body lines (`>= 16` bytes) of multi-line PEM/SSH secrets.
- **FR-24 (`MUST`) — Audit Events:** All state-changing administrative and security actions (login success/failure, secret create/update/delete, pipeline create/update/delete/toggle, manual run trigger/cancel, webhook accepted/rejected, runner register/drain/disable, janitor prune, startup recovery) must emit an immutable row in `audit_events`.

### 3.7 CLI and Dashboard

- **FR-25 (`MUST`) — Web Dashboard Views:** Plain-JS React dashboard served by `flamingood` providing:
  - Pipelines list, YAML editor/validator, trigger configuration, and manual trigger modal.
  - Queue & Runs view showing live queued/active/completed runs, concurrency waits, and filters.
  - Run Detail view combining interactive React Flow DAG visualization with live streaming step log viewer and cancel/retry actions.
  - Artifacts browser with metadata, SHA-256 checksum, expiry, and download links.
  - Runners management view (labels, slots, heartbeat age, active jobs, drain/undrain).
  - Secrets management view (create/rotate/delete metadata only, never echoing values).
- **FR-26 (`SHOULD`) — Re-run / Retry Failed Run:** Triggering a re-run creates a new run referencing the original `pipeline_version` and `inputs` (full re-run in v1; partial failed-job-only re-run is optional v1.1).
- **FR-27 (`MUST`) — CLI Operations:** `flamingoo-cli` supports `validate <file.yaml>`, `dag <file.yaml>`, `run trigger`, `run cancel`, `run logs --follow`, `secret set/list/rm`, `runner list/drain`, and `agent --server <url> --token <tok> --labels <csv>`.

### 3.8 Linux APT Packaging and Distribution

- **FR-28 (`MUST`) — Linux APT Install:** `flamingoo` must publish GPG-signed `.deb` packages for Linux (`amd64` and `arm64`, Ubuntu 22.04/24.04 LTS and Debian 12) so operators can install the full local controller stack via `sudo apt install flamingoo` or install only the remote worker/client via `sudo apt install flamingoo-cli`.
- **FR-29 (`MUST`) — Safe In-Place APT Upgrade & Purge:** Running `sudo apt update && sudo apt upgrade` must upgrade binaries cleanly without overwriting `/etc/flamingoo/flamingood.toml` (marked as `conffile`) or `/etc/flamingoo/master.key`, trigger `systemctl try-restart flamingood.service` so forward-only SQLite migrations and startup reconciliation execute automatically, preserve all data under `/var/lib/flamingoo` on `apt remove`, and delete config/data/master key only on `apt purge`.

---

## 4. Non-Functional Requirements

| ID | Category | Target / Guarantee | Verification Method |
|---|---|---|---|
| NFR-01 | Durability & Crash Recovery | On `SIGKILL` or host reboot, restarting `flamingood` completes startup reconciliation in < 5s for 1,000 in-flight/queued rows. Zero runs remain permanently stuck in `running`/`assigned`/`cancelling`. | Kill-9 integration test during active shell and Docker jobs |
| NFR-02 | Log Latency & Throughput | End-to-end latency from child stdout write to SSE delivery <= 250ms (p95) at 1,000 lines/s. Logs enforce a `64 KiB` line cap and `50 MB` per-job cap; SSE tails NDJSON via `Notify` + offset sidecar index with zero subscribe-vs-replay gaps. | Load test emitting 50,000 lines across 4 concurrent jobs + runaway `yes` cap test |
| NFR-03 | Secret Confidentiality | Zero plaintext secret bytes in SQLite `.db`, `-wal`, `-shm`, NDJSON logs, SSE streams, HTTP responses, or `audit_events`. Default local `flamingoo-agent.service` runs under `flamingoo-worker` UID isolated from `master.key` and `flamingoo.db`. | Automated grep/scan test over data dir + cross-UID permission check |
| NFR-04 | Process-Group Cancellation | Cancelling a job spawning grandchild processes (e.g., `bash -> sleep 300 &`) terminates the entire process group within `grace_seconds + 2s` (default <= 7s). Zero orphaned child processes or zombies remain. | Integration test inspecting `/proc` and process group table |
| NFR-05 | Disk & Workspace Hygiene | Disk pruning keeps `<data_dir>` usage within `max_storage_bytes` + 1 active artifact max size, and never deletes active workspaces. | Unit/integration test with synthetic timestamps and quota cap |
| NFR-06 | Async Runtime Hygiene | Zero synchronous blocking file/DB/crypto calls longer than 1ms on Tokio worker threads; CPU-heavy Argon2id hashing and tar/gzip archiving run on `tokio::task::spawn_blocking`. | Code review + Tokio runtime console/latency smoke test |
| NFR-07 | API Responsiveness | Control-plane REST endpoints (non-upload, non-SSE) respond in <= 50ms (p95) under 4 concurrent builds on reference Ubuntu laptop hardware. | Smoke benchmark under active build load |
| NFR-08 | Single-Node Scale Ceiling | Tested up to 50 pipelines, 10,000 retained runs, 100,000 `job_runs`, 16 concurrent jobs across 4 runners with WAL size bounded via passive checkpointing. | Seeded DB query plan check (`EXPLAIN QUERY PLAN`) and load test |
| NFR-09 | Security Defaults | Default bind `127.0.0.1:8080`. Master key file permissions must be `0600` (refuse startup if group/world-readable on Unix unless explicitly overridden). CSRF header enforced for cookie-authenticated mutations. | Security unit & API smoke tests |
| NFR-10 | Portability & Build | Clean build on Ubuntu 22.04/24.04 LTS x86_64 and arm64 using stable Rust toolchain and Node.js 20+ LTS. Zero TypeScript compiler dependency. | CI / local clean-build check |
| NFR-11 | Accessibility & Localization | All documentation, source code, comments, logs, and API error messages are strictly English-only with zero emojis. | Static grep check in review |
| NFR-12 | Linux-Only Packaging Scope | v1 targets Linux exclusively (`amd64` and `arm64` `.deb` packages with `systemd`). Windows and macOS installers are out of scope for v1. | Release workflow matrix and clean container install/upgrade test |

---

## 5. Canonical `flamingoo` YAML Workflow Schema and Example

Every field below maps 1:1 to `flamingoo_core::pipeline::PipelineSpec` (`#[serde(deny_unknown_fields)]`).

### 5.1 Field Summary

- `schema_version` (`u32`, required): Must be `1`.
- `name` (`String`, required): Human-readable pipeline name (1..=120 chars).
- `description` (`Option<String>`): Optional short summary.
- `on` (required): Trigger definitions (`manual`, `schedule`, `webhook`). At least one trigger mode must be defined. Note: `serde_yaml_ng` (YAML 1.2) treats unquoted `on` as a string key; quote as `"on"` only if passing workflows through strict YAML 1.1 tooling such as PyYAML.
- `concurrency` (`Option<ConcurrencySpec>`): `group`, `cancel_in_progress` (default `false`), `max_parallel` (default `1`).
- `env` (`BTreeMap<String, String>`): Pipeline-level default environment variables (non-secret; merged before job/step env).
- `jobs` (`BTreeMap<String, JobSpec>`, required, non-empty):
  - `name` (`Option<String>`): Display label for UI/DAG nodes.
  - `runs_on` (`Vec<String>`): Required runner label superset. Defaults to `["self-hosted", "linux", "docker"]` when `image` is set, otherwise `["self-hosted", "linux", "shell"]`.
  - `image` (`Option<String>`): Required when `executor: docker` or `"docker"` is in `runs_on`; rejected when `executor: shell`.
  - `executor` (`Option<ExecutorKind>`): `"shell"` or `"docker"` (inferred from `image`/`runs_on` if omitted).
  - `image_pull_timeout_seconds` (`Option<u64>`, default `300`): Separate timeout for Docker image pulls.
  - `needs` (`Vec<String>`): Upstream job IDs that must complete first.
  - `if` (`Option<String>`): Job-level expression (default `"success()"`).
  - `timeout_seconds` (`u64`, default `3600`): Hard job timeout.
  - `env` (`BTreeMap<String, String>`): Job-level env vars.
  - `secrets` (`Vec<String>`): Explicit allowlist of secret names to inject into this job (principle of least privilege).
  - `working_dir` (`Option<String>`): Relative subdirectory inside the ephemeral job workspace.
  - `artifacts`:
    - `download` (`Vec<ArtifactDownloadSpec>`): `{ name, from_job, path }` fetched from upstream `needs` jobs before step 1.
    - `upload` (`Vec<ArtifactUploadSpec>`): `{ name, paths, retention_days, if_no_files_found }` archived after steps succeed (or per `when`).
  - `steps` (`Vec<StepSpec>`, required, non-empty):
    - `id` (`String`, required, unique within job).
    - `name` (`String`, required).
    - `run` (`String`, required): Shell script body.
    - `shell` (`Option<String>`, default `"/bin/bash -euo pipefail -c"`).
    - `working_dir` (`Option<String>`): Relative subdirectory inside job workspace.
    - `env` (`BTreeMap<String, String>`).
    - `if` (`Option<String>`, default `"success()"`).
    - `timeout_seconds` (`Option<u64>`, default `1800`).
    - `continue_on_error` (`bool`, default `false`).

### 5.2 Canonical Example Workflow

```yaml
schema_version: 1
name: rust-service-ci
description: Build, test, package, and verify release artifacts on Ubuntu Linux.

on:
  manual:
    enabled: true
    inputs:
      release_channel:
        description: Target channel label for packaging
        default: staging
        required: false
  schedule:
    - cron: "0 3 * * 1-5"
      ref_name: main
      enabled: true
  webhook:
    enabled: true
    events:
      - push
      - pull_request
    branches:
      - main
      - release/*

concurrency:
  group: "rust-service-ci-${{ trigger.ref_name }}"
  cancel_in_progress: true
  max_parallel: 1

env:
  CARGO_TERM_COLOR: never
  RUST_BACKTRACE: "1"
  APP_ENV: ci

jobs:
  lint:
    name: Format and Clippy
    runs_on:
      - self-hosted
      - linux
      - docker
    executor: docker
    image: rust:1.82-bookworm
    timeout_seconds: 900
    steps:
      - id: checkout
        name: Clone repository
        run: |
          git clone --depth 1 --branch "${FLAMINGOO_REF_NAME}" "https://github.com/example/service.git" .
      - id: fmt
        name: Check formatting
        run: cargo fmt --all -- --check
      - id: clippy
        name: Run clippy
        run: cargo clippy --workspace --all-targets -- -D warnings

  unit_tests:
    name: Unit and Integration Tests
    runs_on:
      - self-hosted
      - linux
      - docker
    executor: docker
    image: rust:1.82-bookworm
    timeout_seconds: 1800
    env:
      SQLITE_TMPDIR: /tmp
    secrets:
      - TEST_WEBHOOK_HMAC_KEY
    steps:
      - id: checkout
        name: Clone repository
        run: |
          git clone --depth 1 --branch "${FLAMINGOO_REF_NAME}" "https://github.com/example/service.git" .
      - id: test
        name: Execute workspace tests
        run: cargo test --workspace --locked
        timeout_seconds: 1200

  build_release:
    name: Build Release Binary
    needs:
      - lint
      - unit_tests
    runs_on:
      - self-hosted
      - linux
      - shell
    executor: shell
    timeout_seconds: 1800
    env:
      RELEASE_CHANNEL: "${{ inputs.release_channel }}"
    steps:
      - id: checkout
        name: Clone repository
        run: |
          git clone --depth 1 --branch "${FLAMINGOO_REF_NAME}" "https://github.com/example/service.git" .
      - id: compile
        name: Compile release artifact
        run: |
          cargo build --release --locked
          mkdir -p dist
          cp target/release/service dist/service
          sha256sum dist/service > dist/service.sha256
    artifacts:
      upload:
        - name: service-linux-x86_64
          paths:
            - dist/service
            - dist/service.sha256
          retention_days: 14
          if_no_files_found: error

  smoke_verify:
    name: Verify Packaged Binary
    needs:
      - build_release
    runs_on:
      - self-hosted
      - linux
      - shell
    executor: shell
    timeout_seconds: 600
    secrets:
      - DEPLOY_NOTIFY_TOKEN
    artifacts:
      download:
        - name: service-linux-x86_64
          from_job: build_release
          path: pkg
    steps:
      - id: checksum
        name: Validate SHA-256 checksum
        run: |
          cd pkg
          sha256sum -c service.sha256
      - id: version_check
        name: Check binary version output
        run: ./pkg/service --version
      - id: notify_failure
        name: Record failure marker
        if: failure()
        continue_on_error: true
        run: |
          echo "Smoke verification failed for run ${FLAMINGOO_RUN_ID}" >&2
```

### 5.3 Standard Injected Runtime Environment Variables

Every step receives the following reserved variables (cannot be overridden by pipeline `env` or secrets):
- `FLAMINGOO_RUN_ID`: UUIDv7 string of the current run.
- `FLAMINGOO_RUN_NUMBER`: Monotonic integer per pipeline.
- `FLAMINGOO_PIPELINE_ID`: UUIDv7 string of the pipeline.
- `FLAMINGOO_PIPELINE_SLUG`: URL-safe pipeline slug.
- `FLAMINGOO_JOB_ID`: Logical job key from YAML.
- `FLAMINGOO_JOB_RUN_ID`: UUIDv7 string of the `job_runs` row.
- `FLAMINGOO_STEP_ID`: Logical step key from YAML.
- `FLAMINGOO_TRIGGER_TYPE`: `manual`, `cron`, or `webhook`.
- `FLAMINGOO_REF_NAME`: Branch/tag/ref associated with the run (empty string if none).
- `FLAMINGOO_WORKSPACE`: Absolute path to the ephemeral workspace inside the executor (`/workspace` for Docker containers).
