//! `flamingoo-cli` client and worker agent binary.

mod agent;
mod client;

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde_json::json;
use zeroize::Zeroizing;

use flamingoo_core::pipeline::{DagPlanner, KahnDagPlanner, PipelineParser, SerdeYamlParser};

use crate::agent::{run_agent, AgentConfig};
use crate::client::ApiClient;

#[derive(Debug, Parser)]
#[command(
    name = "flamingoo-cli",
    version,
    about = "flamingoo CLI and worker agent"
)]
struct Cli {
    #[arg(
        long,
        env = "FLAMINGOO_SERVER",
        default_value = "http://127.0.0.1:8080"
    )]
    server: String,
    #[arg(long, env = "FLAMINGOO_TOKEN")]
    token: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Validates a pipeline YAML file locally without contacting flamingood.
    Validate { file: PathBuf },
    /// Prints the computed deterministic DAG layers for a pipeline YAML file.
    Dag { file: PathBuf },
    /// Run management commands.
    Run {
        #[command(subcommand)]
        action: RunAction,
    },
    /// Secret management commands.
    Secret {
        #[command(subcommand)]
        action: SecretAction,
    },
    /// Runner management commands.
    Runner {
        #[command(subcommand)]
        action: RunnerAction,
    },
    /// Runs the outbound polling worker agent loop.
    Agent {
        #[arg(long, env = "FLAMINGOO_RUNNER_ID")]
        runner_id: Option<String>,
        #[arg(long, env = "FLAMINGOO_AGENT_TOKEN_FILE")]
        token_file: Option<PathBuf>,
        #[arg(
            long,
            env = "FLAMINGOO_WORKSPACE_ROOT",
            default_value = "/var/lib/flamingoo-worker"
        )]
        workspace_root: PathBuf,
        #[arg(long, env = "FLAMINGOO_CONCURRENCY", default_value_t = 2)]
        concurrency: usize,
    },
}

#[derive(Debug, Subcommand)]
enum RunAction {
    Trigger {
        pipeline: String,
        #[arg(long, default_value = "main")]
        ref_name: String,
        #[arg(long, default_value_t = 50)]
        priority: i64,
    },
    List,
    Status {
        run_id: String,
    },
    Cancel {
        run_id: String,
    },
    Logs {
        job_run_id: String,
        #[arg(long, default_value_t = 1)]
        from_seq: u64,
    },
}

#[derive(Debug, Subcommand)]
enum SecretAction {
    Set {
        name: String,
        #[arg(long, default_value = "global")]
        scope: String,
        #[arg(long)]
        pipeline_id: Option<String>,
    },
    List,
    Rm {
        secret_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum RunnerAction {
    List,
    Drain { runner_id: String },
    Undrain { runner_id: String },
    Rm { runner_id: String },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let cli = Cli::parse();
    let api = ApiClient::new(&cli.server, cli.token.clone());

    match cli.command {
        Command::Validate { file } => {
            let yaml = std::fs::read_to_string(&file)?;
            let parsed = SerdeYamlParser.parse(&yaml)?;
            let plan = KahnDagPlanner.plan(&parsed.spec)?;
            println!(
                "valid: name={} jobs={} layers={} sha256={}",
                parsed.spec.name,
                plan.topo_order.len(),
                plan.layers.len(),
                parsed.content_hash
            );
        }
        Command::Dag { file } => {
            let yaml = std::fs::read_to_string(&file)?;
            let parsed = SerdeYamlParser.parse(&yaml)?;
            let plan = KahnDagPlanner.plan(&parsed.spec)?;
            println!("{}", serde_json::to_string_pretty(&plan)?);
        }
        Command::Run { action } => match action {
            RunAction::Trigger {
                pipeline,
                ref_name,
                priority,
            } => {
                let res = api
                    .post_json(
                        &format!("/api/v1/pipelines/{pipeline}/runs"),
                        Some(json!({ "ref_name": ref_name, "priority": priority })),
                    )
                    .await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            RunAction::List => {
                let res = api.get_json("/api/v1/runs").await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            RunAction::Status { run_id } => {
                let res = api.get_json(&format!("/api/v1/runs/{run_id}")).await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            RunAction::Cancel { run_id } => {
                let res = api
                    .post_json(&format!("/api/v1/runs/{run_id}/cancel"), Some(json!({})))
                    .await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            RunAction::Logs {
                job_run_id,
                from_seq,
            } => {
                let res = api
                    .get_json(&format!(
                        "/api/v1/job-runs/{job_run_id}/logs?from_seq={from_seq}"
                    ))
                    .await?;
                if let Some(items) = res.get("items").and_then(|v| v.as_array()) {
                    for line in items {
                        println!(
                            "[{}] {}",
                            line.get("seq").and_then(|v| v.as_u64()).unwrap_or(0),
                            line.get("text").and_then(|v| v.as_str()).unwrap_or("")
                        );
                    }
                }
            }
        },
        Command::Secret { action } => match action {
            SecretAction::Set {
                name,
                scope,
                pipeline_id,
            } => {
                let mut value = String::new();
                std::io::stdin().read_line(&mut value)?;
                let trimmed = Zeroizing::new(value.trim_end_matches(&['\r', '\n'][..]).to_string());
                let res = api
                    .put_json(
                        "/api/v1/secrets",
                        json!({
                            "scope": scope,
                            "pipeline_id": pipeline_id,
                            "name": name,
                            "value": trimmed.as_str(),
                        }),
                    )
                    .await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            SecretAction::List => {
                let res = api.get_json("/api/v1/secrets").await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            SecretAction::Rm { secret_id } => {
                api.delete(&format!("/api/v1/secrets/{secret_id}")).await?;
                println!("deleted {secret_id}");
            }
        },
        Command::Runner { action } => match action {
            RunnerAction::List => {
                let res = api.get_json("/api/v1/runners").await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            RunnerAction::Drain { runner_id } => {
                let res = api
                    .post_json(&format!("/api/v1/runners/{runner_id}/drain"), None)
                    .await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            RunnerAction::Undrain { runner_id } => {
                let res = api
                    .post_json(&format!("/api/v1/runners/{runner_id}/undrain"), None)
                    .await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            RunnerAction::Rm { runner_id } => {
                api.delete(&format!("/api/v1/runners/{runner_id}")).await?;
                println!("deleted {runner_id}");
            }
        },
        Command::Agent {
            runner_id,
            token_file,
            workspace_root,
            concurrency,
        } => {
            let token = if let Some(tok) = cli.token {
                Zeroizing::new(tok)
            } else if let Some(tf) = token_file {
                Zeroizing::new(std::fs::read_to_string(tf)?.trim().to_string())
            } else {
                return Err("provide --token or --token-file for agent mode".into());
            };
            run_agent(AgentConfig {
                server_url: cli.server,
                token,
                runner_id,
                workspace_root,
                concurrency: concurrency.max(1),
            })
            .await?;
        }
    }

    Ok(())
}
