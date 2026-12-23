use std::path::PathBuf;

use clap::{Parser, Subcommand};
use kerna::{
    config::Config,
    http::build_router,
    ingest::{IngestOptions, ingest_jsonl_str, ingest_path},
    lambda::run_lambda,
    mcp::run_stdio,
    models::{BrainScope, HorizonClass, MemoryKind, Role, Sensitivity},
    service::KernaService,
};
use tracing_subscriber::{EnvFilter, fmt};

#[derive(Parser)]
#[command(
    name = "kerna",
    version,
    about = "Shared brain, personal brain for company AI agents (single-binary Rust MCP server)."
)]
struct Cli {
    /// Directory for local isolated SQLite databases (ignored when KERNA_TURSO_META_URL is set).
    #[arg(long, env = "KERNA_DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP server (Embedded Web UI + REST API + Stateless Streamable HTTP MCP at /mcp).
    Serve {
        /// Address to bind (e.g. 127.0.0.1:8080 or 0.0.0.0:8080).
        #[arg(long, env = "KERNA_BIND")]
        bind: Option<String>,
    },
    /// Run Kerna as a local MCP server over stdio for Claude Desktop, Cursor, or local agents.
    Mcp {
        /// User email or ID whose personal brain & permissions apply (defaults to bootstrap admin).
        #[arg(long, env = "KERNA_MCP_USER")]
        user: Option<String>,
    },
    /// Run inside AWS Lambda (provided.al2023) using lambda_http.
    Lambda,
    /// Initialize storage, create org + bootstrap admin, and print the initial API token.
    Init,
    /// Issue a new Bearer API token for a user (by email or ID).
    Token {
        /// User email or ID.
        #[arg(long)]
        user: String,
        /// Token label (e.g. cursor-laptop).
        #[arg(long, default_value = "cli-token")]
        label: String,
    },
    /// Create a user with an isolated personal brain and print their initial API token.
    CreateUser {
        #[arg(long)]
        email: String,
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "member")]
        role: String,
        /// Comma-separated teams (e.g. engineering,sales).
        #[arg(long, default_value = "")]
        teams: String,
    },
    /// Export a personal or shared brain as GDPR-ready JSON to stdout.
    Export {
        /// Scope: "personal" or "shared".
        #[arg(long)]
        scope: String,
        /// User email or ID (for personal scope, or admin user for shared scope).
        #[arg(long)]
        user: String,
    },
    /// Cleanly delete a user's isolated personal brain database (GDPR erasure).
    DeletePersonal {
        #[arg(long)]
        user: String,
    },
    /// Headlessly ingest JSON/JSONL, text docs, images, videos, or a folder directly into storage (no server needed).
    Ingest {
        /// File path, directory path, or `-` to read JSONL from stdin.
        #[arg(long)]
        from: String,
        /// Target user email or ID (defaults to bootstrap admin).
        #[arg(long)]
        user: Option<String>,
        /// Default kind (note|decision|policy|sop|context|preference|meeting).
        #[arg(long, default_value = "note")]
        kind: String,
        /// Default sensitivity (public|team|restricted).
        #[arg(long, default_value = "team")]
        sensitivity: String,
        /// Comma-separated allowed teams.
        #[arg(long, default_value = "")]
        teams: String,
        /// Comma-separated default tags to attach.
        #[arg(long, default_value = "")]
        tags: String,
        /// Default time horizon (ephemeral|tactical|strategic|evergreen).
        #[arg(long)]
        horizon: Option<String>,
        /// Optional RFC3339 valid_from timestamp.
        #[arg(long)]
        valid_from: Option<String>,
        /// Optional RFC3339 valid_until (expiration) timestamp.
        #[arg(long)]
        valid_until: Option<String>,
        /// Submit each ingested memory to the Promotion Gate.
        #[arg(long, default_value_t = false)]
        propose: bool,
        /// If `--propose` is set and user is Admin/Gardener, also approve queued promotions cleanly through the gate.
        #[arg(long, default_value_t = false)]
        approve: bool,
    },
}

fn init_tracing(to_stderr: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if to_stderr {
        fmt().with_env_filter(filter).with_writer(std::io::stderr).init();
    } else {
        fmt().with_env_filter(filter).init();
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Auto-detect AWS Lambda runtime when invoked as `bootstrap` with no subcommand.
    let is_lambda_env = std::env::var("AWS_LAMBDA_RUNTIME_API").is_ok();
    let cmd = match cli.command {
        Some(c) => c,
        None if is_lambda_env => Command::Lambda,
        None => Command::Serve { bind: None },
    };

    // MCP over stdio must NEVER log to stdout (stdout is reserved for JSON-RPC frames).
    init_tracing(matches!(cmd, Command::Mcp { .. } | Command::Export { .. }));

    match cmd {
        Command::Serve { bind } => {
            let cfg = Config::from_env(cli.data_dir, bind);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            if boot.created_fresh
                && let Some(token) = &boot.bootstrap_token
            {
                tracing::info!(
                    org = %boot.org.name,
                    admin = %boot.admin.email,
                    token = %token,
                    "Initialized fresh Kerna workspace — save this bootstrap admin token"
                );
            }
            let router = build_router(service, cfg.allowed_hosts.clone());
            let listener = tokio::net::TcpListener::bind(&cfg.bind_addr).await?;
            tracing::info!(addr = %cfg.bind_addr, "Kerna HTTP + MCP server listening");
            axum::serve(listener, router).await?;
        }
        Command::Mcp { user } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let resolved = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            tracing::info!(user = %resolved.email, "Starting Kerna MCP over stdio");
            run_stdio(service, resolved).await?;
        }
        Command::Lambda => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let _ = service.ensure_bootstrapped(&cfg).await?;
            let router = build_router(service, cfg.allowed_hosts.clone());
            run_lambda(router)
                .await
                .map_err(|e| anyhow::anyhow!("lambda error: {e}"))?;
        }
        Command::Init => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            println!("Organization: {} ({})", boot.org.name, boot.org.id);
            println!("Admin:        {} ({})", boot.admin.email, boot.admin.id);
            if let Some(tok) = boot.bootstrap_token {
                println!("Admin Token:  {tok}");
            } else {
                println!("Workspace already initialized. Use `kerna token --user {}` to issue a new token.", boot.admin.email);
            }
        }
        Command::Token { user, label } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let target = service.resolve_user_by_email_or_id(&user).await?;
            let (info, raw) = service
                .create_token(&boot.admin, Some(&target.id), label)
                .await?;
            println!("User:  {} ({})", target.email, target.id);
            println!("Label: {}", info.label);
            println!("Token: {raw}");
        }
        Command::CreateUser {
            email,
            name,
            role,
            teams,
        } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let parsed_role = Role::parse(&role)
                .ok_or_else(|| anyhow::anyhow!("invalid role `{role}` (admin|gardener|member|intern)"))?;
            let parsed_teams: Vec<String> = teams
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let (user, tok) = service
                .create_user(&boot.admin, email, name, parsed_role, parsed_teams)
                .await?;
            println!("User:  {} ({})", user.email, user.id);
            println!("Role:  {}", user.role.as_str());
            println!("Teams: {}", user.teams.join(", "));
            println!("Token: {tok}");
        }
        Command::Export { scope, user } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let _ = service.ensure_bootstrapped(&cfg).await?;
            let scope = BrainScope::parse(&scope)
                .ok_or_else(|| anyhow::anyhow!("scope must be personal or shared"))?;
            let u = service.resolve_user_by_email_or_id(&user).await?;
            let export = service.gdpr_export(&u, scope).await?;
            println!("{}", serde_json::to_string_pretty(&export)?);
        }
        Command::DeletePersonal { user } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let target = service.resolve_user_by_email_or_id(&user).await?;
            service
                .gdpr_delete_personal(&boot.admin, Some(&target.id))
                .await?;
            println!("Deleted isolated personal brain DB for {} ({})", target.email, target.id);
        }
        Command::Ingest {
            from,
            user,
            kind,
            sensitivity,
            teams,
            tags,
            horizon,
            valid_from,
            valid_until,
            propose,
            approve,
        } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let target_user = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            let parse_opt_ts = |s: Option<String>| -> anyhow::Result<Option<chrono::DateTime<chrono::Utc>>> {
                match s {
                    Some(raw) => Ok(Some(
                        chrono::DateTime::parse_from_rfc3339(&raw)?
                            .with_timezone(&chrono::Utc),
                    )),
                    None => Ok(None),
                }
            };
            let opts = IngestOptions {
                default_kind: MemoryKind::parse(&kind),
                default_sensitivity: Sensitivity::parse(&sensitivity),
                default_teams: teams
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                default_tags: tags
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                default_horizon: horizon.as_deref().and_then(HorizonClass::parse),
                valid_from: parse_opt_ts(valid_from)?,
                valid_until: parse_opt_ts(valid_until)?,
                source_label: "cli:ingest".into(),
                propose,
                approve,
            };

            let report = if from.trim() == "-" {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                ingest_jsonl_str(&service, &target_user, &buf, &opts).await?
            } else {
                ingest_path(&service, &target_user, std::path::Path::new(&from), &opts).await?
            };
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }

    Ok(())
}
