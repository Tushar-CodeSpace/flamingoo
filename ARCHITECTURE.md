# flamingoo v1 Architecture Specification

## 1. High-Level System Architecture

`flamingoo` runs as a single controller process (`flamingood`) backed by SQLite (WAL mode) and local filesystem storage for logs, artifacts, and ephemeral workspaces. By default in Linux APT installs, local build execution runs in a separate `flamingoo-agent.service` (`flamingoo-worker` UID) polling outbound over loopback HTTP; embedded `LocalShell` execution inside `flamingood` is strictly opt-in (`--allow-embedded-shell`). Optional remote worker agents (`flamingoo-cli agent`) connect outbound via HTTP/HTTPS long-polling.

```mermaid
flowchart TD
    subgraph clients["External Clients"]
        browser["Web Browser (React JS UI)"]
        cli["flamingoo-cli"]
        git["Git Provider (Webhook)"]
    end

    subgraph controller["flamingood (Controller Process)"]
        http["Axum HTTP Server (Auth, CSRF, HMAC, REST /api/v1, SSE, Static UI)"]
        pipeline["Pipeline Service (PipelineParser, DagPlanner, SecretVault)"]
        scheduler["Cron Scheduler Loop (UTC cron evaluator, idempotency keys)"]
        events["Event Hub (Broadcast bus, per-job SSE log fanout)"]
        dispatcher["Dispatcher and JobQueue (Concurrency caps, priority FIFO, label matcher, lease reaper)"]
        local["Embedded Local Runner (LocalShell pgid, DockerContainer bollard, SecretRedactor)"]
        remote_api["Remote Agent Endpoints (/poll, /heartbeat, /logs, /artifacts, /done)"]
        storage["Storage Layer and Janitor (SQLite WAL via sqlx, workspaces, artifacts, logs, flock)"]
    end

    subgraph remote["Remote Host"]
        agent["flamingoo-cli agent (LocalShell / Docker, labels)"]
    end

    browser -->|"HTTP / SSE"| http
    cli -->|"HTTP + Bearer"| http
    git -->|"POST + HMAC"| http

    http --> pipeline
    http --> scheduler
    events -->|"SSE streams"| http

    pipeline --> dispatcher
    scheduler --> dispatcher

    dispatcher --> local
    dispatcher --> remote_api
    dispatcher --> storage

    local --> events
    remote_api --> events
    local --> storage

    agent -->|"Outbound HTTP / HTTPS"| remote_api
```

---

## 2. Repository and Cargo Workspace Layout

```text
flamingoo/
├── Cargo.toml                        # Workspace manifest and shared dependency versions
├── Cargo.lock
├── REQUIREMENTS.md
├── ARCHITECTURE.md
├── AGENTS.md
├── config/
│   └── flamingood.example.toml       # Sample controller configuration
├── migrations/
│   └── 0001_init.sql                 # Initial SQLite DDL (embedded via sqlx::migrate!)
├── crates/
│   ├── flamingoo-core/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── error.rs              # Typed CoreError enum (thiserror)
│   │       ├── ids.rs                # Newtype UUIDv7 wrappers (PipelineId, RunId, ...)
│   │       ├── pipeline/
│   │       │   ├── mod.rs
│   │       │   ├── schema.rs         # PipelineSpec, JobSpec, StepSpec, ArtifactSpec
│   │       │   ├── parser.rs         # PipelineParser trait + SerdeYamlParser
│   │       │   ├── expr.rs           # Safe deterministic expression evaluator
│   │       │   └── dag.rs            # DagPlanner trait + KahnDagPlanner
│   │       ├── state.rs              # Run/Job/Step/Runner state enums & transition guards
│   │       ├── queue.rs              # JobQueue trait + SqliteJobQueue
│   │       ├── storage/
│   │       │   ├── mod.rs
│   │       │   ├── db.rs             # Dual SQLite pool setup, WAL pragmas, migrations
│   │       │   ├── repo_pipelines.rs # Pipeline & trigger CRUD
│   │       │   ├── repo_runs.rs      # Run, job_run, step_run persistence
│   │       │   ├── repo_runners.rs   # Runner registry, heartbeats, leases
│   │       │   ├── repo_artifacts.rs # Artifact metadata queries
│   │       │   ├── repo_secrets.rs   # Encrypted secret blob storage
│   │       │   └── repo_audit.rs     # Immutable audit log appends
│   │       ├── security/
│   │       │   ├── mod.rs
│   │       │   ├── crypto.rs         # XChaCha20-Poly1305 vault + key loader
│   │       │   ├── hmac.rs           # Constant-time webhook signature verification
│   │       │   ├── password.rs       # Argon2id hashing/verification (spawn_blocking)
│   │       │   └── redactor.rs       # Streaming Aho-Corasick secret redactor
│   │       ├── workspace/
│   │       │   ├── mod.rs
│   │       │   ├── manager.rs        # Ephemeral workspace creation, path guards, cleanup
│   │       │   ├── artifacts.rs      # tar.gz upload/extract with traversal protection
│   │       │   └── logs.rs           # Append-only NDJSON log writer & seq reader
│   │       └── runner/
│   │           ├── mod.rs            # Runner trait, RunnerContext, JobExecutionReport
│   │           ├── shell.rs          # LocalShellRunner (process_group, SIGTERM/SIGKILL)
│   │           └── docker.rs         # DockerContainerRunner (bollard over Unix socket)
│   ├── flamingood/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs               # CLI args, flock, tracing init, graceful shutdown
│   │       ├── config.rs             # TOML + env config loader with validation
│   │       ├── recovery.rs           # Startup reconciliation engine
│   │       ├── scheduler.rs          # UTC cron scheduler loop
│   │       ├── dispatcher.rs         # Queue dispatch, concurrency groups, lease reaper
│   │       ├── janitor.rs            # Periodic workspace/artifact/log disk pruning
│   │       ├── embedded_runner.rs    # In-process runner loop sharing Runner trait
│   │       ├── events.rs             # Tokio broadcast hub for SSE logs & run updates
│   │       ├── auth.rs               # Session cookies, CSRF check, bearer/runner auth
│   │       ├── static_assets.rs      # Serve ui/dist or rust-embed (feature = "embed-ui")
│   │       └── api/
│   │           ├── mod.rs            # Axum Router composition & error mapping
│   │           ├── auth.rs           # /login, /logout, /me
│   │           ├── pipelines.rs      # CRUD, validate, toggle, manual trigger
│   │           ├── webhooks.rs       # HMAC-verified webhook ingress
│   │           ├── runs.rs           # List, inspect, cancel, rerun, DAG status
│   │           ├── logs.rs           # SSE stream + paginated JSON log fetch
│   │           ├── artifacts.rs      # List, inspect, download, agent upload
│   │           ├── runners.rs        # Register, list, drain, poll, heartbeat, complete
│   │           ├── secrets.rs        # Metadata list, upsert, delete
│   │           └── system.rs         # /healthz, /readyz, /metrics, /audit-events
│   └── flamingoo-cli/
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs               # clap entrypoint
│           ├── client.rs             # reqwest API client with bearer token
│           ├── commands/
│           │   ├── mod.rs
│           │   ├── pipeline.rs       # validate, dag, push
│           │   ├── run.rs            # trigger, list, status, cancel, logs --follow
│           │   ├── secret.rs         # set (stdin), list, rm
│           │   └── runner.rs         # list, drain, undrain
│           └── agent.rs              # Outbound polling worker daemon using flamingoo-core
└── ui/
    ├── package.json                  # React 18, Vite, @xyflow/react, lucide-react
    ├── vite.config.js                # Proxies /api to http://127.0.0.1:8080 in dev
    ├── index.html
    └── src/
        ├── main.jsx
        ├── App.jsx
        ├── api/
        │   └── client.js             # fetch wrapper, CSRF header, SSE helper
        ├── styles/
        │   ├── tokens.css            # Color, spacing, typography variables
        │   └── app.css
        ├── components/
        │   ├── Layout.jsx            # Sidebar + top health/queue indicator bar
        │   ├── StatusBadge.jsx
        │   ├── DagCanvas.jsx         # @xyflow/react custom job nodes & edges
        │   ├── LogViewer.jsx         # Virtualized-feel streaming log pane w/ step filter
        │   └── ConfirmDialog.jsx
        └── pages/
            ├── LoginPage.jsx
            ├── PipelinesPage.jsx
            ├── RunsPage.jsx
            ├── RunDetailPage.jsx     # Split DAG canvas + live step log drawer
            ├── ArtifactsPage.jsx
            ├── RunnersPage.jsx
            └── SecretsPage.jsx
```

Dependency direction (enforced strictly):
- `flamingoo-core` has zero dependency on `axum`, `clap`, `reqwest`, or `tower-http`.
- `flamingood` depends on `flamingoo-core`.
- `flamingoo-cli` depends on `flamingoo-core` (for local YAML/DAG validation and `agent` runners) and `reqwest`.
- `ui/` communicates strictly with `flamingood` over `/api/v1/*`.

### 2.1 Crate Selection Rationale

| Concern | Crate / Package | Notes |
|---|---|---|
| Async runtime | `tokio` | Multi-thread runtime for `flamingood` and `flamingoo-cli agent`. |
| HTTP / SSE | `axum`, `tower`, `tower-http` | Native SSE (`axum::response::Sse`), clean extractor typing. |
| SQLite | `sqlx` (`sqlite`, `runtime-tokio`, `migrate`) | Embedded compile-time/runtime migrations; dual-pool WAL setup. |
| YAML / JSON | `serde`, `serde_yaml_ng`, `serde_json` | Strict schema parsing via `deny_unknown_fields`. |
| Docker | `bollard` | Native async Docker Engine API over Unix socket; zero shell escaping risk. |
| Crypto | `chacha20poly1305`, `argon2`, `hmac`, `sha2`, `subtle`, `rand` | Standard audited RustCrypto crates. |
| Log Redaction | `aho-corasick` | Linear-time multi-secret scanning with sliding overlap buffer. |
| Cron | `cron` + `chrono` | UTC-only cron schedule evaluation. |
| File Locking / Proc | `fs2` (or `nix` `flock`), `nix` (`signal`, `unistd`) | Process groups, `SIGTERM`/`SIGKILL`, PID start-time verification. |
| Archive / Globs | `tar`, `flate2`, `globset`, `walkdir` | Safe archive creation and traversal-checked extraction. |
| IDs | `uuid` (`v7`, `serde`) | Time-ordered UUIDv7 keys for index locality in SQLite B-trees. |
| Observability | `tracing`, `tracing-subscriber` | Structured JSON or pretty logs with correlation fields (`run_id`, `job_run_id`). |
| Static UI | `rust-embed` (optional feature `embed-ui`) | Single-binary deployment when enabled; disk serve from `ui/dist` in dev. |
| Frontend | `react`, `react-dom`, `vite`, `@xyflow/react`, `lucide-react` | Plain JavaScript (`.js`/`.jsx`), no TypeScript. |

---

## 3. Core Rust Traits and Domain Contracts

All traits live in `flamingoo-core` and use `async_trait` (or native async fn in trait where object safety is not required; `async_trait` is used for `dyn Runner` and `dyn JobQueue` object safety).

### 3.1 `PipelineParser`

```rust
use std::collections::BTreeMap;
use crate::error::CoreError;
use crate::pipeline::schema::PipelineSpec;

#[derive(Debug, Clone)]
pub struct ParsedPipeline {
    pub spec: PipelineSpec,
    pub canonical_json: String,
    pub content_hash: String, // lowercase hex SHA-256 of canonical_json
    pub warnings: Vec<String>,
}

pub trait PipelineParser: Send + Sync {
    /// Parses and validates raw YAML bytes (rejects > 256 KiB, unknown keys,
    /// invalid IDs, duplicate step IDs, and invalid cron expressions).
    fn parse(&self, yaml_src: &str) -> Result<ParsedPipeline, CoreError>;
}

/// Validates a safe expression string (`if:` clauses) against an immutable context.
#[derive(Debug, Clone)]
pub struct ExprContext {
    /// `JobRunState::TimedOut` maps to `ExprStatus::Failure` so `if: failure()` catches timeouts.
    pub status: ExprStatus, // Success | Failure | Cancelled
    pub env: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, String>,
    pub trigger_type: String,
    pub trigger_ref_name: String,
}
```

### 3.2 `DagPlanner`

```rust
use std::collections::BTreeMap;
use crate::error::CoreError;
use crate::pipeline::schema::PipelineSpec;

#[derive(Debug, Clone)]
pub struct DagPlan {
    /// Deterministic topological order (lexicographical tie-break for stability).
    pub topo_order: Vec<String>,
    /// Execution waves (jobs in the same wave have no mutual dependency).
    pub layers: Vec<Vec<String>>,
    /// Direct upstream dependencies per job ID.
    pub dependencies: BTreeMap<String, Vec<String>>,
    /// Direct downstream dependents per job ID.
    pub dependents: BTreeMap<String, Vec<String>>,
    /// Root jobs (empty `needs`) eligible to queue immediately.
    pub roots: Vec<String>,
}

pub trait DagPlanner: Send + Sync {
    /// Validates references, rejects self-loops and cycles via Kahn's algorithm,
    /// enforces v1 limits (<= 128 jobs, <= 512 edges), and builds `DagPlan`.
    fn plan(&self, spec: &PipelineSpec) -> Result<DagPlan, CoreError>;

    /// Given terminal/active states of all jobs in a run, returns:
    /// - job IDs newly eligible to transition `blocked -> queued`
    /// - job IDs to transition `blocked -> skipped`
    fn evaluate_transitions(
        &self,
        plan: &DagPlan,
        spec: &PipelineSpec,
        states: &BTreeMap<String, JobRunState>,
    ) -> DagTransitions;
}

#[derive(Debug, Default, Clone)]
pub struct DagTransitions {
    pub to_queue: Vec<String>,
    pub to_skip: Vec<String>,
}
```

### 3.3 `JobQueue`

```rust
use chrono::{DateTime, Utc};
use crate::error::CoreError;
use crate::ids::{JobRunId, RunId, RunnerId};

#[derive(Debug, Clone)]
pub struct LeasedJob {
    pub job_run_id: JobRunId,
    pub run_id: RunId,
    pub pipeline_id: PipelineId,
    pub job_key: String,
    pub lease_token: String,
    pub lease_expires_at: DateTime<Utc>,
    pub spec: JobSpec,
    pub run_env: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, String>,
    pub trigger_type: String,
    pub ref_name: String,
    pub required_labels: Vec<String>,
}

/// Wire payload returned exclusively to the authenticated runner owning the lease.
/// Deliberately omits `#[derive(Debug)]` so decrypted secrets cannot leak in logs.
pub struct LeasedJobPayload {
    pub job: LeasedJob,
    pub secrets: BTreeMap<String, zeroize::Zeroizing<String>>,
}

#[async_trait::async_trait]
pub trait JobQueue: Send + Sync {
    /// Atomically selects and leases up to `requested_slots` queued jobs matching
    /// the runner's **server-stored** `labels_json` (superset) while respecting
    /// global concurrency caps and `max_concurrency - derived_active_jobs`.
    /// Ordered by `priority DESC, queued_at ASC, id ASC`.
    /// Routed through a single in-process `Dispatcher` actor holding the in-memory
    /// dispatch index; index mutations occur strictly after SQLite commit succeeds.
    async fn lease_next(
        &self,
        runner_id: RunnerId,
        requested_slots: u32,
        global_active_cap: u32,
        lease_ttl_secs: u64,
    ) -> Result<Vec<LeasedJobPayload>, CoreError>;

    /// Extends active leases held by `runner_id` and returns any job IDs
    /// whose desired state is now `cancelling`.
    async fn renew_leases(
        &self,
        runner_id: RunnerId,
        active_job_ids: &[JobRunId],
        lease_ttl_secs: u64,
    ) -> Result<Vec<JobRunId>, CoreError>;

    /// Reclaims expired leases on remote/stale runners and transitions them to failed.
    async fn reclaim_expired_leases(&self, now: DateTime<Utc>) -> Result<Vec<JobRunId>, CoreError>;

    /// Marks a job `cancelling` (if running/assigned) or `cancelled` (if queued/blocked).
    async fn request_cancel(&self, job_run_id: JobRunId, reason: &str) -> Result<JobRunState, CoreError>;
}
```

### 3.4 `Runner` (`LocalShell`, `DockerContainer`)

```rust
use std::path::PathBuf;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerKind {
    LocalShell,
    DockerContainer,
}

#[derive(Debug, Clone)]
pub struct LogEvent {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub stream: LogStream, // Stdout | Stderr | System
    pub step_id: Option<String>,
    pub text: String,      // Always redacted before leaving the runner
}

/// Deliberately omits `#[derive(Debug)]` so decrypted secrets cannot leak via `{:?}`.
#[derive(Clone)]
pub struct RunnerContext {
    pub instance_id: String,
    pub leased_job: LeasedJob,
    pub workspace_dir: PathBuf,
    pub artifact_download_dir: PathBuf,
    pub decrypted_secrets: BTreeMap<String, zeroize::Zeroizing<String>>, // Never logged or persisted
    pub log_tx: mpsc::Sender<LogEvent>,
    pub cancel: CancellationToken,
    pub grace_period_secs: u64,
    /// Callback invoked immediately after child process/container creation so
    /// the controller can persist PID/PGID/start_ticks or container_id for crash recovery.
    pub handle_reporter: mpsc::Sender<RuntimeHandle>,
}

#[derive(Debug, Clone)]
pub enum RuntimeHandle {
    Process { pid: i32, pgid: i32, start_ticks: u64 },
    Container { container_id: String },
}

#[derive(Debug, Clone)]
pub struct StepOutcome {
    pub step_id: String,
    pub state: StepRunState,
    pub exit_code: Option<i32>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub log_start_seq: u64,
    pub log_end_seq: u64,
}

#[derive(Debug, Clone)]
pub struct JobExecutionReport {
    pub final_state: JobRunState, // Succeeded | Failed | Cancelled | TimedOut
    pub exit_code: Option<i32>,
    pub failure_reason: Option<String>,
    pub steps: Vec<StepOutcome>,
}

#[async_trait::async_trait]
pub trait Runner: Send + Sync {
    fn kind(&self) -> RunnerKind;
    fn capabilities(&self) -> &[String];
    async fn execute(&self, ctx: RunnerContext) -> Result<JobExecutionReport, CoreError>;
    /// Force-terminates an execution handle during crash reconciliation or urgent abort.
    async fn force_cleanup(&self, handle: &RuntimeHandle, grace_secs: u64) -> Result<(), CoreError>;
}
```

Future executors (such as `SshExecutor`) implement this same `Runner` trait without changing `JobQueue`, `DagPlanner`, or `Dispatcher`.

---

## 4. State Machines and Lifecycles

All state transitions are validated in `flamingoo_core::state` inside SQLite write transactions using `WHERE state = <expected_from>` guards so concurrent workers or cancellation requests cannot corrupt terminal states.

### 4.1 `RunState`

```mermaid
stateDiagram-v2
    [*] --> pending
    pending --> queued
    queued --> running
    queued --> cancelled
    running --> succeeded
    running --> failed
    running --> timed_out
    running --> cancelling
    cancelling --> cancelled
    succeeded --> [*]
    failed --> [*]
    timed_out --> [*]
    cancelled --> [*]
```

Terminal states (immutable): `succeeded`, `failed`, `cancelled`, `timed_out`.

Rules:
- A run transitions `pending -> queued` immediately if concurrency group allows, otherwise remains `queued` with `wait_reason = "concurrency_group"`.
- A run transitions `queued -> running` when its first job is assigned to a runner.
- When all `job_runs` reach terminal states:
  - If run was `cancelling`, final state is `cancelled`.
  - Else if any job is `timed_out` (and not ignored), final state is `timed_out`.
  - Else if any job is `failed`, final state is `failed`.
  - Else if any job is `cancelled`, final state is `cancelled`.
  - Else final state is `succeeded`.

### 4.2 `JobRunState`

```mermaid
stateDiagram-v2
    [*] --> blocked
    [*] --> queued
    blocked --> queued
    blocked --> skipped
    blocked --> cancelled
    queued --> assigned
    queued --> cancelled
    assigned --> running
    assigned --> cancelling
    running --> succeeded
    running --> failed
    running --> timed_out
    running --> cancelling
    cancelling --> cancelled
    succeeded --> [*]
    failed --> [*]
    timed_out --> [*]
    skipped --> [*]
    cancelled --> [*]
```

Terminal states (immutable): `succeeded`, `failed`, `cancelled`, `skipped`, `timed_out`.

Note on `assigned`: distinguishes a leased job currently downloading artifacts or pulling a Docker image from `running` (step 1 started).

### 4.3 `StepRunState`

```mermaid
stateDiagram-v2
    [*] --> pending
    pending --> running
    pending --> skipped
    pending --> cancelled
    running --> succeeded
    running --> failed
    running --> timed_out
    running --> cancelled
    succeeded --> [*]
    failed --> [*]
    timed_out --> [*]
    skipped --> [*]
    cancelled --> [*]
```

### 4.4 `RunnerStatus`

- `online`: Heartbeat fresh (< 30s), derived `active_jobs < max_concurrency`, accepting leases.
- `busy`: Heartbeat fresh (< 30s), derived `active_jobs >= max_concurrency`.
- `draining`: Operator requested drain; finishes active jobs, refuses new leases.
- `offline`: Missed heartbeats (>= 30s). Auto-recovers to `online` (or `draining`) on next valid heartbeat.
- `disabled`: Administratively blocked; cannot poll leases or execute jobs until re-enabled.

Note: `active_jobs` is **not** stored as a denormalized column on `runners`; it is derived from `SELECT COUNT(*) FROM job_runs WHERE runner_id = ? AND state IN ('assigned','running','cancelling')` using `idx_job_runs_runner_active` to eliminate counter drift during crash recovery and lease expiry.

---

## 5. Startup Reconciliation (Crash / Restart Recovery)

Before `flamingood` binds its HTTP listener or starts the cron scheduler, `recovery::reconcile()` executes deterministically:

1. **Exclusive Process Lock:** Acquire non-blocking exclusive `flock` on `<data_dir>/flamingood.lock`. Exit with status 1 if another `flamingood` owns the directory.
2. **Database Integrity:** Open dual SQLite pools (`writer = 1`, `reader = 4`), apply WAL pragmas, run `sqlx::migrate!`, execute `PRAGMA foreign_key_check` (abort startup if non-empty).
3. **Inspect In-Flight Records:** Query all `runs` in `('running', 'cancelling')` and all `job_runs` in `('assigned', 'running', 'cancelling')` joined with their assigned `runners.is_embedded`.
4. **Embedded Local Runner Recovery:**
   - If `runtime_pid` and `runtime_pgid` are recorded, read `/proc/<pid>/stat` field 22 (`starttime`). Only signal `-pgid` if the process still exists AND `starttime == runtime_start_ticks` (defeats Linux PID reuse).
   - Send `SIGTERM` to `-pgid`, wait up to `grace_period_secs` (5s), then `SIGKILL` to `-pgid`.
   - If `runtime_container_id` is recorded (or any Docker container carries label `flamingoo.instance_id == config.instance_id`), issue Docker stop + force remove.
   - Transition the job to `cancelled` (if previously `cancelling`) or `failed` (`failure_reason = "controller_restarted"`). Mark any `running` `step_runs` as `failed`/`cancelled` with `finished_at = now`.
5. **Remote Runner Recovery (With Startup Grace Window):**
   - Extend remote in-flight leases by `remote_lease_startup_grace_secs` (default `60s`) on controller boot/upgrade so healthy remote agents completing work during an `apt upgrade` restart are not erroneously reaped.
   - Only after the grace window expires are unrenewed remote jobs transitioned to `failed` (`failure_reason = "runner_lease_expired"`), and their runners marked `offline`.
6. **Queued Lease Hygiene & Dispatch Index Rebuild:** Clear any stale `runner_id`, `lease_token`, `lease_expires_at` on jobs still in `state = 'queued'`, and rebuild the in-memory dispatcher index from all `job_runs WHERE state = 'queued'`.
7. **Recompute Parent Runs:** Run `DagPlanner::evaluate_transitions` for every non-terminal run; unblock eligible jobs (respecting `concurrency_group` `max_parallel` limits so waiting runs keep jobs `blocked`), propagate `skipped` to downstream jobs of failed/cancelled roots, and finalize runs where all jobs are terminal.
8. **Audit & Workspace Cleanup:** Record a `system.startup_recovery` event in `audit_events` (synchronously within the recovery transaction) summarizing recovered/failed/cancelled counts. Enqueue one asynchronous janitor sweep for abandoned workspaces.

---

## 6. SQLite Schema (`migrations/0001_init.sql`)

### 6.1 Connection Pragmas (Applied on Every Connection)

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;       -- Safe with WAL on OS crashes; avoids fsync per tx
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;        -- Wait up to 5s on transient lock contention
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -16000;        -- ~16 MiB page cache per connection
PRAGMA wal_autocheckpoint = 1000;  -- Checkpoint every ~4 MiB of WAL pages
```

Pool configuration:
- `writer_pool`: `max_connections = 1`, `min_connections = 1` (serializes writes in-process to prevent `SQLITE_BUSY` storms).
- `reader_pool`: `max_connections = 4`, `read_only = false` (SQLite allows concurrent readers alongside one WAL writer).

### 6.2 Core DDL

All timestamps are ISO-8601 UTC text (`strftime('%Y-%m-%dT%H:%M:%fZ','now')`). All primary keys are UUIDv7 text strings unless noted.

```sql
-- 1. pipelines: Pipeline identity, head version pointer, and trigger defaults
CREATE TABLE pipelines (
    id                 TEXT PRIMARY KEY,
    slug               TEXT NOT NULL UNIQUE,
    name               TEXT NOT NULL,
    description        TEXT,
    enabled            INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    current_version    INTEGER NOT NULL DEFAULT 1,
    next_run_number    INTEGER NOT NULL DEFAULT 1,
    concurrency_group  TEXT,
    cancel_in_progress INTEGER NOT NULL DEFAULT 0 CHECK (cancel_in_progress IN (0, 1)),
    max_parallel       INTEGER NOT NULL DEFAULT 1 CHECK (max_parallel >= 1),
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

CREATE INDEX idx_pipelines_enabled ON pipelines(enabled);

-- 2. pipeline_versions: Normalized immutable workflow snapshots (avoids duplicating per run)
CREATE TABLE pipeline_versions (
    pipeline_id        TEXT NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    version            INTEGER NOT NULL CHECK (version >= 1),
    yaml_source        TEXT NOT NULL,
    definition_json    TEXT NOT NULL,         -- Canonical PipelineSpec JSON snapshot
    dag_plan_json      TEXT NOT NULL,         -- Precomputed DagPlan JSON snapshot
    content_hash       TEXT NOT NULL,         -- SHA-256 hex of definition_json
    created_at         TEXT NOT NULL,
    PRIMARY KEY (pipeline_id, version)
);

-- 3. triggers: Cron, manual, and webhook trigger configs per pipeline
CREATE TABLE triggers (
    id                 TEXT PRIMARY KEY,
    pipeline_id        TEXT NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    kind               TEXT NOT NULL CHECK (kind IN ('manual', 'cron', 'webhook')),
    enabled            INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    cron_expr          TEXT,                  -- Normalized 6-field UTC cron (kind='cron')
    ref_name           TEXT,                  -- Default ref for cron/manual
    webhook_events_json TEXT,                 -- JSON array e.g. ["push","pull_request"]
    branch_globs_json  TEXT,                  -- JSON array e.g. ["refs/heads/main"]
    secret_id          TEXT REFERENCES secrets(id) ON DELETE SET NULL, -- NULL fails closed (401)
    next_run_at        TEXT,                  -- Next scheduled UTC tick (kind='cron')
    last_fired_at      TEXT,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

CREATE INDEX idx_triggers_pipeline ON triggers(pipeline_id);
CREATE UNIQUE INDEX idx_triggers_webhook_unique ON triggers(pipeline_id)
    WHERE kind = 'webhook';
CREATE INDEX idx_triggers_cron_due ON triggers(kind, enabled, next_run_at)
    WHERE kind = 'cron' AND enabled = 1;

-- 4. runners: Registered local and remote worker agents
-- active_jobs is intentionally derived via idx_job_runs_runner_active to prevent counter drift.
CREATE TABLE runners (
    id                 TEXT PRIMARY KEY,
    name               TEXT NOT NULL UNIQUE,
    is_embedded        INTEGER NOT NULL DEFAULT 0 CHECK (is_embedded IN (0, 1)),
    executor_kinds_json TEXT NOT NULL,        -- JSON array: ["shell"], ["shell","docker"]
    labels_json        TEXT NOT NULL,         -- Authoritative label set for /poll matching
    status             TEXT NOT NULL CHECK (status IN ('online','busy','draining','offline','disabled')),
    max_concurrency    INTEGER NOT NULL DEFAULT 2 CHECK (max_concurrency >= 1),
    token_hash         TEXT,                  -- SHA-256 hex of bearer token (NULL for embedded)
    host_info_json     TEXT,                  -- OS, arch, cpu_count, mem_bytes, docker_version
    version            TEXT NOT NULL,
    last_heartbeat_at  TEXT,
    registered_at      TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

CREATE INDEX idx_runners_status ON runners(status);
CREATE UNIQUE INDEX idx_runners_token_hash ON runners(token_hash)
    WHERE token_hash IS NOT NULL;

-- 5. runs: Individual pipeline executions referencing immutable pipeline_versions
CREATE TABLE runs (
    id                 TEXT PRIMARY KEY,
    pipeline_id        TEXT NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    pipeline_version   INTEGER NOT NULL,
    run_number         INTEGER NOT NULL,
    trigger_id         TEXT REFERENCES triggers(id) ON DELETE SET NULL,
    trigger_type       TEXT NOT NULL CHECK (trigger_type IN ('manual', 'cron', 'webhook')),
    idempotency_key    TEXT UNIQUE,           -- Delivery ID / cron tick key for dedupe
    ref_name           TEXT NOT NULL DEFAULT '',
    inputs_json        TEXT NOT NULL DEFAULT '{}',
    concurrency_key    TEXT,                  -- Rendered concurrency group key
    priority           INTEGER NOT NULL DEFAULT 50 CHECK (priority BETWEEN 0 AND 100),
    state              TEXT NOT NULL CHECK (state IN (
                           'pending','queued','running','cancelling',
                           'succeeded','failed','cancelled','timed_out'
                       )),
    wait_reason        TEXT,                  -- e.g. 'concurrency_group' (jobs stay blocked)
    triggered_by       TEXT NOT NULL,         -- Actor username, 'cron', or 'webhook:<id>'
    cancel_reason      TEXT,
    queued_at          TEXT NOT NULL,
    started_at         TEXT,
    finished_at        TEXT,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    UNIQUE(pipeline_id, run_number),
    FOREIGN KEY (pipeline_id, pipeline_version)
        REFERENCES pipeline_versions(pipeline_id, version) ON DELETE CASCADE
);

CREATE INDEX idx_runs_pipeline_created ON runs(pipeline_id, created_at DESC);
CREATE INDEX idx_runs_state ON runs(state, priority DESC, queued_at ASC);
CREATE INDEX idx_runs_concurrency ON runs(concurrency_key, state)
    WHERE concurrency_key IS NOT NULL;

-- 6. job_runs: Per-job execution state within a run (also the persistent queue)
CREATE TABLE job_runs (
    id                  TEXT PRIMARY KEY,
    run_id              TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    pipeline_id         TEXT NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    job_key             TEXT NOT NULL,
    display_name        TEXT NOT NULL,
    executor_kind       TEXT NOT NULL CHECK (executor_kind IN ('shell', 'docker')),
    required_labels_json TEXT NOT NULL,       -- JSON array from runs_on
    needs_json          TEXT NOT NULL,        -- JSON array of upstream job_key strings
    priority            INTEGER NOT NULL DEFAULT 50 CHECK (priority BETWEEN 0 AND 100),
    state               TEXT NOT NULL CHECK (state IN (
                            'blocked','queued','assigned','running','cancelling',
                            'succeeded','failed','cancelled','skipped','timed_out'
                        )),
    runner_id           TEXT REFERENCES runners(id) ON DELETE SET NULL,
    lease_token         TEXT,
    lease_expires_at    TEXT,
    runtime_pid         INTEGER,              -- LocalShell PID for crash recovery
    runtime_pgid        INTEGER,              -- LocalShell PGID for process-group kill
    runtime_start_ticks INTEGER,              -- /proc/<pid>/stat starttime (defeats PID reuse)
    runtime_container_id TEXT,                -- Docker container ID
    workspace_path      TEXT,
    log_file_path       TEXT,                 -- Relative to <data_dir>/logs
    log_last_seq        INTEGER NOT NULL DEFAULT 0, -- Flushed on step/job end or 5s checkpoint
    log_expires_at      TEXT,                 -- Retention expiry for NDJSON + offset index
    log_deleted_at      TEXT,                 -- Soft-marked when pruned by janitor
    exit_code           INTEGER,
    failure_reason      TEXT,
    attempt             INTEGER NOT NULL DEFAULT 1,
    queued_at           TEXT,
    started_at          TEXT,
    finished_at         TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    UNIQUE(run_id, job_key, attempt)
);

CREATE INDEX idx_job_runs_queue ON job_runs(state, priority DESC, queued_at ASC, id ASC)
    WHERE state = 'queued';
CREATE INDEX idx_job_runs_run ON job_runs(run_id);
CREATE INDEX idx_job_runs_runner_active ON job_runs(runner_id, state)
    WHERE state IN ('assigned', 'running', 'cancelling');
CREATE INDEX idx_job_runs_lease_exp ON job_runs(lease_expires_at)
    WHERE state IN ('assigned', 'running', 'cancelling') AND lease_expires_at IS NOT NULL;
CREATE INDEX idx_job_runs_log_expires ON job_runs(log_expires_at)
    WHERE log_deleted_at IS NULL AND log_expires_at IS NOT NULL;

-- 7. step_runs: Normalized step execution timeline for UI & log jumping
CREATE TABLE step_runs (
    id                 TEXT PRIMARY KEY,
    job_run_id         TEXT NOT NULL REFERENCES job_runs(id) ON DELETE CASCADE,
    step_index         INTEGER NOT NULL,
    step_id            TEXT NOT NULL,
    name               TEXT NOT NULL,
    state              TEXT NOT NULL CHECK (state IN (
                           'pending','running','succeeded','failed',
                           'cancelled','skipped','timed_out'
                       )),
    exit_code          INTEGER,
    log_start_seq      INTEGER,
    log_end_seq        INTEGER,
    started_at         TEXT,
    finished_at        TEXT,
    UNIQUE(job_run_id, step_index)
);

CREATE INDEX idx_step_runs_job ON step_runs(job_run_id, step_index);

-- 8. artifacts: Stored tar.gz build outputs linked to jobs and runs
CREATE TABLE artifacts (
    id                 TEXT PRIMARY KEY,
    run_id             TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    job_run_id         TEXT NOT NULL REFERENCES job_runs(id) ON DELETE CASCADE,
    name               TEXT NOT NULL,
    storage_rel_path   TEXT NOT NULL UNIQUE,  -- Relative to <data_dir>/artifacts
    sha256             TEXT NOT NULL,
    size_bytes         INTEGER NOT NULL CHECK (size_bytes >= 0),
    file_count         INTEGER NOT NULL CHECK (file_count >= 0),
    content_type       TEXT NOT NULL DEFAULT 'application/gzip',
    expires_at         TEXT NOT NULL,
    deleted_at         TEXT,                  -- Soft-marked when pruned
    created_at         TEXT NOT NULL
);

CREATE INDEX idx_artifacts_run ON artifacts(run_id, name);
CREATE INDEX idx_artifacts_expires ON artifacts(expires_at)
    WHERE deleted_at IS NULL;

-- 9. secrets: Encrypted-at-rest values (global or pipeline-scoped)
CREATE TABLE secrets (
    id                 TEXT PRIMARY KEY,
    scope              TEXT NOT NULL CHECK (scope IN ('global', 'pipeline')),
    pipeline_id        TEXT REFERENCES pipelines(id) ON DELETE CASCADE,
    name               TEXT NOT NULL,
    ciphertext         BLOB NOT NULL,         -- XChaCha20-Poly1305 ciphertext + 16B tag
    nonce              BLOB NOT NULL,         -- 24-byte random nonce
    key_version        INTEGER NOT NULL DEFAULT 1,
    description        TEXT,
    created_by         TEXT NOT NULL,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    CHECK (
        (scope = 'global' AND pipeline_id IS NULL) OR
        (scope = 'pipeline' AND pipeline_id IS NOT NULL)
    )
);

CREATE UNIQUE INDEX idx_secrets_global_name ON secrets(name)
    WHERE scope = 'global';
CREATE UNIQUE INDEX idx_secrets_pipeline_name ON secrets(pipeline_id, name)
    WHERE scope = 'pipeline';

-- 10. audit_events: Immutable append-only audit trail (written synchronously inside mutation tx)
CREATE TABLE audit_events (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type         TEXT NOT NULL,         -- e.g. 'pipeline.created','secret.updated'
    actor              TEXT NOT NULL,         -- Username, token label, 'system', 'cron'
    actor_ip           TEXT,
    resource_type      TEXT,                  -- 'pipeline','run','runner','secret','webhook'
    resource_id        TEXT,
    outcome            TEXT NOT NULL CHECK (outcome IN ('allowed', 'denied', 'succeeded', 'failed')),
    detail_json        TEXT NOT NULL DEFAULT '{}', -- Never contains plaintext secrets
    created_at         TEXT NOT NULL
);

CREATE INDEX idx_audit_created ON audit_events(created_at DESC);
CREATE INDEX idx_audit_resource ON audit_events(resource_type, resource_id, created_at DESC);

-- 11. settings: Single-admin auth credentials/state and runtime epochs
CREATE TABLE settings (
    key                TEXT PRIMARY KEY,      -- e.g. 'admin_username','admin_password_hash','session_epoch'
    value              TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

-- 12. api_tokens: Hashed static CLI/API bearer tokens (flg_*)
CREATE TABLE api_tokens (
    id                 TEXT PRIMARY KEY,
    label              TEXT NOT NULL,
    token_hash         TEXT NOT NULL UNIQUE,  -- SHA-256 hex (never plaintext)
    created_by         TEXT NOT NULL,
    last_used_at       TEXT,
    expires_at         TEXT,
    revoked_at         TEXT,
    created_at         TEXT NOT NULL
);

CREATE INDEX idx_api_tokens_active ON api_tokens(token_hash)
    WHERE revoked_at IS NULL;
```

Note on `sessions`: Admin UI login sessions use stateless HMAC-SHA256-signed HTTP-only cookies containing `username`, `issued_at`, `expires_at`, and `session_epoch` (signed with an HKDF subkey `flamingoo-session-v1` derived from the master key). `session_epoch` is loaded from `settings` at startup and cached in an `AtomicU64`; logging out increments both `settings.session_epoch` and the cached `AtomicU64`, immediately revoking prior cookies with zero per-request SQLite reads. Multi-user login and per-user RBAC remain deferred to v2.

---

## 7. REST and SSE API Contract

Base path: `/api/v1`. All request and response bodies are `application/json` unless noted.

### 7.1 Authentication Rules

- **UI Session**: `HttpOnly; SameSite=Strict; Secure` (when TLS enabled) cookie `flamingoo_session` + mandatory header `X-Flamingoo-CSRF: 1` on `POST`/`PUT`/`PATCH`/`DELETE`.
- **CLI / API Token**: `Authorization: Bearer flg_<token>`.
- **Runner Agent Token**: `Authorization: Bearer flr_<runner_token>` (restricted strictly to runner poll/heartbeat/log/artifact/complete routes).
- **Webhook Ingress**: Unauthenticated by session/bearer; protected strictly by HMAC-SHA256 signature verification.
- **Health Probes**: `GET /api/v1/healthz` and `GET /api/v1/readyz` require no auth and return minimal non-sensitive status.

### 7.2 Standard Error Envelope

```json
{
  "error": {
    "code": "VALIDATION_ERROR",
    "message": "Cycle detected in job DAG: build -> test -> build",
    "details": {
      "field": "jobs.test.needs",
      "cycle": ["build", "test", "build"]
    }
  }
}
```

### 7.3 Endpoint Matrix

| Method & Path | Auth | Request Summary | Response Summary |
|---|---|---|---|
| `GET /healthz` | None | - | `200 { "status": "ok", "version": "..." }` |
| `GET /readyz` | None | - | `200` if DB writable & recovery done, else `503` |
| `POST /auth/login` | None | `{ username, password }` | `200` sets cookie + `{ username, csrf_required: true }` |
| `POST /auth/logout` | Session | - | `204` clears cookie |
| `GET /auth/me` | Session/Bearer | - | `200 { username, auth_mode }` |
| `POST /pipelines/validate` | User | `{ yaml_source }` | `200 { valid, content_hash, dag_plan, warnings }` or `400` |
| `GET /pipelines` | User | `?enabled=true` | `200 { items: [PipelineSummary] }` |
| `POST /pipelines` | User | `{ slug, yaml_source, enabled }` | `201 PipelineDetail` |
| `GET /pipelines/{id_or_slug}` | User | - | `200 PipelineDetail` |
| `PUT /pipelines/{id_or_slug}` | User | `{ yaml_source, enabled? }` | `200 PipelineDetail` (increments `current_version`) |
| `PATCH /pipelines/{id_or_slug}` | User | `{ enabled }` | `200 PipelineDetail` |
| `DELETE /pipelines/{id_or_slug}` | User | - | `204` (fails `409` if active runs exist unless `?force=true`) |
| `GET /pipelines/{id_or_slug}/triggers` | User | - | `200 { items: [TriggerDetail] }` |
| `PUT /triggers/{trigger_id}` | User | `{ enabled?, secret_id?, webhook_events?, branch_globs?, cron_expr? }` | `200 TriggerDetail` (webhook secret attached via `secret_id`) |
| `POST /pipelines/{id_or_slug}/runs` | User | `{ ref_name?, inputs?, priority? }` | `201 RunDetail` |
| `POST /webhooks/{id_or_slug}` | HMAC | Raw provider JSON + `X-Hub-Signature-256` / `X-Flamingoo-Signature-256` + delivery header | `202 { run_id, deduplicated: false }` or `200 { run_id, deduplicated: true }` or `200 { ignored: true, reason }` (`401` if `secret_id IS NULL`) |
| `GET /runs` | User | `?pipeline_id=&state=&limit=50&cursor=` | `200 { items: [RunSummary], next_cursor }` |
| `GET /runs/{run_id}` | User | - | `200 RunDetail` (includes `dag_plan`, `job_runs`, `step_runs`, `artifacts`) |
| `POST /runs/{run_id}/cancel` | User | `{ reason? }` | `202 { run_id, state }` |
| `POST /runs/{run_id}/rerun` | User | `{ priority? }` | `201 RunDetail` |
| `GET /events/stream` | User | SSE (`Last-Event-ID` optional) | `text/event-stream` run/job/runner state deltas |
| `GET /job-runs/{job_run_id}/logs` | User | `?from_seq=1&limit=500` | `200 { items: [LogEntry], last_seq, eof }` (uses sidecar offset index) |
| `GET /job-runs/{job_run_id}/logs/stream` | User | SSE (`?from_seq=` or `Last-Event-ID`) | `text/event-stream` live redacted log events |
| `GET /artifacts` | User | `?run_id=&name=&limit=50` | `200 { items: [ArtifactMeta] }` |
| `GET /artifacts/{artifact_id}` | User | - | `200 ArtifactMeta` |
| `GET /artifacts/{artifact_id}/download` | User/Runner | Runner restricted to active leased `job_run` declaring artifact in `artifacts.download` | `200 application/gzip` streamed with `Content-Disposition` & `ETag: sha256` |
| `GET /runners` | User | - | `200 { items: [RunnerDetail] }` |
| `POST /runners` | User | `{ name, labels, max_concurrency, executor_kinds }` | `201 { runner, enrollment_token }` (token returned once) |
| `POST /runners/{runner_id}/drain` | User | - | `200 RunnerDetail` |
| `POST /runners/{runner_id}/undrain` | User | - | `200 RunnerDetail` |
| `POST /runners/{runner_id}/disable` | User | - | `200 RunnerDetail` |
| `DELETE /runners/{runner_id}` | User | - | `204` (`409` if active jobs exist) |
| `GET /runners/self` | Runner | - | `200 RunnerDetail` (lets agents discover their `runner_id` using only `flr_` bearer token) |
| `POST /runners/{runner_id}/poll` | Runner | `{ available_slots, host_info? }` (long-poll up to 25s; server ignores client label claims and clamps slots to `max_concurrency - derived_active_jobs`) | `200 { jobs: [LeasedJobPayload] }` (empty array on timeout) |
| `POST /runners/{runner_id}/heartbeat` | Runner | `{ active_job_ids, host_info? }` (independent background task) | `200 { cancel_job_ids: [JobRunId], status }` |
| `POST /job-runs/{job_run_id}/logs` | Runner | `{ lease_token, events: [LogEvent] }` (batch <= 500 lines; idempotent `seq > last_accepted_seq`) | `202 { accepted_last_seq }` |
| `POST /job-runs/{job_run_id}/artifacts` | Runner | Streaming multipart tar.gz + `X-Lease-Token`, `X-Artifact-Name`, `X-Retention-Days` (tar validated on upload) | `201 ArtifactMeta` |
| `POST /job-runs/{job_run_id}/complete` | Runner | `{ lease_token, report: JobExecutionReport }` | `200 { accepted: true, run_state }` |
| `GET /secrets` | User | `?scope=&pipeline_id=` | `200 { items: [SecretMeta] }` (never returns plaintext/ciphertext) |
| `PUT /secrets` | User | `{ scope, pipeline_id?, name, value, description? }` | `200 SecretMeta` |
| `DELETE /secrets/{secret_id}` | User | - | `204` |
| `GET /api-tokens` | User | - | `200 { items: [ApiTokenMeta] }` |
| `POST /api-tokens` | User | `{ label, expires_at? }` | `201 { token_meta, plaintext_token }` (shown once) |
| `DELETE /api-tokens/{id}` | User | - | `204` (sets `revoked_at`) |
| `GET /audit-events` | User | `?resource_type=&limit=100&cursor=` | `200 { items: [AuditEvent], next_cursor }` |
| `POST /system/prune` | User | `{ dry_run?: bool }` | `200 { deleted_workspaces, deleted_artifacts, deleted_logs, freed_bytes }` |

### 7.4 SSE Event Wire Format

Log stream (`GET /api/v1/job-runs/{id}/logs/stream`):
```text
id: 1042
event: log
data: {"seq":1042,"timestamp_ms":1734801612441,"stream":"stdout","step_id":"test","text":"test dag::detects_cycle ... ok"}

event: status
data: {"job_run_id":"0193...","state":"succeeded","exit_code":0}

event: eof
data: {"job_run_id":"0193...","last_seq":1042}
```

Delivery model (eliminates subscribe-vs-replay gaps and slow-client lag drops):
- Active logs are appended to `<data_dir>/logs/<run_id>/<job_run_id>.log.ndjson` alongside a fixed-width 16-byte `(seq: u64, byte_offset: u64)` sidecar index (`.idx`) written strictly **after** flushing `.log.ndjson` every 100 lines. On crash recovery or read, readers ignore any unterminated trailing NDJSON line and truncate incomplete trailing `< 16`-byte `.idx` records to a 16-byte alignment boundary.
- Each append updates an in-memory `log_last_seq` watermark and calls `notify_waiters()` on a per-job `tokio::sync::Notify` (SQLite `job_runs.log_last_seq` is flushed only on step/job completion or a 5s checkpoint).
- Once a job hits the `50 MB` log cap, the runner emits a single system truncation event and continues **draining** child stdout/stderr to a discard sink until exit (skipping redaction/persistence/SSE) so the child never deadlocks on a full pipe buffer or dies with `SIGPIPE`.
- SSE handlers seek via `.idx` to `from_seq` / `Last-Event-ID`, stream lines sequentially to EOF, and wait on `Notify` until new bytes arrive or the job reaches terminal state (emitting `event: eof`).

Heartbeat comment `: ping\n\n` every 15 seconds keeps reverse proxies from closing idle streams.

---

## 8. Dashboard UI Design (`ui/`)

Built with **Vite + React 18 in plain JavaScript** (`.jsx`/`.js`, zero TypeScript), CSS custom properties (`tokens.css`) + plain CSS Modules, `@xyflow/react` for DAG graphs, and `lucide-react` for crisp icons.

### 8.1 Information Architecture & Pages

1. **Pipelines (`PipelinesPage.jsx`)**:
   - Table showing slug, enabled toggle, triggers summary (manual/cron/webhook), last run badge, average duration.
   - Side drawer with YAML editor (monospace `<textarea>` with live server-side `POST /pipelines/validate` debounced 400ms), inline error path display, and preview DAG graph.
   - "Run Now" modal rendering declared `on.manual.inputs`, `ref_name`, and `priority`.
2. **Queue & Runs (`RunsPage.jsx`)**:
   - Live summary strip: Active Jobs (`X / global_cap`), Queued Jobs, Online Runners, Disk Usage (`GB / max_storage_bytes`).
   - Filterable runs table (`pipeline`, `state`, `trigger_type`) updated via `GET /events/stream` SSE subscription.
   - Highlights `wait_reason = "concurrency_group"` so operators immediately see why a queued run is waiting.
3. **Run Detail: DAG & Live Log Viewer (`RunDetailPage.jsx`)**:
   - Header bar: pipeline name, `#run_number`, trigger metadata, elapsed timer, Cancel / Re-run buttons.
   - Top split pane: **React Flow DAG Canvas (`DagCanvas.jsx`)**.
   - Bottom split pane: **Live Step Log Viewer (`LogViewer.jsx`)** with step selector pills, stdout/stderr/system filter toggles, text search, auto-scroll pin toggle, raw log download button, and timestamp toggle.
4. **Artifacts (`ArtifactsPage.jsx`)**:
   - Searchable list by run/pipeline/name, SHA-256 copy button, byte size, file count, expiry countdown, and direct download link.
5. **Runners (`RunnersPage.jsx`)**:
   - Runner cards showing `embedded` vs `remote` tag, status badge, label pills, `active_jobs / max_concurrency` bar, host CPU/RAM/Docker info, last heartbeat age, Drain/Undrain/Disable actions.
   - "Register Remote Runner" dialog showing the one-time `enrollment_token` and ready-to-copy `flamingoo-cli agent ...` command.
6. **Secrets (`SecretsPage.jsx`)**:
   - Grouped by `global` vs `pipeline` scope. Shows name, scope, description, `updated_at`, `key_version`.
   - Create/Rotate form clears input immediately on submit and never displays stored values.

### 8.2 React Flow Graph Integration (`DagCanvas.jsx`)

- **Layout:** Deterministic layered layout computed from `run.dag_plan.layers` (column `x = layer_index * 280`, row `y = node_index * 116`) — zero runtime Dagre/Elk dependency required in v1.
- **Custom Node (`JobNode`):** Displays job display name, `executor_kind` badge (`shell` / `docker`), state icon/border color, elapsed duration, assigned runner short name, and step completion dots (e.g., `3/4`).
- **Edges:** `smoothstep` animated dashed stroke when source is `running` or target is `queued`; solid green on `succeeded`; muted dashed gray on `skipped`.
- **Selection:** Clicking a node updates `selectedJobRunId` in URL query (`?job=<id>`), immediately subscribing `LogViewer.jsx` to `/api/v1/job-runs/{id}/logs/stream` (cancelling the previous `EventSource`).
- **Read-Only Canvas:** Pan and zoom enabled; dragging/deleting nodes disabled (`nodesDraggable={false}`, `nodesConnectable={false}`) to prevent accidental visual drift from server DAG state.

---

## 9. Security and Isolation Model

### 9.1 Threat Model Boundaries

- **Trusted:** Host root/OS kernel, `flamingood` binary, operator with admin credentials, external master key holder.
- **Semi-trusted / Untrusted:** Incoming webhook HTTP traffic, YAML pipeline edits from authenticated users, stdout/stderr output from executed commands, uploaded artifact tar archives, remote runner hosts (scoped strictly to their leased jobs).

### 9.2 Controls

1. **Secrets at Rest:**
   - Encrypted with `XChaCha20-Poly1305` using a fresh 24-byte CSPRNG nonce per write.
   - Associated Data (AAD) binds ciphertext to `format!("v1:{}:{}:{}", secret_id, scope, name)` preventing row-swapping attacks inside SQLite.
   - Master key (32 bytes, base64) loaded from `FLAMINGOO_MASTER_KEY_FILE` (must have mode `0600` on Linux; startup fails if readable by group/others) or `FLAMINGOO_MASTER_KEY`.
   - Zeroized in memory on drop (`zeroize::Zeroizing`).
2. **Least-Privilege Secret Injection:**
   - Jobs only receive secrets explicitly listed in `jobs.<id>.secrets` (pipeline scope overrides global scope).
   - Secrets are passed directly in the child `Command::env` map or Docker container `Env` array — never echoed into command lines or written to shell script files on disk.
   - Note for remote runners: controller sends only the leased job's allowlisted decrypted secrets over TLS in the `/poll` response; remote agent holds them in `Zeroizing` memory and never persists them. Remote runner TLS is strongly recommended (warnings logged on startup if non-loopback plain HTTP is configured).
3. **Streaming Log Redaction (`SecretRedactor`):**
   - Rejects secrets shorter than `6` bytes unless `allow_short_secret: true` is explicitly passed; warns on secrets shorter than `8` bytes to prevent noisy false-positive redactions.
   - Compiled `aho_corasick::AhoCorasick` automaton containing raw secret bytes, standard and URL-safe base64 (padded and unpadded), lower- and uppercase percent-encoded forms, JSON-escaped variants (`\"`, `\\`, `\n`), and non-trivial body lines (`>= 16` bytes) of multi-line PEM/SSH secrets.
   - Maintains a trailing overlap buffer of `max_pattern_len - 1` bytes across stdout/stderr chunk reads so secrets split across OS pipe boundaries are still caught and replaced with `[REDACTED]`.
   - Flushes trailing bytes cleanly on EOF and enforces a `64 KiB` line cap and `50 MB` per-job cap.
4. **Webhook Security:**
   - Body read into bounded buffer (default max `5 MB`).
   - HMAC-SHA256 verified using `subtle::ConstantTimeEq` before JSON parsing. Fails closed (`401`) if `triggers.secret_id IS NULL`.
   - Replay/duplicate suppression via unique `idempotency_key` index.
5. **Process & Container Isolation:**
   - `LocalShell`: executes inside unique `<workspace_root>/<run_id>/<job_run_id>` with mode `0700`, stripped base environment (`env_clear()` followed by safe `PATH`, `HOME=<workspace>`, `TMPDIR=<workspace>/.tmp`, pipeline/job/step `env`, and allowlisted secrets). Spawned in isolated process group (`process_group(0)`).
   - **UID separation (critical):** In Linux APT installs, `LocalShell` runs inside `flamingoo-agent.service` under dedicated unprivileged user `flamingoo-worker` (separate cgroup `MemoryMax`/`CPUQuota`, no read access to `/etc/flamingoo/master.key` or `/var/lib/flamingoo/flamingoo.db`). Embedded `LocalShell` inside `flamingood` is disabled by default unless `--allow-embedded-shell` is explicitly set, and provides zero secret isolation from the controller.
   - `DockerContainer`: runs with `SecurityOpt: ["no-new-privileges:true"]`, `CapDrop: ["ALL"]` (configurable allowlist via server policy), configurable CPU/memory limits (`Memory`, `NanoCpus`), dedicated `image_pull_timeout_seconds` (default `300s`), and bind-mounts only the job's workspace directory (no Docker socket mounted into build containers by default). Optional janitor pruning cleans unused `flamingoo`-pulled Docker images older than `docker_image_prune_max_age_days` (default `14` days).
   - Untrusted third-party build code should target `DockerContainer` runners or dedicated unprivileged remote VM agents.
6. **Artifact & Workspace Path Sandboxing:**
   - All `working_dir` values are normalized and rejected if absolute or containing `..`.
   - Artifact upload resolves globs relative to workspace root, canonicalizes every matched file, and rejects symlinks escaping the workspace root.
   - Multipart uploads stream directly to a temp file while hashing SHA-256 (bounded disk cap, never buffered in memory), and tar entry safety is validated **both on upload and on extraction**: rejects `..`, absolute paths, hardlinks, symlinks pointing outside target directory, FIFOs, block/char devices, and archives exceeding `max_extracted_bytes` (default `1 GB`).
   - Runner artifact downloads require an active lease for a `job_run` in the same `run_id` declaring that `(from_job, name)` in `artifacts.download`.

---

## 10. Test Plan

| Suite | Location | Scope & Key Assertions |
|---|---|---|
| **YAML & Expression Unit Tests** | `crates/flamingoo-core` | Rejects unknown fields (`deny_unknown_fields`), invalid job/step IDs, >256 KB YAML, bad cron expressions. Tests `expr.rs` (`success()`, `failure()`, `always()`, boolean precedence, no panics on malformed syntax). |
| **DAG Planner & Cycle Detection** | `crates/flamingoo-core` | Linear chain, diamond DAG, disconnected roots, self-cycle (`a -> a`), 2-node and 4-node cycles, missing `needs` reference, >128 jobs rejection, deterministic `topo_order` and `layers`, `skipped` propagation vs `if: always()`. |
| **Security & Redaction Tests** | `crates/flamingoo-core` | XChaCha20 round-trip, wrong AAD rejection, wrong key rejection. Streaming `SecretRedactor` catches raw, base64, URL-encoded secrets split cleanly across 1-byte and 7-byte chunk boundaries. Webhook HMAC valid/invalid/tampered body/missing header. Artifact tar-slip (`../escape`), symlink escape, and decompression bomb rejection. |
| **Queue Concurrency & Label Tests** | `crates/flamingoo-core` + `flamingood` | Priority ordering (`100` before `50` before `10`), FIFO tie-break, label superset matching (`["linux","docker"]` rejects `["linux","shell"]`), global concurrency cap respected, `concurrency.group` with `cancel_in_progress: true` and `false`, double-lease prevention under concurrent tokio tasks. |
| **Cancellation & Orphan Cleanup** | `crates/flamingood` (integration) | Spawns shell script launching background child (`sleep 120 & echo $! > pidfile; wait`). Issues cancel via API. Asserts job reaches `cancelled` within 7s, both parent and grandchild PIDs are dead in `/proc`, and workspace cleanup succeeds. Includes Docker stop/remove test (feature-gated/skipped cleanly if Docker socket unavailable). |
| **Crash Recovery Reconciliation** | `crates/flamingood` (integration) | Seeds SQLite with in-flight embedded PID (spawned real dummy child process with recorded `start_ticks`), stale PID mismatch (verifies PID-reuse protection does NOT kill unrelated process), expired remote lease, fresh remote lease, and `cancelling` run. Calls `recovery::reconcile()`. Asserts exact terminal states, dead owned child, untouched foreign PID, untouched fresh remote lease, and `system.startup_recovery` audit row. |
| **Log Streaming & Replay Tests** | `crates/flamingood` (integration) | Connects SSE client mid-run, verifies zero dropped/duplicate `seq` numbers, disconnects, writes 200 lines, reconnects with `Last-Event-ID`, verifies seamless catch-up + live tail + `eof` event. Scans entire `<data_dir>` to verify zero plaintext secrets exist. |
| **API Smoke Tests** | `crates/flamingood` (integration) | Full lifecycle: healthz/readyz -> login (cookie + CSRF enforced) -> create secret -> create pipeline -> trigger manual run -> verify webhook HMAC accept/dedupe/reject -> poll/complete via simulated remote agent -> download artifact & verify SHA-256 -> drain/undrain runner -> inspect audit events -> run manual prune. |
| **UI Build & Smoke Check** | `ui/` | `npm run build` succeeds with zero errors and emits `ui/dist`. Static asset serving test confirms `flamingood` serves SPA `index.html` fallback for client routes. |
| **APT Package Install & Upgrade** | `packaging/` (Docker Ubuntu 22.04/24.04) | Installs `.deb` from local APT index (`apt install flamingoo`), verifies `flamingood` starts under system user `flamingoo`, verifies `master.key` mode `0600`, upgrades to version+1 via `apt upgrade`, asserts `flamingood.toml` and `master.key` are unchanged, asserts `apt remove` keeps `/var/lib/flamingoo`, and asserts `apt purge` removes state cleanly. |

---

## 11. Linux APT Packaging and Upgrade Architecture

v1 targets **Linux only** (Ubuntu 22.04/24.04 LTS and Debian 12, architectures `amd64` and `arm64`, `systemd`). Windows and macOS packaging are out of scope.

### 11.1 Package Layout

Packages are built from the Cargo workspace using `cargo-deb` (with `ui/dist` built first and compiled into `flamingood` via `--features embed-ui`, eliminating any runtime Node.js dependency):

| Debian Package | Contents | Depends On |
|---|---|---|
| `flamingoo` | Meta-package for single-node local controller + CLI setup | `flamingood (= ${binary:Version})`, `flamingoo-cli (= ${binary:Version})` |
| `flamingood` | `/usr/bin/flamingood`, `/lib/systemd/system/flamingood.service`, `/etc/flamingoo/flamingood.toml` (`conffile`), maintainer scripts | `libc6`, `ca-certificates`, `openssl`, `systemd` |
| `flamingoo-cli` | `/usr/bin/flamingoo-cli` (CLI client and `flamingoo-cli agent`), `/lib/systemd/system/flamingoo-agent.service`, `/etc/flamingoo-worker/agent.toml` (`conffile`) | `libc6`, `ca-certificates`, `systemd` |

Remote Linux worker hosts may install only `flamingoo-cli` without installing the controller daemon.

### 11.2 Installed Filesystem Layout

- `/usr/bin/flamingood`: Controller binary (embedded UI assets via `embed-ui`).
- `/usr/bin/flamingoo-cli`: CLI and remote polling agent binary.
- `/lib/systemd/system/flamingood.service`: Hardened controller unit running as system user `flamingoo` (`NoNewPrivileges=true`, `PrivateTmp=true`, `ProtectSystem=strict`, `ProtectHome=true`, `ReadWritePaths=/var/lib/flamingoo /var/log/flamingoo`). Embedded `LocalShell` is disabled by default so this sandbox never conflicts with builds or exposes `master.key`.
- `/lib/systemd/system/flamingoo-agent.service`: Optional local worker unit running `flamingoo-cli agent` as dedicated unprivileged user `flamingoo-worker` in its own cgroup (`MemoryMax`, `CPUQuota`), with zero read access to `/etc/flamingoo/master.key` or `/var/lib/flamingoo/flamingoo.db`.
- `/etc/flamingoo/flamingood.toml`: Marked in `conffiles` so `apt upgrade` preserves operator edits (`0640`, `root:flamingoo`).
- `/etc/flamingoo/master.key`: 32-byte base64 CSPRNG key generated once on initial install (`0600`, `flamingoo:flamingoo`). **Never overwritten on upgrade.**
- `/etc/flamingoo-worker/agent.toml`: Marked in `conffiles` (`0640`, `root:flamingoo-worker`).
- `/etc/flamingoo-worker/agent.token` and `/etc/flamingoo-worker/agent.env`: Provisioned once on fresh `flamingoo` meta-package install (`0600`, `flamingoo-worker:flamingoo-worker`); `agent.env` stores `FLAMINGOO_RUNNER_ID=<uuid>` loaded via `EnvironmentFile=-/etc/flamingoo-worker/agent.env` (and agents may also self-discover via `GET /api/v1/runners/self`).
- `/var/lib/flamingoo/`: Persistent state directory (`flamingoo.db` + WAL, `artifacts/`, `logs/`, `flamingood.lock`, mode `0750`, owned by `flamingoo:flamingoo`).
- `/var/lib/flamingoo-worker/`: Isolated workspace directory for `flamingoo-agent.service` (`0750`, owned by `flamingoo-worker:flamingoo-worker`).
- `/var/log/flamingoo/`: Optional file logs (stdout/stderr also go to `journald`).

Security note on Docker executor: neither `flamingoo` nor `flamingoo-worker` is automatically added to the `docker` group during install because membership in `docker` grants root-equivalent host privileges. Operators opting into local `DockerContainer` execution run `sudo usermod -aG docker flamingoo-worker && sudo systemctl restart flamingoo-agent` explicitly.

### 11.3 Maintainer Script Semantics

Maintainer responsibilities are split per package to respect `dpkg` configuration order and preserve strict UID separation between `flamingoo` and `flamingoo-worker`:

- **`flamingoo-cli`:**
  - `postinst` (`configure`): Creates `flamingoo-worker` system user/group (`--system --home /var/lib/flamingoo-worker --shell /usr/sbin/nologin`) if absent, creates `/etc/flamingoo-worker` and `/var/lib/flamingoo-worker` (`0750`, `flamingoo-worker:flamingoo-worker`), runs `systemctl daemon-reload`, and on upgrade (`$2` non-empty) runs `systemctl try-restart flamingoo-agent.service` if enabled.
  - `prerm` (`remove`): Stops and disables `flamingoo-agent.service` gracefully.
  - `postrm` (`purge`): Removes `/etc/flamingoo-worker` (including `agent.token` and `agent.env`) and `/var/lib/flamingoo-worker`. Plain `apt remove` leaves worker config and state intact.
- **`flamingood`:**
  - `postinst` (`configure`): Creates `flamingoo` system user/group (`--system --home /var/lib/flamingoo --shell /usr/sbin/nologin`) if absent, creates `/etc/flamingoo`, `/var/lib/flamingoo/{artifacts,logs}`, and `/var/log/flamingoo` with least-privilege ownership/modes, generates `/etc/flamingoo/master.key` (`0600`, `flamingoo:flamingoo`) **only if missing**, runs `systemctl daemon-reload`, enables/starts `flamingood.service` on fresh install, and runs `systemctl try-restart flamingood.service` on upgrade so forward-only SQLite migrations and startup reconciliation execute immediately.
  - `prerm` (`remove`): Stops and disables `flamingood.service` gracefully (`SIGTERM` triggers cooperative shutdown).
  - `postrm` (`purge`): Removes `/var/lib/flamingoo`, `/etc/flamingoo` (including `master.key`), and `/var/log/flamingoo`. Plain `apt remove` leaves all controller data and config intact.
- **`flamingoo` (meta-package — `dpkg` guarantees this runs strictly after both `flamingood` and `flamingoo-cli` are configured):**
  - `postinst` (`configure`): On fresh install (`$2` empty and `/etc/flamingoo-worker/agent.token` absent), temporarily stops `flamingood.service` if active (with a shell `EXIT` trap to restart it), executes `runuser -u flamingoo -- flamingood init-local-agent` (acquiring and releasing `/var/lib/flamingoo/flamingood.lock` cleanly while offline so the single-process `flock` invariant holds and `flamingoo.db`/`-wal`/`-shm` stay owned by `flamingoo:flamingoo`). The command registers the local `flamingoo-worker` runner and emits `(runner_id, token)` to stdout; `postinst` writes `/etc/flamingoo-worker/agent.token` and `/etc/flamingoo-worker/agent.env` (`FLAMINGOO_RUNNER_ID=<uuid>`) with mode `0600` owned by `flamingoo-worker:flamingoo-worker`, starts `flamingood.service`, and then enables and starts `flamingoo-agent.service`. Never overwrites an existing token or `agent.env` on upgrade.

### 11.4 Signed APT Repository and Release Automation

GitHub Actions (`release-apt.yml`, triggered on tags matching `v*.*.*`):
1. Builds `ui/dist` (`cd ui && npm ci && npm run build`).
2. Cross-compiles / builds `amd64` and `arm64` release binaries (`flamingood --features embed-ui`, `flamingoo-cli`).
3. Packages `flamingood`, `flamingoo-cli`, and the `flamingoo` meta-package into `.deb` files via `cargo-deb` and publishes them to the GitHub Release.
4. Updates the APT repository directory published via **GitHub Pages** (`https://tushar-codespace.github.io/flamingoo/apt`):
   - `flamingoo-archive-keyring.gpg` (public GPG signing key)
   - `pool/main/f/flamingoo/*.deb`
   - `dists/stable/main/binary-amd64/Packages.gz`
   - `dists/stable/main/binary-arm64/Packages.gz`
   - `dists/stable/Release`, detached `Release.gpg`, and clearsigned `InRelease`
5. Signs metadata using an offline-generated dedicated APT signing key stored in GitHub Actions Secrets (`APT_GPG_PRIVATE_KEY`, `APT_GPG_PASSPHRASE`). Private signing keys are never committed to the repository.

### 11.5 End-User Installation and Upgrade Flow

One-time APT repository setup (Ubuntu 22.04/24.04 LTS and Debian 12):
```bash
sudo install -m 0755 -d /usr/share/keyrings
curl -fsSL https://tushar-codespace.github.io/flamingoo/apt/flamingoo-archive-keyring.gpg \
  | sudo tee /usr/share/keyrings/flamingoo-archive-keyring.gpg >/dev/null
echo "deb [arch=$(dpkg --print-architecture) signed-by=/usr/share/keyrings/flamingoo-archive-keyring.gpg] https://tushar-codespace.github.io/flamingoo/apt stable main" \
  | sudo tee /etc/apt/sources.list.d/flamingoo.list >/dev/null
```

Install:
```bash
sudo apt update
sudo apt install flamingoo
```

Remote worker host (CLI + agent only):
```bash
sudo apt update
sudo apt install flamingoo-cli
```

Update and upgrade:
```bash
sudo apt update
sudo apt upgrade
```

Uninstall (preserve data) vs. full purge:
```bash
sudo apt remove flamingoo flamingood flamingoo-cli
sudo apt purge flamingoo flamingood flamingoo-cli
```
