# AGENTS.md — Operating Guide for flamingoo

This file defines verification commands, architectural invariants, coding conventions, and anti-patterns for automated agents and human contributors working in the `flamingoo` repository.

Read `REQUIREMENTS.md` and `ARCHITECTURE.md` before modifying schemas, state machines, traits, or API routes.

---

## 1. Repository Boundaries

- `crates/flamingoo-core`: Domain models, YAML parser, DAG planner, state machine guards, SQLite repositories (`sqlx`), encryption/redaction, workspace/artifact handling, `Runner` implementations (`LocalShell`, `DockerContainer`). **Must never depend on `axum`, `clap`, `reqwest`, or `tower-http`.**
- `crates/flamingood`: Controller daemon binary (`Axum`, scheduler, dispatcher, startup recovery, embedded local runner, janitor, static UI serving).
- `crates/flamingoo-cli`: CLI client and remote polling worker (`flamingoo-cli agent`).
- `ui/`: Vite + React dashboard in **plain JavaScript** (`.js`/`.jsx`). **Do not introduce TypeScript (`.ts`/`.tsx`/`tsconfig.json`).**
- `migrations/`: Sequential immutable SQLite migrations embedded via `sqlx::migrate!`.

Keep edits tightly scoped to the crate(s) required for the task. Do not refactor unrelated modules or introduce new crates without explicit approval.

---

## 2. Verification Commands

Run these before concluding any change that touches Rust or UI code:

### Rust Workspace
```bash
# Fast compilation check across all crates and targets
cargo check --workspace --all-targets

# Unit and integration tests (single-threaded SQLite tests safe by default via temp dirs)
cargo test --workspace

# Strict linting (warnings are errors)
cargo clippy --workspace --all-targets -- -D warnings

# Formatting check
cargo fmt --all -- --check
```

When changing features (such as embedded UI serving), also verify:
```bash
cargo check -p flamingood --features embed-ui
```

### Frontend (`ui/`)
```bash
cd ui && npm ci && npm run build
```

### Linux APT Packaging Verification (When Changing `packaging/` or `[package.metadata.deb]`)
```bash
# Build .deb packages locally (requires cargo-deb on Linux)
cargo deb -p flamingood --features embed-ui
cargo deb -p flamingoo-cli

# Inspect package metadata, conffiles, and maintainer scripts
dpkg-deb -I target/debian/*.deb
dpkg-deb -c target/debian/*.deb
```

### Docker-Dependent Tests
Tests requiring `/var/run/docker.sock` are marked `#[ignore]` or guarded by a socket availability helper so standard CI without Docker passes cleanly. Run them explicitly on Docker-enabled hosts:
```bash
cargo test --workspace -- --ignored docker
```

### Documentation / Style Check
Verify zero emojis and zero leftover placeholder markers (`TBD`, `FIXME`, `TODO`):
```bash
grep -rnE "TBD|FIXME" REQUIREMENTS.md ARCHITECTURE.md AGENTS.md || true
```

---

## 3. Coding Conventions

### 3.1 Language & Comments
- Strictly **English-only** code identifiers, comments, commit messages, logs, error messages, and documentation.
- **Zero emojis** in code, YAML, UI text, logs, or docs.
- Prefer concise doc comments (`///`) on public traits, structs, and invariants; explain *why*, not *what*.

### 3.2 Rust Conventions
- Edition: Rust 2021 (or workspace-pinned stable toolchain).
- IDs: Use strongly typed UUIDv7 newtypes from `flamingoo_core::ids` (`PipelineId`, `RunId`, `JobRunId`, `RunnerId`, `ArtifactId`, `SecretId`). Do not pass raw `String` IDs across service boundaries.
- Errors:
  - In `flamingoo-core`: use typed `thiserror` enums (`CoreError`) with structured context variants (`Validation`, `CycleDetected`, `InvalidTransition`, `NotFound`, `Conflict`, `Unauthorized`, `Storage`, `Crypto`, `Executor`, `Io`). Never expose raw secret values in error messages or `Display` impls.
  - In `flamingood` API handlers: convert `CoreError` to the standard JSON error envelope `{ "error": { "code", "message", "details" } }` in one central `IntoResponse` implementation.
  - Avoid `.unwrap()` and `.expect()` in production library/daemon paths; reserve them strictly for tests or compile-time-proven static invariants with a clear comment.
- Serialization:
  - Pipeline YAML structs MUST carry `#[serde(deny_unknown_fields)]`.
  - Keep `REQUIREMENTS.md` canonical YAML field names and `flamingoo_core::pipeline::schema` strictly identical.
- Logging:
  - Use `tracing` macros (`info!`, `warn!`, `error!`, `debug!`) with structured fields (`run_id`, `job_run_id`, `runner_id`).
  - Never log decrypted secret maps, `Authorization` headers, cookies, webhook raw bodies containing credentials, or `token_hash` values.
  - Wrap plaintext secret strings in `zeroize::Zeroizing<String>`.
- Async & Concurrency:
  - Use `tokio_util::sync::CancellationToken` for cooperative cancellation propagation.
  - Always propagate timeouts (`tokio::time::timeout`) around external I/O (Docker API calls, remote agent HTTP calls, step commands).
  - Always use `writer_pool` (`max_connections = 1`) for writes/transactions and `reader_pool` (`max_connections = 4`) for read-only queries.

### 3.3 JavaScript / React Conventions (`ui/`)
- Plain JavaScript (`.js`, `.jsx`) with ES modules. Zero TypeScript files.
- Functional components and hooks only; keep API calls isolated in `ui/src/api/client.js`.
- Always send `X-Flamingoo-CSRF: 1` on mutating requests (`POST`, `PUT`, `PATCH`, `DELETE`).
- Always close `EventSource` connections in `useEffect` cleanup functions to prevent leaked SSE streams when switching jobs/runs.
- Keep DAG layout deterministic from `dag_plan.layers`; never mutate `dag_plan` on the client.
- Use CSS custom properties from `ui/src/styles/tokens.css` rather than hard-coding repeated hex colors.

---

## 4. Database Migration Rules

1. Migrations live in `migrations/` using zero-padded sequential filenames: `0001_init.sql`, `0002_<short_snake_name>.sql`, etc.
2. **Never edit a migration that has already been committed or applied.** Add a new forward migration instead.
3. Every table creating foreign keys must define explicit `ON DELETE` behavior (`CASCADE` or `SET NULL`).
4. Every new query pattern used by hot loops (queue polling, cron tick lookup, lease expiry, log listing, artifact pruning) must have a matching index verified with `EXPLAIN QUERY PLAN`.
5. State columns must enforce valid enum strings via SQLite `CHECK` constraints matching `flamingoo_core::state`.
6. All timestamps are stored as ISO-8601 UTC text (`YYYY-MM-DDTHH:MM:SS.sssZ`).
7. Keep SQLite schema changes backward-aware with `recovery.rs` startup checks (`PRAGMA foreign_key_check`).

---

## 5. Required State & Security Invariants

1. **Guarded State Transitions:** Every update to `runs.state`, `job_runs.state`, or `step_runs.state` must include `AND state IN (...)` in its `WHERE` clause and verify `rows_affected() == 1`. Terminal states (`succeeded`, `failed`, `cancelled`, `skipped`, `timed_out`) are immutable.
2. **Authoritative Queue in SQLite:** Never hold pending jobs solely in an in-memory channel or `VecDeque`. In-memory channels may wake the dispatcher (`tokio::sync::Notify`) but never serve as the source of truth.
3. **Process-Group Ownership:** Every local child process must be spawned with `process_group(0)`, reported immediately with `(pid, pgid, start_ticks)`, terminated via `-pgid` (`SIGTERM` -> grace -> `SIGKILL`), and awaited/reaped.
4. **Secret Redaction Before Persistence:** No stdout/stderr chunk may touch disk (`logs/*.ndjson`) or the SSE broadcast hub before passing through `SecretRedactor`.
5. **Constant-Time Crypto Checks:** Webhook HMAC signatures and bearer tokens must be verified using `subtle::ConstantTimeEq`, never `==` on strings or slices.
6. **Path Traversal Protection:** Canonicalize and verify containment inside the job workspace root before reading, archiving, extracting, or deleting any file path derived from YAML, API input, or tar entries.
7. **Audit Every Mutation:** State-changing control-plane and security events must append a row to `audit_events` synchronously inside the mutation transaction (without plaintext secrets).
8. **Server-Authoritative Runner & Artifact Auth:** `/poll` must always match against SQLite `runners.labels_json` and clamp slots to `max_concurrency - derived_active_jobs`. Runner artifact downloads must verify an active lease declaring that artifact in `artifacts.download`.
9. **Idempotent Bounded Log Ingestion:** Reject or ignore retried log batches where `seq <= last_accepted_seq`; enforce per-line (`64 KiB`) and per-job (`50 MB`) caps before appending to disk.
10. **Controller/Worker UID Separation:** Keep `flamingood.service` (`flamingoo` UID owning `master.key`/`flamingoo.db`) separate from `flamingoo-agent.service` (`flamingoo-worker` UID). Embedded `LocalShell` stays opt-in (`--allow-embedded-shell`) and is never treated as secret-isolated.

---

## 6. Anti-Patterns (Strictly Prohibited)

- **Blocking Tokio worker threads:** Never run `std::fs` heavy I/O, `tar`/`flate2` compression, `argon2` hashing, synchronous `flock`, or long CPU loops directly inside `async fn`. Offload them with `tokio::task::spawn_blocking`.
- **Orphaned child processes or zombie tasks:** Never use `child.kill()` alone on a shell command (it kills only the shell wrapper, leaving grandchildren alive). Always kill the process group `-pgid` and `wait()` on the child.
- **Unchecked PID killing on restart:** Never kill a persisted PID during startup recovery without matching `/proc/<pid>/stat` `starttime` against `runtime_start_ticks`.
- **Storing build logs in SQLite:** Never insert raw stdout/stderr payloads into SQLite tables. Write append-only NDJSON files on disk and store only seq/offset metadata.
- **Unbounded buffers or channels:** Always use bounded `tokio::sync::mpsc` / `broadcast` channels with explicit lag or backpressure handling.
- **SQL string interpolation or dynamic shell construction:** Always use parameterized `sqlx` queries. Never pass untrusted input into `sh -c` string interpolation; pass dynamic data via environment variables.
- **Cross-crate leakage:** Never import `axum` or HTTP request/response structs into `flamingoo-core`.
- **Silent errors:** Never swallow DB, crypto, or cleanup errors with `let _ = ...` unless failure is explicitly expected and logged (e.g., `ESRCH` when killing an already-exited PID).
- **TypeScript drift:** Never add `.ts`, `.tsx`, `@types/*`, or `tsconfig.json` inside `ui/`.
- **Master key inside SQLite:** Never persist `FLAMINGOO_MASTER_KEY` in the database or config files committed to git.
- **Denormalized runner slot counters:** Never persist a mutable `runners.active_jobs` column; derive active count via `idx_job_runs_runner_active`.
- **In-memory buffering of artifact uploads:** Always stream multipart uploads directly to disk while computing SHA-256 and validating tar headers before committing metadata.
- **Destructive `.deb` upgrades:** Never overwrite `/etc/flamingoo/master.key` or `/etc/flamingoo/flamingood.toml` in `postinst`, never delete `/var/lib/flamingoo` on `apt remove` (only on `apt purge`), and never add `flamingoo` or `flamingoo-worker` to the `docker` group automatically during install.
- **Signing keys in git:** Never commit APT GPG private keys or passphrases to the repository; load them exclusively from GitHub Actions Secrets during tagged releases.
