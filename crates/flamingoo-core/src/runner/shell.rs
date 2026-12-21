//! POSIX `LocalShell` executor with isolated process groups, `/proc/<pid>/stat`
//! start-time tracking, secret redaction, and discard draining after the log cap.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use nix::errno::Errno;
use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::error::CoreError;
use crate::pipeline::expr::{evaluate_expression, render_template, ExprContext, ExprStatus};
use crate::runner::{
    JobExecutionReport, Runner, RunnerContext, RunnerKind, RuntimeHandle, StepOutcome,
};
use crate::security::SecretRedactor;
use crate::state::{JobRunState, StepRunState};
use crate::workspace::{safe_join_contained, LogEntry, LogStream};

#[derive(Debug, Clone)]
pub struct LocalShellRunner {
    capabilities: Vec<String>,
    default_shell: String,
}

impl LocalShellRunner {
    pub fn new(capabilities: Vec<String>) -> Self {
        Self {
            capabilities,
            default_shell: "/bin/bash -euo pipefail -c".to_string(),
        }
    }
}

/// Reads Linux `/proc/<pid>/stat` field 22 (`starttime`) to defeat PID reuse on crash recovery.
pub fn read_proc_start_ticks(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let after = stat.get(rparen + 2..)?;
    // Field 3 starts at index 0 after ") ", so field 22 (`starttime`) is index 19.
    after.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// Terminates an entire POSIX process group with `SIGTERM`, waits `grace_secs`, then `SIGKILL`.
pub async fn kill_process_group(pgid: i32, grace_secs: u64) -> Result<(), CoreError> {
    if pgid <= 0 {
        return Ok(());
    }
    let pid = Pid::from_raw(pgid);
    match killpg(pid, Signal::SIGTERM) {
        Ok(()) | Err(Errno::ESRCH) => {}
        Err(err) => {
            return Err(CoreError::Executor(format!(
                "SIGTERM to -{pgid} failed: {err}"
            )))
        }
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(grace_secs);
    while tokio::time::Instant::now() < deadline {
        match killpg(pid, None) {
            Err(Errno::ESRCH) => return Ok(()),
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }

    match killpg(pid, Signal::SIGKILL) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(err) => Err(CoreError::Executor(format!(
            "SIGKILL to -{pgid} failed: {err}"
        ))),
    }
}

#[async_trait]
impl Runner for LocalShellRunner {
    fn kind(&self) -> RunnerKind {
        RunnerKind::LocalShell
    }

    fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    async fn execute(&self, ctx: RunnerContext) -> Result<JobExecutionReport, CoreError> {
        let seq = Arc::new(AtomicU64::new(0));
        let bytes_emitted = Arc::new(AtomicU64::new(0));
        let capped_notified = Arc::new(AtomicBool::new(false));
        let mut step_outcomes = Vec::new();
        let mut step_outputs: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let output_redactor = SecretRedactor::from_secrets(ctx.decrypted_secrets.values()).ok();
        let mut job_status = ExprStatus::Success;
        let mut last_exit_code = Some(0);
        let mut failure_reason = None;
        let mut final_state = JobRunState::Succeeded;

        let tmp_dir = ctx.workspace_dir.join(".tmp");
        tokio::fs::create_dir_all(&tmp_dir).await?;

        let job_deadline =
            tokio::time::Instant::now() + Duration::from_secs(ctx.leased_job.spec.timeout_seconds);

        for step in &ctx.leased_job.spec.steps {
            let step_start_at = Utc::now();
            let log_start_seq = seq.load(Ordering::Relaxed) + 1;

            if ctx.cancel.is_cancelled() {
                job_status = ExprStatus::Cancelled;
                final_state = JobRunState::Cancelled;
                failure_reason = Some("cancelled".to_string());
                step_outcomes.push(StepOutcome {
                    step_id: step.id.clone(),
                    state: StepRunState::Cancelled,
                    exit_code: None,
                    started_at: step_start_at,
                    finished_at: Utc::now(),
                    log_start_seq,
                    log_end_seq: seq.load(Ordering::Relaxed),
                    outputs: BTreeMap::new(),
                });
                continue;
            }

            let mut env = BTreeMap::new();
            env.extend(ctx.leased_job.run_env.clone());
            env.extend(ctx.leased_job.spec.env.clone());
            env.extend(step.env.clone());

            let expr_ctx = ExprContext {
                status: job_status,
                env: env.clone(),
                inputs: ctx.leased_job.inputs.clone(),
                steps: step_outputs.clone(),
                needs: ctx.leased_job.needs_outputs.clone(),
                trigger_type: ctx.leased_job.trigger_type.clone(),
                trigger_ref_name: ctx.leased_job.ref_name.clone(),
            };
            let cond = step.condition.as_deref().unwrap_or("success()");
            if !evaluate_expression(cond, &expr_ctx).unwrap_or(false) {
                step_outcomes.push(StepOutcome {
                    step_id: step.id.clone(),
                    state: StepRunState::Skipped,
                    exit_code: None,
                    started_at: step_start_at,
                    finished_at: Utc::now(),
                    log_start_seq,
                    log_end_seq: seq.load(Ordering::Relaxed),
                    outputs: BTreeMap::new(),
                });
                continue;
            }

            for val in env.values_mut() {
                if val.contains("${{") {
                    *val = render_template(val, &expr_ctx, false);
                }
            }

            let cwd = match step.working_dir.as_deref().or(ctx
                .leased_job
                .spec
                .working_dir
                .as_deref())
            {
                Some(rel) => safe_join_contained(&ctx.workspace_dir, rel)?,
                None => ctx.workspace_dir.clone(),
            };
            tokio::fs::create_dir_all(&cwd).await?;

            let (raw_step_script, action_env) =
                resolve_step_execution(step, &ctx.workspace_dir).await?;
            let step_script = if raw_step_script.contains("${{") {
                render_template(&raw_step_script, &expr_ctx, false)
            } else {
                raw_step_script
            };
            for (k, v) in action_env {
                env.entry(k).or_insert(v);
            }

            let safe_step_id: String = step
                .id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let output_file = tmp_dir.join(format!("output-{safe_step_id}.txt"));
            tokio::fs::write(&output_file, b"").await?;

            let shell_spec = step.shell.as_deref().unwrap_or(&self.default_shell);
            let shell_parts: Vec<&str> = shell_spec.split_whitespace().collect();
            let Some((shell_bin, shell_args)) = shell_parts.split_first() else {
                return Err(CoreError::Executor(
                    "step shell cannot be empty".to_string(),
                ));
            };

            let mut cmd = Command::new(shell_bin);
            cmd.args(shell_args)
                .arg(&step_script)
                .current_dir(&cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env_clear()
                .process_group(0);

            // Safe baseline environment.
            cmd.env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            );
            cmd.env("HOME", &ctx.workspace_dir);
            cmd.env("TMPDIR", &tmp_dir);

            for (k, v) in &env {
                cmd.env(k, v);
            }
            for (k, v) in &ctx.decrypted_secrets {
                cmd.env(k, v.as_str());
            }
            // Standard reserved runtime env vars override user env and secrets.
            cmd.env("FLAMINGOO_RUN_ID", ctx.leased_job.run_id.as_string());
            cmd.env(
                "FLAMINGOO_PIPELINE_ID",
                ctx.leased_job.pipeline_id.as_string(),
            );
            cmd.env("FLAMINGOO_JOB_ID", &ctx.leased_job.job_key);
            cmd.env(
                "FLAMINGOO_JOB_RUN_ID",
                ctx.leased_job.job_run_id.as_string(),
            );
            cmd.env("FLAMINGOO_STEP_ID", &step.id);
            cmd.env("FLAMINGOO_TRIGGER_TYPE", &ctx.leased_job.trigger_type);
            cmd.env("FLAMINGOO_REF_NAME", &ctx.leased_job.ref_name);
            cmd.env("FLAMINGOO_WORKSPACE", &ctx.workspace_dir);
            cmd.env("RUNNER_OUTPUT", &output_file);
            cmd.env("GITHUB_OUTPUT", &output_file);

            let mut child = cmd.spawn().map_err(|err| {
                CoreError::Executor(format!("failed to spawn step '{}': {err}", step.id))
            })?;

            let pid = child.id().unwrap_or(0) as i32;
            let start_ticks = if pid > 0 {
                read_proc_start_ticks(pid).unwrap_or(0)
            } else {
                0
            };
            if pid > 0 {
                let _ = ctx
                    .handle_reporter
                    .send(RuntimeHandle::Process {
                        pid,
                        pgid: pid,
                        start_ticks,
                    })
                    .await;
            }

            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            let out_task = stdout.map(|s| {
                spawn_log_pump(
                    s,
                    LogStream::Stdout,
                    step.id.clone(),
                    Arc::clone(&seq),
                    Arc::clone(&bytes_emitted),
                    Arc::clone(&capped_notified),
                    ctx.max_job_log_bytes,
                    ctx.decrypted_secrets.values().cloned().collect(),
                    ctx.log_tx.clone(),
                )
            });
            let err_task = stderr.map(|s| {
                spawn_log_pump(
                    s,
                    LogStream::Stderr,
                    step.id.clone(),
                    Arc::clone(&seq),
                    Arc::clone(&bytes_emitted),
                    Arc::clone(&capped_notified),
                    ctx.max_job_log_bytes,
                    ctx.decrypted_secrets.values().cloned().collect(),
                    ctx.log_tx.clone(),
                )
            });

            let step_timeout = step
                .timeout_seconds
                .map(Duration::from_secs)
                .unwrap_or_else(|| Duration::from_secs(ctx.leased_job.spec.timeout_seconds));
            let remaining_job = job_deadline.saturating_duration_since(tokio::time::Instant::now());
            let effective_timeout = step_timeout.min(remaining_job);

            let mut step_state = StepRunState::Succeeded;
            let mut exit_code: Option<i32> = None;

            tokio::select! {
                status_res = child.wait() => {
                    let status = status_res.map_err(|err| CoreError::Executor(format!("wait failed: {err}")))?;
                    exit_code = status.code();
                    if !status.success() {
                        step_state = StepRunState::Failed;
                    }
                }
                _ = ctx.cancel.cancelled() => {
                    let _ = kill_process_group(pid, ctx.grace_period_secs).await;
                    let _ = child.wait().await;
                    step_state = StepRunState::Cancelled;
                    job_status = ExprStatus::Cancelled;
                    final_state = JobRunState::Cancelled;
                    failure_reason = Some("cancelled".to_string());
                }
                _ = tokio::time::sleep(effective_timeout) => {
                    let _ = kill_process_group(pid, ctx.grace_period_secs).await;
                    let _ = child.wait().await;
                    step_state = StepRunState::TimedOut;
                    job_status = ExprStatus::Failure;
                    final_state = JobRunState::TimedOut;
                    failure_reason = Some(format!("step '{}' timed out", step.id));
                }
            }

            if let Some(t) = out_task {
                let _ = t.await;
            }
            if let Some(t) = err_task {
                let _ = t.await;
            }

            let parsed_outputs =
                read_and_redact_output_file(&output_file, output_redactor.as_ref()).await;
            let _ = tokio::fs::remove_file(&output_file).await;
            if !parsed_outputs.is_empty() {
                step_outputs.insert(step.id.clone(), parsed_outputs.clone());
            }

            if step_state == StepRunState::Failed && !step.continue_on_error {
                job_status = ExprStatus::Failure;
                final_state = JobRunState::Failed;
                failure_reason = Some(format!(
                    "step '{}' failed with exit code {:?}",
                    step.id, exit_code
                ));
            }
            last_exit_code = exit_code;

            step_outcomes.push(StepOutcome {
                step_id: step.id.clone(),
                state: step_state,
                exit_code,
                started_at: step_start_at,
                finished_at: Utc::now(),
                log_start_seq,
                log_end_seq: seq.load(Ordering::Relaxed),
                outputs: parsed_outputs,
            });
        }

        let mut job_outputs = BTreeMap::new();
        if !ctx.leased_job.spec.outputs.is_empty() {
            let mut job_env = BTreeMap::new();
            job_env.extend(ctx.leased_job.run_env.clone());
            job_env.extend(ctx.leased_job.spec.env.clone());
            let final_expr_ctx = ExprContext {
                status: job_status,
                env: job_env,
                inputs: ctx.leased_job.inputs.clone(),
                steps: step_outputs,
                needs: ctx.leased_job.needs_outputs.clone(),
                trigger_type: ctx.leased_job.trigger_type.clone(),
                trigger_ref_name: ctx.leased_job.ref_name.clone(),
            };
            for (k, tmpl) in &ctx.leased_job.spec.outputs {
                let rendered = render_template(tmpl, &final_expr_ctx, false);
                let redacted = match output_redactor.as_ref() {
                    Some(r) => r.redact_str(&rendered),
                    None => rendered,
                };
                job_outputs.insert(k.clone(), redacted);
            }
        }

        Ok(JobExecutionReport {
            final_state,
            exit_code: last_exit_code,
            failure_reason,
            steps: step_outcomes,
            outputs: job_outputs,
        })
    }

    async fn force_cleanup(
        &self,
        handle: &RuntimeHandle,
        grace_secs: u64,
    ) -> Result<(), CoreError> {
        match handle {
            RuntimeHandle::Process {
                pid,
                pgid,
                start_ticks,
            } => {
                if let Some(actual) = read_proc_start_ticks(*pid) {
                    if actual == *start_ticks {
                        kill_process_group(*pgid, grace_secs).await?;
                    }
                }
                Ok(())
            }
            RuntimeHandle::Container { .. } => Ok(()),
        }
    }
}

async fn resolve_step_execution(
    step: &crate::pipeline::schema::StepSpec,
    workspace_dir: &std::path::Path,
) -> Result<(String, BTreeMap<String, String>), CoreError> {
    use crate::pipeline::actions::{
        build_action_input_env, load_action_manifest, parse_action_ref, resolve_builtin_shim,
        ActionRef,
    };

    if let Some(script) = &step.run {
        return Ok((script.clone(), BTreeMap::new()));
    }
    let Some(uses) = &step.uses else {
        return Err(CoreError::Executor(format!(
            "step '{}' defines neither 'run' nor 'uses'",
            step.id
        )));
    };

    let parsed = parse_action_ref(uses)?;
    if let Some(shim) = resolve_builtin_shim(&parsed, &step.with) {
        return Ok((shim.script, shim.env));
    }

    match parsed {
        ActionRef::Local(rel) => {
            let dir = safe_join_contained(workspace_dir, &rel)?;
            let manifest = load_action_manifest(&dir)?;
            let mut env = build_action_input_env(&step.with);
            let mut parts = Vec::new();
            for cs in manifest.runs.steps {
                env.extend(cs.env);
                if let Some(r) = cs.run {
                    parts.push(r);
                }
            }
            Ok((parts.join("\n"), env))
        }
        ActionRef::Remote { .. } => Err(CoreError::Executor(format!(
            "action '{uses}' is not a built-in shim; use a local composite action ('./path/to/action') or replace with a 'run:' step"
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_log_pump<R>(
    mut reader: R,
    stream: LogStream,
    step_id: String,
    seq: Arc<AtomicU64>,
    bytes_emitted: Arc<AtomicU64>,
    capped_notified: Arc<AtomicBool>,
    max_job_bytes: u64,
    secrets: Vec<zeroize::Zeroizing<String>>,
    log_tx: mpsc::Sender<LogEntry>,
) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut redactor = SecretRedactor::from_secrets(secrets.iter()).ok();
        let mut buf = [0u8; 4096];
        let mut line_buf: Vec<u8> = Vec::new();

        while let Ok(n) = reader.read(&mut buf).await {
            if n == 0 {
                break;
            }
            // After hitting the per-job log cap, continue draining to discard to prevent SIGPIPE/deadlock.
            if bytes_emitted.load(Ordering::Relaxed) >= max_job_bytes {
                if !capped_notified.swap(true, Ordering::SeqCst) {
                    let s = seq.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = log_tx
                        .send(LogEntry {
                            seq: s,
                            timestamp_ms: Utc::now().timestamp_millis(),
                            stream: LogStream::System,
                            step_id: Some(step_id.clone()),
                            text: format!(
                                "[flamingoo] log cap ({max_job_bytes} bytes) reached; draining remaining output"
                            ),
                        })
                        .await;
                }
                continue;
            }

            let redacted = match redactor.as_mut() {
                Some(r) => r.process_chunk(&buf[..n]),
                None => buf[..n].to_vec(),
            };
            line_buf.extend_from_slice(&redacted);
            flush_complete_lines(
                &mut line_buf,
                stream,
                &step_id,
                &seq,
                &bytes_emitted,
                &log_tx,
            )
            .await;
        }

        if let Some(r) = redactor.as_mut() {
            line_buf.extend_from_slice(&r.finish());
        }
        if !line_buf.is_empty() && bytes_emitted.load(Ordering::Relaxed) < max_job_bytes {
            let text = String::from_utf8_lossy(&line_buf).into_owned();
            bytes_emitted.fetch_add(text.len() as u64, Ordering::Relaxed);
            let s = seq.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = log_tx
                .send(LogEntry {
                    seq: s,
                    timestamp_ms: Utc::now().timestamp_millis(),
                    stream,
                    step_id: Some(step_id),
                    text,
                })
                .await;
        }
    })
}

async fn flush_complete_lines(
    line_buf: &mut Vec<u8>,
    stream: LogStream,
    step_id: &str,
    seq: &Arc<AtomicU64>,
    bytes_emitted: &Arc<AtomicU64>,
    log_tx: &mpsc::Sender<LogEntry>,
) {
    while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
        let mut line = line_buf.drain(..=pos).collect::<Vec<u8>>();
        if line.ends_with(b"\n") {
            line.pop();
        }
        if line.ends_with(b"\r") {
            line.pop();
        }
        let text = String::from_utf8_lossy(&line).into_owned();
        bytes_emitted.fetch_add(text.len() as u64 + 1, Ordering::Relaxed);
        let s = seq.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = log_tx
            .send(LogEntry {
                seq: s,
                timestamp_ms: Utc::now().timestamp_millis(),
                stream,
                step_id: Some(step_id.to_string()),
                text,
            })
            .await;
    }
}

const MAX_OUTPUT_FILE_BYTES: u64 = 1024 * 1024;

async fn read_and_redact_output_file(
    path: &std::path::Path,
    redactor: Option<&SecretRedactor>,
) -> BTreeMap<String, String> {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return BTreeMap::new();
    };
    if meta.len() == 0 || meta.len() > MAX_OUTPUT_FILE_BYTES {
        return BTreeMap::new();
    }
    let Ok(bytes) = tokio::fs::read(path).await else {
        return BTreeMap::new();
    };
    let content = String::from_utf8_lossy(&bytes);
    let raw = parse_output_file(&content);
    if let Some(r) = redactor {
        raw.into_iter()
            .map(|(k, v)| (k, r.redact_str(&v)))
            .collect()
    } else {
        raw
    }
}

/// Parses GitHub Actions-compatible `key=value` and `key<<DELIM ... DELIM` output lines.
fn parse_output_file(content: &str) -> BTreeMap<String, String> {
    let mut outputs = BTreeMap::new();
    let mut lines = content.lines();
    while let Some(raw_line) = lines.next() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        if let Some((key, delim)) = line.split_once("<<") {
            let key = key.trim();
            if key.is_empty() || delim.is_empty() {
                continue;
            }
            let mut value_lines = Vec::new();
            for next_raw in lines.by_ref() {
                let next_line = next_raw.strip_suffix('\r').unwrap_or(next_raw);
                if next_line == delim {
                    break;
                }
                value_lines.push(next_line);
            }
            outputs.insert(key.to_string(), value_lines.join("\n"));
        } else if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if !key.is_empty() {
                outputs.insert(key.to_string(), value.to_string());
            }
        }
    }
    outputs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{JobRunId, PipelineId, RunId};
    use crate::pipeline::schema::{JobSpec, StepSpec};
    use crate::queue::LeasedJob;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn executes_step_and_redacts_secret_in_logs() {
        let dir = tempfile::tempdir().unwrap();
        let (log_tx, mut log_rx) = mpsc::channel(128);
        let (handle_tx, _handle_rx) = mpsc::channel(4);
        let mut secrets = BTreeMap::new();
        secrets.insert(
            "API_KEY".to_string(),
            zeroize::Zeroizing::new("top-secret-token-99".to_string()),
        );

        let runner =
            LocalShellRunner::new(vec!["self-hosted".into(), "linux".into(), "shell".into()]);
        let ctx = RunnerContext {
            instance_id: "test".to_string(),
            leased_job: LeasedJob {
                job_run_id: JobRunId::new(),
                run_id: RunId::new(),
                pipeline_id: PipelineId::new(),
                job_key: "test".to_string(),
                lease_token: "lse_test".to_string(),
                lease_expires_at: Utc::now() + chrono::Duration::seconds(60),
                spec: JobSpec {
                    name: Some("Test".to_string()),
                    runs_on: vec!["shell".to_string()],
                    executor: None,
                    image: None,
                    image_pull_timeout_seconds: 300,
                    needs: vec![],
                    outputs: BTreeMap::new(),
                    condition: None,
                    timeout_seconds: 30,
                    env: BTreeMap::new(),
                    secrets: vec!["API_KEY".to_string()],
                    working_dir: None,
                    artifacts: None,
                    steps: vec![StepSpec {
                        id: "echo".to_string(),
                        name: "Echo".to_string(),
                        run: Some("echo \"key=$API_KEY\"".to_string()),
                        uses: None,
                        with: BTreeMap::new(),
                        shell: None,
                        working_dir: None,
                        env: BTreeMap::new(),
                        condition: None,
                        timeout_seconds: Some(10),
                        continue_on_error: false,
                    }],
                },
                run_env: BTreeMap::new(),
                inputs: BTreeMap::new(),
                trigger_type: "manual".to_string(),
                ref_name: "main".to_string(),
                required_labels: vec!["shell".to_string()],
                needs_outputs: BTreeMap::new(),
            },
            workspace_dir: dir.path().to_path_buf(),
            artifact_download_dir: dir.path().join(".artifacts"),
            decrypted_secrets: secrets,
            log_tx,
            cancel: CancellationToken::new(),
            grace_period_secs: 2,
            max_job_log_bytes: 1024 * 1024,
            handle_reporter: handle_tx,
        };

        let report = runner.execute(ctx).await.unwrap();
        assert_eq!(report.final_state, JobRunState::Succeeded);
        drop(report);

        let mut lines = Vec::new();
        while let Ok(ev) = log_rx.try_recv() {
            lines.push(ev.text);
        }
        let joined = lines.join("\n");
        assert!(!joined.contains("top-secret-token-99"));
        assert!(joined.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn cancels_process_group_including_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let (log_tx, _log_rx) = mpsc::channel(32);
        let (handle_tx, mut handle_rx) = mpsc::channel(4);
        let cancel = CancellationToken::new();

        let runner = LocalShellRunner::new(vec!["shell".into()]);
        let ctx = RunnerContext {
            instance_id: "test".to_string(),
            leased_job: LeasedJob {
                job_run_id: JobRunId::new(),
                run_id: RunId::new(),
                pipeline_id: PipelineId::new(),
                job_key: "cancel".to_string(),
                lease_token: "lse_cancel".to_string(),
                lease_expires_at: Utc::now() + chrono::Duration::seconds(60),
                spec: JobSpec {
                    name: None,
                    runs_on: vec!["shell".to_string()],
                    executor: None,
                    image: None,
                    image_pull_timeout_seconds: 300,
                    needs: vec![],
                    outputs: BTreeMap::new(),
                    condition: None,
                    timeout_seconds: 60,
                    env: BTreeMap::new(),
                    secrets: vec![],
                    working_dir: None,
                    artifacts: None,
                    steps: vec![StepSpec {
                        id: "hang".to_string(),
                        name: "Hang".to_string(),
                        run: Some(format!(
                            "sleep 120 & echo $! > '{}' && wait",
                            pidfile.display()
                        )),
                        uses: None,
                        with: BTreeMap::new(),
                        shell: None,
                        working_dir: None,
                        env: BTreeMap::new(),
                        condition: None,
                        timeout_seconds: Some(60),
                        continue_on_error: false,
                    }],
                },
                run_env: BTreeMap::new(),
                inputs: BTreeMap::new(),
                trigger_type: "manual".to_string(),
                ref_name: "main".to_string(),
                required_labels: vec!["shell".to_string()],
                needs_outputs: BTreeMap::new(),
            },
            workspace_dir: dir.path().to_path_buf(),
            artifact_download_dir: dir.path().join(".artifacts"),
            decrypted_secrets: BTreeMap::new(),
            log_tx,
            cancel: cancel.clone(),
            grace_period_secs: 2,
            max_job_log_bytes: 1024 * 1024,
            handle_reporter: handle_tx,
        };

        let task = tokio::spawn(async move { runner.execute(ctx).await });
        let _handle = handle_rx.recv().await.unwrap();
        for _ in 0..30 {
            if pidfile.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let gpid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        cancel.cancel();

        let report = task.await.unwrap().unwrap();
        assert_eq!(report.final_state, JobRunState::Cancelled);
        tokio::time::sleep(Duration::from_millis(150)).await;
        // Grandchild must no longer exist (or be a live non-zombie process).
        let alive = std::fs::read_to_string(format!("/proc/{gpid}/stat"))
            .map(|s| !s.contains(") Z "))
            .unwrap_or(false);
        assert!(!alive, "grandchild pid {gpid} is still alive after cancel");
    }

    #[test]
    fn parses_key_value_and_heredoc_outputs() {
        let content = "greeting=hello world!\nempty=\nmulti<<EOF\nline 1\nline 2\nEOF\n";
        let out = parse_output_file(content);
        assert_eq!(
            out.get("greeting").map(String::as_str),
            Some("hello world!")
        );
        assert_eq!(out.get("empty").map(String::as_str), Some(""));
        assert_eq!(out.get("multi").map(String::as_str), Some("line 1\nline 2"));
    }

    #[tokio::test]
    async fn captures_step_and_job_outputs_and_renders_needs_templates() {
        let dir = tempfile::tempdir().unwrap();
        let (log_tx, mut log_rx) = mpsc::channel(128);
        let (handle_tx, _handle_rx) = mpsc::channel(4);
        let mut job_outputs = BTreeMap::new();
        job_outputs.insert(
            "greeting".to_string(),
            "${{ steps.say_hi.outputs.greeting }}".to_string(),
        );
        job_outputs.insert(
            "secret_echo".to_string(),
            "${{ steps.say_hi.outputs.secret_val }}".to_string(),
        );
        let mut secrets = BTreeMap::new();
        secrets.insert(
            "MY_TOK".to_string(),
            zeroize::Zeroizing::new("super-secret-value-42".to_string()),
        );

        let runner = LocalShellRunner::new(vec!["shell".into()]);
        let greet_ctx = RunnerContext {
            instance_id: "test".to_string(),
            leased_job: LeasedJob {
                job_run_id: JobRunId::new(),
                run_id: RunId::new(),
                pipeline_id: PipelineId::new(),
                job_key: "greet".to_string(),
                lease_token: "lse_greet".to_string(),
                lease_expires_at: Utc::now() + chrono::Duration::seconds(60),
                spec: JobSpec {
                    name: Some("Greet".to_string()),
                    runs_on: vec!["shell".to_string()],
                    executor: None,
                    image: None,
                    image_pull_timeout_seconds: 300,
                    needs: vec![],
                    outputs: job_outputs,
                    condition: None,
                    timeout_seconds: 30,
                    env: BTreeMap::new(),
                    secrets: vec!["MY_TOK".to_string()],
                    working_dir: None,
                    artifacts: None,
                    steps: vec![
                        StepSpec {
                            id: "say_hi".to_string(),
                            name: "Say hi".to_string(),
                            run: Some(
                                "msg=\"hello world!\"\necho \"greeting=$msg\" >> \"$RUNNER_OUTPUT\"\necho \"secret_val=$MY_TOK\" >> \"$GITHUB_OUTPUT\""
                                    .to_string(),
                            ),
                            uses: None,
                            with: BTreeMap::new(),
                            shell: None,
                            working_dir: None,
                            env: BTreeMap::new(),
                            condition: None,
                            timeout_seconds: Some(10),
                            continue_on_error: false,
                        },
                        StepSpec {
                            id: "check_step".to_string(),
                            name: "Check step output".to_string(),
                            run: Some(
                                "echo \"step_saw=${{ steps.say_hi.outputs.greeting }}\""
                                    .to_string(),
                            ),
                            uses: None,
                            with: BTreeMap::new(),
                            shell: None,
                            working_dir: None,
                            env: BTreeMap::new(),
                            condition: Some("steps.say_hi.outputs.greeting == 'hello world!'".to_string()),
                            timeout_seconds: Some(10),
                            continue_on_error: false,
                        },
                    ],
                },
                run_env: BTreeMap::new(),
                inputs: BTreeMap::new(),
                trigger_type: "manual".to_string(),
                ref_name: "main".to_string(),
                required_labels: vec!["shell".to_string()],
                needs_outputs: BTreeMap::new(),
            },
            workspace_dir: dir.path().to_path_buf(),
            artifact_download_dir: dir.path().join(".artifacts"),
            decrypted_secrets: secrets,
            log_tx,
            cancel: CancellationToken::new(),
            grace_period_secs: 2,
            max_job_log_bytes: 1024 * 1024,
            handle_reporter: handle_tx,
        };

        let greet_report = runner.execute(greet_ctx).await.unwrap();
        assert_eq!(greet_report.final_state, JobRunState::Succeeded);
        assert_eq!(
            greet_report.outputs.get("greeting").map(String::as_str),
            Some("hello world!")
        );
        assert_eq!(
            greet_report.outputs.get("secret_echo").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(greet_report.steps[1].state, StepRunState::Succeeded);
        let mut greet_logs = Vec::new();
        while let Ok(ev) = log_rx.try_recv() {
            greet_logs.push(ev.text);
        }
        assert!(greet_logs.join("\n").contains("step_saw=hello world!"));

        let mut needs_outputs = BTreeMap::new();
        needs_outputs.insert("greet".to_string(), greet_report.outputs);
        let (log_tx2, mut log_rx2) = mpsc::channel(128);
        let (handle_tx2, _handle_rx2) = mpsc::channel(4);
        let downstream_ctx = RunnerContext {
            instance_id: "test".to_string(),
            leased_job: LeasedJob {
                job_run_id: JobRunId::new(),
                run_id: RunId::new(),
                pipeline_id: PipelineId::new(),
                job_key: "downstream".to_string(),
                lease_token: "lse_down".to_string(),
                lease_expires_at: Utc::now() + chrono::Duration::seconds(60),
                spec: JobSpec {
                    name: Some("Downstream".to_string()),
                    runs_on: vec!["shell".to_string()],
                    executor: None,
                    image: None,
                    image_pull_timeout_seconds: 300,
                    needs: vec!["greet".to_string()],
                    outputs: BTreeMap::new(),
                    condition: None,
                    timeout_seconds: 30,
                    env: BTreeMap::new(),
                    secrets: vec![],
                    working_dir: None,
                    artifacts: None,
                    steps: vec![StepSpec {
                        id: "read_need".to_string(),
                        name: "Read need".to_string(),
                        run: Some(
                            "greeting=\"${{ needs.greet.outputs.greeting }}\"\necho \"downstream_saw=$greeting\""
                                .to_string(),
                        ),
                        uses: None,
                        with: BTreeMap::new(),
                        shell: None,
                        working_dir: None,
                        env: BTreeMap::new(),
                        condition: None,
                        timeout_seconds: Some(10),
                        continue_on_error: false,
                    }],
                },
                run_env: BTreeMap::new(),
                inputs: BTreeMap::new(),
                trigger_type: "manual".to_string(),
                ref_name: "main".to_string(),
                required_labels: vec!["shell".to_string()],
                needs_outputs,
            },
            workspace_dir: dir.path().to_path_buf(),
            artifact_download_dir: dir.path().join(".artifacts"),
            decrypted_secrets: BTreeMap::new(),
            log_tx: log_tx2,
            cancel: CancellationToken::new(),
            grace_period_secs: 2,
            max_job_log_bytes: 1024 * 1024,
            handle_reporter: handle_tx2,
        };

        let down_report = runner.execute(downstream_ctx).await.unwrap();
        assert_eq!(down_report.final_state, JobRunState::Succeeded);
        let mut down_logs = Vec::new();
        while let Ok(ev) = log_rx2.try_recv() {
            down_logs.push(ev.text);
        }
        assert!(down_logs.join("\n").contains("downstream_saw=hello world!"));
    }
}
