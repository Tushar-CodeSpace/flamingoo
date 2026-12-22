//! `flamingood` controller daemon binary.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use tokio_util::sync::CancellationToken;

use flamingoo_core::ids::RunnerId;
use flamingoo_core::security::{generate_token, hash_password, hash_token, MasterKey, SecretVault};
use flamingoo_core::storage::repo_runners::{register_runner, NewRunner};
use flamingoo_core::storage::repo_settings::{get_setting, set_setting};
use flamingoo_core::storage::Database;
use flamingood::api::{build_router, AppState};
use flamingood::auth::AuthService;
use flamingood::config::AppConfig;
use flamingood::dispatcher::DispatcherHandle;
use flamingood::embedded_runner::spawn_embedded_runner;
use flamingood::events::EventHub;
use flamingood::janitor::spawn_janitor;
use flamingood::recovery::{reconcile, InstanceLock};
use flamingood::scheduler::spawn_scheduler;
use zeroize::Zeroizing;

#[derive(Debug, Parser)]
#[command(name = "flamingood", version, about = "flamingoo controller daemon")]
struct Cli {
    #[arg(long, default_value = "/etc/flamingoo/flamingood.toml")]
    config: PathBuf,
    #[arg(long)]
    bind: Option<std::net::SocketAddr>,
    #[arg(long, default_value_t = false)]
    allow_embedded_shell: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Registers the local flamingoo-worker runner while flamingood.service is stopped.
    InitLocalAgent {
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long, default_value = "local-worker")]
        name: String,
    },
    /// Sets or resets the single-admin bootstrap password (reads from stdin or --password).
    SetAdminPassword {
        #[arg(long, default_value = "admin")]
        username: String,
        #[arg(long)]
        password: Option<String>,
    },
}

fn load_master_key(config: &AppConfig) -> Result<MasterKey, Box<dyn std::error::Error>> {
    if let Ok(b64) = std::env::var("FLAMINGOO_MASTER_KEY") {
        return Ok(MasterKey::from_base64(&b64)?);
    }
    if let Some(ref path) = config.master_key_file {
        if path.exists() {
            return Ok(MasterKey::from_file(path)?);
        }
    }
    let fallback = config.data_dir.join("master.key");
    if fallback.exists() {
        return Ok(MasterKey::from_file(&fallback)?);
    }
    tracing::warn!(path = %fallback.display(), "generating ephemeral local dev master.key (0600)");
    std::fs::create_dir_all(&config.data_dir)?;
    let key = MasterKey::generate();
    std::fs::write(&fallback, key.to_base64().as_str())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(key)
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
    let mut config = AppConfig::load(&cli.config)?;
    if let Some(bind) = cli.bind {
        config.bind_addr = bind;
    }
    if cli.allow_embedded_shell {
        config.allow_embedded_shell = true;
    }

    match cli.command {
        Some(Command::InitLocalAgent { db, name }) => {
            let db_path = db.unwrap_or_else(|| config.db_path());
            let _lock = InstanceLock::acquire(&config.lock_path())?;
            let database = Database::open(&db_path).await?;
            let runner_id = RunnerId::new();
            let token = generate_token("flr_")?;
            let token_hash = hash_token(token.as_str());
            let execs = vec!["shell".to_string()];
            let labels = vec![
                "self-hosted".to_string(),
                "linux".to_string(),
                "shell".to_string(),
            ];
            register_runner(
                database.writer(),
                NewRunner {
                    id: runner_id,
                    name: &name,
                    is_embedded: false,
                    executor_kinds: &execs,
                    labels: &labels,
                    max_concurrency: 2,
                    token_hash: Some(&token_hash),
                    version: env!("CARGO_PKG_VERSION"),
                },
            )
            .await?;
            println!("FLAMINGOO_RUNNER_ID={runner_id}");
            println!("FLAMINGOO_AGENT_TOKEN={}", token.as_str());
            database.close().await;
            return Ok(());
        }
        Some(Command::SetAdminPassword { username, password }) => {
            let _lock = InstanceLock::acquire(&config.lock_path())?;
            let database = Database::open(&config.db_path()).await?;
            let pw = match password {
                Some(p) => Zeroizing::new(p),
                None => {
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    Zeroizing::new(line.trim().to_string())
                }
            };
            if pw.is_empty() {
                return Err("password must not be empty".into());
            }
            let hash = hash_password(pw).await?;
            set_setting(database.writer(), "admin_username", &username).await?;
            set_setting(database.writer(), "admin_password_hash", &hash).await?;
            println!("admin password updated for '{username}'");
            database.close().await;
            return Ok(());
        }
        None => {}
    }

    let _lock = InstanceLock::acquire(&config.lock_path())?;
    let master_key = load_master_key(&config)?;
    let vault = Arc::new(SecretVault::new(&master_key, 1));
    let db = Database::open(&config.db_path()).await?;

    // Bootstrap admin credentials on fresh install (defaults to admin / admin for local-first UX).
    if get_setting(db.reader(), "admin_password_hash")
        .await?
        .is_none()
    {
        let user =
            std::env::var("FLAMINGOO_ADMIN_USERNAME").unwrap_or_else(|_| "admin".to_string());
        let (pw, used_default) = match std::env::var("FLAMINGOO_ADMIN_PASSWORD") {
            Ok(p) if !p.is_empty() => (p, false),
            _ => ("admin".to_string(), true),
        };
        let hash = hash_password(Zeroizing::new(pw)).await?;
        set_setting(db.writer(), "admin_username", &user).await?;
        set_setting(db.writer(), "admin_password_hash", &hash).await?;
        if used_default {
            tracing::warn!(
                username = %user,
                "initialized default admin credentials (admin/admin); change with 'flamingood set-admin-password' before exposing beyond localhost"
            );
        } else {
            tracing::info!(username = %user, "initialized bootstrap admin credentials from env");
        }
    }

    reconcile(
        &db,
        &config.instance_id,
        config.limits.cancel_grace_secs,
        config.scheduler.remote_lease_startup_grace_secs,
    )
    .await?;

    let auth = AuthService::init(db.clone(), &master_key).await?;
    let events = EventHub::new();
    let cancel = CancellationToken::new();
    let dispatcher = DispatcherHandle::spawn(
        db.clone(),
        Arc::clone(&vault),
        config.scheduler.global_active_cap,
        config.scheduler.lease_ttl_secs,
        cancel.clone(),
    );

    spawn_scheduler(
        db.clone(),
        dispatcher.clone(),
        events.clone(),
        cancel.clone(),
    );
    spawn_janitor(db.clone(), config.clone(), cancel.clone());

    if config.allow_embedded_shell {
        tracing::warn!(
            "embedded LocalShell enabled: shares controller UID and has zero secret isolation"
        );
        spawn_embedded_runner(
            db.clone(),
            dispatcher.clone(),
            events.clone(),
            config.clone(),
            cancel.clone(),
        );
    }

    let state = AppState {
        db: db.clone(),
        vault,
        auth,
        dispatcher,
        events,
        config: config.clone(),
    };
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(config.bind_addr).await?;
    tracing::info!(bind = %config.bind_addr, "flamingood listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(cancel))
        .await?;
    db.close().await;
    Ok(())
}

async fn shutdown_signal(cancel: CancellationToken) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received");
    cancel.cancel();
}
