//! `DockerContainer` executor backed by `bollard` over the local Docker Unix socket.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use async_trait::async_trait;
use bollard::container::{
    Config, CreateContainerOptions, ListContainersOptions, LogOutput, LogsOptions,
    RemoveContainerOptions, StartContainerOptions, StopContainerOptions, WaitContainerOptions,
};
use bollard::image::CreateImageOptions;
use bollard::models::HostConfig;
use bollard::Docker;
use chrono::Utc;
use futures_util::StreamExt;

use crate::error::CoreError;
use crate::runner::{
    JobExecutionReport, Runner, RunnerContext, RunnerKind, RuntimeHandle, StepOutcome,
};
use crate::security::SecretRedactor;
use crate::state::{JobRunState, StepRunState};
use crate::workspace::{LogEntry, LogStream};

#[derive(Clone)]
pub struct DockerContainerRunner {
    docker: Docker,
    capabilities: Vec<String>,
}

impl DockerContainerRunner {
    pub fn connect_local(capabilities: Vec<String>) -> Result<Self, CoreError> {
        let docker = Docker::connect_with_local_defaults()
            .map_err(|err| CoreError::Executor(format!("failed to connect to docker: {err}")))?;
        Ok(Self {
            docker,
            capabilities,
        })
    }

    /// Stops and removes any orphaned containers belonging to `instance_id`.
    pub async fn cleanup_instance_containers(&self, instance_id: &str) -> Result<usize, CoreError> {
        let mut filters = HashMap::new();
        filters.insert(
            "label".to_string(),
            vec![format!("flamingoo.instance_id={instance_id}")],
        );
        let containers = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters,
                ..Default::default()
            }))
            .await
            .map_err(|err| CoreError::Executor(format!("docker list failed: {err}")))?;

        let mut removed = 0usize;
        for c in containers {
            if let Some(id) = c.id {
                let _ = self.stop_and_remove(&id, 5).await;
                removed += 1;
            }
        }
        Ok(removed)
    }

    async fn stop_and_remove(&self, container_id: &str, grace_secs: u64) -> Result<(), CoreError> {
        let _ = self
            .docker
            .stop_container(
                container_id,
                Some(StopContainerOptions {
                    t: grace_secs as i64,
                }),
            )
            .await;
        self.docker
            .remove_container(
                container_id,
                Some(RemoveContainerOptions {
                    force: true,
                    v: true,
                    ..Default::default()
                }),
            )
            .await
            .map_err(|err| CoreError::Executor(format!("docker remove failed: {err}")))?;
        Ok(())
    }

    async fn pull_image(&self, image: &str, timeout_secs: u64) -> Result<(), CoreError> {
        let pull_fut = async {
            let mut stream = self.docker.create_image(
                Some(CreateImageOptions {
                    from_image: image,
                    ..Default::default()
                }),
                None,
                None,
            );
            while let Some(chunk) = stream.next().await {
                chunk.map_err(|err| CoreError::Executor(format!("docker pull failed: {err}")))?;
            }
            Ok::<(), CoreError>(())
        };
        tokio::time::timeout(Duration::from_secs(timeout_secs), pull_fut)
            .await
            .map_err(|_| {
                CoreError::Executor(format!(
                    "docker pull for '{image}' timed out after {timeout_secs}s"
                ))
            })?
    }
}

#[async_trait]
impl Runner for DockerContainerRunner {
    fn kind(&self) -> RunnerKind {
        RunnerKind::DockerContainer
    }

    fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    async fn execute(&self, ctx: RunnerContext) -> Result<JobExecutionReport, CoreError> {
        let image = ctx
            .leased_job
            .spec
            .image
            .as_deref()
            .ok_or_else(|| CoreError::Executor("docker job missing image".to_string()))?;

        self.pull_image(image, ctx.leased_job.spec.image_pull_timeout_seconds)
            .await?;

        let mut env_vec: Vec<String> = Vec::new();
        for (k, v) in &ctx.leased_job.run_env {
            env_vec.push(format!("{k}={v}"));
        }
        for (k, v) in &ctx.leased_job.spec.env {
            env_vec.push(format!("{k}={v}"));
        }
        for (k, v) in &ctx.decrypted_secrets {
            env_vec.push(format!("{k}={}", v.as_str()));
        }
        env_vec.push(format!("FLAMINGOO_RUN_ID={}", ctx.leased_job.run_id));
        env_vec.push(format!("FLAMINGOO_JOB_ID={}", ctx.leased_job.job_key));
        env_vec.push(format!(
            "FLAMINGOO_JOB_RUN_ID={}",
            ctx.leased_job.job_run_id
        ));
        env_vec.push("FLAMINGOO_WORKSPACE=/workspace".to_string());

        let mut labels = HashMap::new();
        labels.insert("flamingoo.instance_id".to_string(), ctx.instance_id.clone());
        labels.insert(
            "flamingoo.run_id".to_string(),
            ctx.leased_job.run_id.as_string(),
        );
        labels.insert(
            "flamingoo.job_run_id".to_string(),
            ctx.leased_job.job_run_id.as_string(),
        );

        // Concatenate job steps inside a single container invocation (v1 baseline).
        let mut combined_parts = Vec::new();
        for s in &ctx.leased_job.spec.steps {
            if let Some(run_script) = &s.run {
                combined_parts.push(format!("echo '[step:{}]'\n{}", s.id, run_script));
            } else if let Some(uses) = &s.uses {
                let parsed = crate::pipeline::actions::parse_action_ref(uses)?;
                if let Some(shim) = crate::pipeline::actions::resolve_builtin_shim(&parsed, &s.with)
                {
                    for (k, v) in shim.env {
                        env_vec.push(format!("{k}={v}"));
                    }
                    combined_parts.push(format!(
                        "echo '[step:{} uses:{}]'\n{}",
                        s.id, uses, shim.script
                    ));
                } else {
                    return Err(CoreError::Executor(format!(
                        "docker job step '{}' uses unsupported action '{uses}' (use a built-in shim or 'run:')",
                        s.id
                    )));
                }
            }
        }
        let combined_script = combined_parts.join("\n");

        let container_name = format!("flamingoo-{}", ctx.leased_job.job_run_id);
        let binds = vec![format!("{}:/workspace:rw", ctx.workspace_dir.display())];
        let host_config = HostConfig {
            binds: Some(binds),
            security_opt: Some(vec!["no-new-privileges:true".to_string()]),
            cap_drop: Some(vec!["ALL".to_string()]),
            ..Default::default()
        };

        let created = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: container_name.as_str(),
                    platform: None,
                }),
                Config {
                    image: Some(image.to_string()),
                    cmd: Some(vec![
                        "/bin/sh".to_string(),
                        "-eu".to_string(),
                        "-c".to_string(),
                        combined_script,
                    ]),
                    working_dir: Some("/workspace".to_string()),
                    env: Some(env_vec),
                    labels: Some(labels),
                    host_config: Some(host_config),
                    ..Default::default()
                },
            )
            .await
            .map_err(|err| CoreError::Executor(format!("docker create failed: {err}")))?;

        let cid = created.id;
        let _ = ctx
            .handle_reporter
            .send(RuntimeHandle::Container {
                container_id: cid.clone(),
            })
            .await;

        let started_at = Utc::now();
        if let Err(err) = self
            .docker
            .start_container(&cid, None::<StartContainerOptions<String>>)
            .await
        {
            let _ = self.stop_and_remove(&cid, 1).await;
            return Err(CoreError::Executor(format!("docker start failed: {err}")));
        }

        let redactor = SecretRedactor::from_secrets(ctx.decrypted_secrets.values()).ok();
        let log_tx = ctx.log_tx.clone();
        let mut log_stream = self.docker.logs::<String>(
            &cid,
            Some(LogsOptions {
                follow: true,
                stdout: true,
                stderr: true,
                ..Default::default()
            }),
        );
        let log_task = tokio::spawn(async move {
            let mut seq = 0u64;
            while let Some(Ok(item)) = log_stream.next().await {
                let (stream, raw) = match item {
                    LogOutput::StdOut { message } => (LogStream::Stdout, message),
                    LogOutput::StdErr { message } => (LogStream::Stderr, message),
                    _ => continue,
                };
                let text = String::from_utf8_lossy(&raw);
                let cleaned = match &redactor {
                    Some(r) => r.redact_str(text.trim_end_matches('\n')),
                    None => text.trim_end_matches('\n').to_string(),
                };
                seq += 1;
                let _ = log_tx
                    .send(LogEntry {
                        seq,
                        timestamp_ms: Utc::now().timestamp_millis(),
                        stream,
                        step_id: None,
                        text: cleaned,
                    })
                    .await;
            }
            seq
        });

        let mut wait_stream = self
            .docker
            .wait_container(&cid, None::<WaitContainerOptions<String>>);

        let (final_state, exit_code, failure_reason) = tokio::select! {
            wait_res = wait_stream.next() => {
                match wait_res {
                    Some(Ok(resp)) => {
                        let code = i32::try_from(resp.status_code).unwrap_or(-1);
                        if code == 0 {
                            (JobRunState::Succeeded, Some(0), None)
                        } else {
                            (JobRunState::Failed, Some(code), Some(format!("container exited with code {code}")))
                        }
                    }
                    Some(Err(err)) => (JobRunState::Failed, None, Some(format!("docker wait failed: {err}"))),
                    None => (JobRunState::Failed, None, Some("docker wait stream closed".to_string())),
                }
            }
            _ = ctx.cancel.cancelled() => {
                let _ = self.stop_and_remove(&cid, ctx.grace_period_secs).await;
                (JobRunState::Cancelled, None, Some("cancelled".to_string()))
            }
            _ = tokio::time::sleep(Duration::from_secs(ctx.leased_job.spec.timeout_seconds)) => {
                let _ = self.stop_and_remove(&cid, ctx.grace_period_secs).await;
                (JobRunState::TimedOut, None, Some("container job timed out".to_string()))
            }
        };

        let last_seq = log_task.await.unwrap_or(0);
        let _ = self.stop_and_remove(&cid, 1).await;

        let finished_at = Utc::now();
        let step_state = match final_state {
            JobRunState::Succeeded => StepRunState::Succeeded,
            JobRunState::Cancelled => StepRunState::Cancelled,
            JobRunState::TimedOut => StepRunState::TimedOut,
            _ => StepRunState::Failed,
        };
        let steps = ctx
            .leased_job
            .spec
            .steps
            .iter()
            .map(|s| StepOutcome {
                step_id: s.id.clone(),
                state: step_state,
                exit_code,
                started_at,
                finished_at,
                log_start_seq: 1,
                log_end_seq: last_seq,
                outputs: BTreeMap::new(),
            })
            .collect();

        Ok(JobExecutionReport {
            final_state,
            exit_code,
            failure_reason,
            steps,
            outputs: BTreeMap::new(),
        })
    }

    async fn force_cleanup(
        &self,
        handle: &RuntimeHandle,
        grace_secs: u64,
    ) -> Result<(), CoreError> {
        match handle {
            RuntimeHandle::Container { container_id } => {
                self.stop_and_remove(container_id, grace_secs).await
            }
            RuntimeHandle::Process { .. } => Ok(()),
        }
    }
}
