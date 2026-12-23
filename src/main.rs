use std::path::PathBuf;

use clap::{Parser, Subcommand};
use kerna::{
    config::Config,
    http::{build_router, build_router_with_options},
    ingest::{IngestOptions, ingest_jsonl_str, ingest_path},
    lambda::run_lambda,
    mcp::run_stdio,
    models::{
        BrainScope, DumpInput, HorizonClass, MemoryKind, Modality, PromotionStatus, Role,
        SearchOptions, Sensitivity,
    },
    service::{KernaService, ProposePromotionInput},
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
        /// Headless mode: disable the embedded Web UI and expose only /api, /mcp, and /healthz.
        #[arg(long, default_value_t = false)]
        no_ui: bool,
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
    /// Dump raw unstructured text (or stdin `-`) directly into storage; engine auto-enriches, chunks, and links docs.
    Dump {
        /// Raw text to dump, or `-` to read from stdin.
        text: String,
        /// Target user email or ID (defaults to bootstrap admin).
        #[arg(long)]
        user: Option<String>,
        /// Optional origin label (e.g. cli, slack, meeting).
        #[arg(long, default_value = "cli:dump")]
        source: String,
        /// Also submit a Pending Promotion Gate proposal when done.
        #[arg(long, default_value_t = false)]
        propose: bool,
    },
    /// Run SOTA hybrid + time-horizon + multimodal search directly against local/Turso storage (no server needed).
    Search {
        /// Search query.
        query: String,
        /// Caller user email or ID (enforces personal isolation + shared ACLs; defaults to bootstrap admin).
        #[arg(long)]
        user: Option<String>,
        /// Scope: personal, shared, or all (default: all).
        #[arg(long, default_value = "all")]
        scope: String,
        /// Comma-separated modalities filter (text,image,video,audio,document).
        #[arg(long)]
        modality: Option<String>,
        /// Point-in-time RFC3339 timestamp (`as_of`) for time-travel queries.
        #[arg(long)]
        as_of: Option<String>,
        /// Include expired/future memories.
        #[arg(long, default_value_t = false)]
        include_expired: bool,
        /// Include superseded historical versions.
        #[arg(long, default_value_t = false)]
        include_superseded: bool,
        /// Max results.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Inspect a single memory with full provenance chain and auto-connected document links.
    Get {
        /// Memory ID (mem_... or shm_...).
        id: String,
        /// Caller user email or ID (defaults to bootstrap admin).
        #[arg(long)]
        user: Option<String>,
        /// Optional scope hint (personal|shared).
        #[arg(long)]
        scope: Option<String>,
    },
    /// Submit a personal memory to the Promotion Gate for moving into the Shared Company Brain.
    Promote {
        /// Personal memory ID to promote.
        id: String,
        /// Proposer user email or ID (defaults to bootstrap admin).
        #[arg(long)]
        user: Option<String>,
        /// Sensitivity override (public|team|restricted).
        #[arg(long)]
        sensitivity: Option<String>,
        /// Comma-separated allowed teams override.
        #[arg(long)]
        teams: Option<String>,
        /// Shared memory ID that this promotion supersedes.
        #[arg(long)]
        supersedes: Option<String>,
        /// Change reason.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Inspect, approve, or reject Promotion Gate requests from the CLI.
    Review {
        /// Reviewer user email or ID (must be admin or gardener; defaults to bootstrap admin).
        #[arg(long)]
        user: Option<String>,
        /// Approve a pending promotion ID.
        #[arg(long)]
        approve: Option<String>,
        /// Reject a pending promotion ID.
        #[arg(long)]
        reject: Option<String>,
        /// Optional review note.
        #[arg(long)]
        note: Option<String>,
    },
    /// Print brain counts, identity, and pending promotions directly from storage.
    Status {
        /// User email or ID (defaults to bootstrap admin).
        #[arg(long)]
        user: Option<String>,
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
        None => Command::Serve {
            bind: None,
            no_ui: false,
        },
    };

    // Keep stdout clean JSON/JSON-RPC for stdio MCP and headless CLI commands.
    init_tracing(!matches!(cmd, Command::Serve { .. } | Command::Lambda));

    match cmd {
        Command::Serve { bind, no_ui } => {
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
            let router = build_router_with_options(service, cfg.allowed_hosts.clone(), !no_ui);
            let listener = tokio::net::TcpListener::bind(&cfg.bind_addr).await?;
            tracing::info!(addr = %cfg.bind_addr, ui = !no_ui, "Kerna HTTP + MCP server listening");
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
        Command::Dump {
            text,
            user,
            source,
            propose,
        } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let actor = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            let raw_text = if text.trim() == "-" {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                text
            };
            let res = service
                .dump_knowledge(
                    &actor,
                    DumpInput {
                        raw_text,
                        blocks: vec![],
                        source: Some(source),
                        auto_propose_shared: propose,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        Command::Search {
            query,
            user,
            scope,
            modality,
            as_of,
            include_expired,
            include_superseded,
            limit,
        } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let actor = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            let parsed_scope = match scope.trim().to_ascii_lowercase().as_str() {
                "personal" => Some(BrainScope::Personal),
                "shared" => Some(BrainScope::Shared),
                _ => None,
            };
            let modalities: Vec<Modality> = modality
                .as_deref()
                .unwrap_or("")
                .split(',')
                .filter_map(Modality::parse)
                .collect();
            let as_of_dt = match as_of {
                Some(raw) => Some(
                    chrono::DateTime::parse_from_rfc3339(&raw)?.with_timezone(&chrono::Utc),
                ),
                None => None,
            };
            let results = service
                .search_memories_advanced(
                    &actor,
                    SearchOptions {
                        query,
                        scope: parsed_scope,
                        modalities,
                        as_of: as_of_dt,
                        include_expired,
                        include_superseded,
                        limit,
                        ..Default::default()
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&results)?);
        }
        Command::Get { id, user, scope } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let actor = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            let hint = scope.as_deref().and_then(BrainScope::parse);
            let (memory, history) = service.get_memory(&actor, hint, &id).await?;
            let links = service
                .get_memory_links(&actor, memory.scope, &memory.id)
                .await
                .unwrap_or_default();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "memory": memory,
                    "history": history,
                    "links": links,
                }))?
            );
        }
        Command::Promote {
            id,
            user,
            sensitivity,
            teams,
            supersedes,
            reason,
        } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let actor = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            let promo = service
                .propose_promotion(
                    &actor,
                    ProposePromotionInput {
                        personal_memory_id: id,
                        sensitivity: sensitivity.as_deref().map(Sensitivity::parse),
                        allowed_teams: teams.map(|t| {
                            t.split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect()
                        }),
                        allowed_roles: None,
                        supersedes_shared_id: supersedes,
                        change_reason: reason,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&promo)?);
        }
        Command::Review {
            user,
            approve,
            reject,
            note,
        } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let reviewer = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            if let Some(pid) = approve {
                let (promo, shared) = service
                    .review_promotion(&reviewer, &pid, true, note)
                    .await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "promotion": promo,
                        "shared_memory": shared,
                    }))?
                );
            } else if let Some(pid) = reject {
                let (promo, _) = service
                    .review_promotion(&reviewer, &pid, false, note)
                    .await?;
                println!("{}", serde_json::to_string_pretty(&promo)?);
            } else {
                let pending = service
                    .list_promotions(&reviewer, Some(PromotionStatus::Pending))
                    .await?;
                println!("{}", serde_json::to_string_pretty(&pending)?);
            }
        }
        Command::Status { user } => {
            let cfg = Config::from_env(cli.data_dir, None);
            let service = KernaService::new(&cfg).await?;
            let boot = service.ensure_bootstrapped(&cfg).await?;
            let actor = match user {
                Some(ident) => service.resolve_user_by_email_or_id(&ident).await?,
                None => boot.admin,
            };
            let st = service.brain_status(&actor).await?;
            println!("{}", serde_json::to_string_pretty(&st)?);
        }
    }

    Ok(())
}
