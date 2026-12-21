-- flamingoo v1 initial schema (matches ARCHITECTURE.md Section 6.2)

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
