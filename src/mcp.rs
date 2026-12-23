use std::sync::Arc;

use chrono::{DateTime, Utc};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::{
        io::stdio,
        streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService,
            session::never::NeverSessionManager,
        },
    },
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::{
    models::{
        BrainScope, CreateMemoryInput, DumpInput, HorizonClass, MediaBlockInput, MemoryKind,
        Modality, PromotionStatus, Role, SearchOptions, Sensitivity, TimeHorizonInput, User,
    },
    service::{KernaService, ProposePromotionInput},
};

#[derive(Clone)]
pub struct KernaMcpServer {
    service: KernaService,
    /// Set when running over local `stdio` for a single fixed user; `None` over Streamable HTTP (resolved per-request from Bearer auth extension).
    fixed_user: Option<User>,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DumpKnowledgeArgs {
    /// Raw unstructured text, transcript, email, Slack paste, or notes. No title, tags, or metadata required.
    #[serde(default)]
    pub raw_text: String,
    /// Optional raw multimodal blocks (images, videos, audio, documents).
    #[serde(default)]
    pub blocks: Vec<MediaBlockInput>,
    /// Optional origin label (e.g. "agent:claude", "slack:#ops").
    #[serde(default)]
    pub source: Option<String>,
    /// If true, also submit a Pending Promotion Gate proposal when done (pre-wired to supersede matching shared docs; never bypasses review).
    #[serde(default)]
    pub auto_propose_shared: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RememberPersonalArgs {
    /// Short descriptive title for the memory.
    pub title: String,
    /// Optional plain-text / markdown content (auto-wrapped into a unified `text` block).
    #[serde(default)]
    pub content: String,
    /// Optional unified multimodal blocks (text, image, video, audio, document) with captions/transcripts, inline base64 bytes, or external URIs.
    #[serde(default)]
    pub blocks: Vec<MediaBlockInput>,
    /// Optional time horizon (horizon: ephemeral|tactical|strategic|evergreen, valid_from, valid_until, review_by).
    #[serde(default)]
    pub time_horizon: Option<TimeHorizonInput>,
    /// Category: note, decision, policy, sop, context, preference, or meeting.
    #[serde(default)]
    pub kind: MemoryKind,
    /// Lowercase tags for organization and promotion-rule matching.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Visibility if later promoted: public, team (default), or restricted.
    #[serde(default)]
    pub sensitivity: Sensitivity,
    /// Teams permitted to read if later promoted (defaults to your teams for `team` sensitivity).
    #[serde(default)]
    pub allowed_teams: Vec<String>,
    /// Explicit role allowlist if later promoted.
    #[serde(default)]
    pub allowed_roles: Vec<Role>,
    /// Origin label (e.g. "agent:claude", "meeting:q4-plan", "slack:#ops").
    #[serde(default)]
    pub source: Option<String>,
    /// Optional ID of an older personal memory this replaces.
    #[serde(default)]
    pub supersedes_id: Option<String>,
    /// Why this memory was created or replaced an older one.
    #[serde(default)]
    pub change_reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchMemoryArgs {
    /// Search query (keywords or natural language when BYOK embeddings are enabled).
    pub query: String,
    /// Scope to search: "personal", "shared", or omit to search both.
    #[serde(default)]
    pub scope: Option<BrainScope>,
    /// Filter by memory kind.
    #[serde(default)]
    pub kind: Option<MemoryKind>,
    /// Optional modality filter (e.g. ["image", "video", "text", "audio", "document"]).
    #[serde(default)]
    pub modalities: Vec<Modality>,
    /// Optional time-horizon filter (e.g. ["evergreen", "strategic", "tactical", "ephemeral"]).
    #[serde(default)]
    pub horizons: Vec<HorizonClass>,
    /// Point-in-time RFC3339 timestamp to evaluate what was valid `as_of` that moment (defaults to now).
    #[serde(default)]
    pub as_of: Option<DateTime<Utc>>,
    /// Include expired or future-dated memories (default false).
    #[serde(default)]
    pub include_expired: bool,
    /// Include superseded historical versions (default false).
    #[serde(default)]
    pub include_superseded: bool,
    /// Max results to return (default 10, max 50).
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetMemoryArgs {
    /// Memory ID (e.g. mem_... or shm_...).
    pub id: String,
    /// Optional scope hint ("personal" or "shared").
    #[serde(default)]
    pub scope: Option<BrainScope>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListMemoriesArgs {
    /// Brain scope to list: "personal" or "shared".
    pub scope: BrainScope,
    /// Optional kind filter.
    #[serde(default)]
    pub kind: Option<MemoryKind>,
    /// Optional tag filter.
    #[serde(default)]
    pub tag: Option<String>,
    /// Include superseded entries (default false).
    #[serde(default)]
    pub include_superseded: bool,
    /// Max results (default 20).
    #[serde(default = "default_list_limit")]
    pub limit: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProposePromotionArgs {
    /// ID of the memory in your personal brain to promote to the shared company brain.
    pub personal_memory_id: String,
    /// Optional override of sensitivity in the shared brain (public, team, restricted).
    #[serde(default)]
    pub sensitivity: Option<Sensitivity>,
    /// Optional override of allowed teams in the shared brain.
    #[serde(default)]
    pub allowed_teams: Option<Vec<String>>,
    /// Optional override of allowed roles in the shared brain.
    #[serde(default)]
    pub allowed_roles: Option<Vec<Role>>,
    /// Optional shared memory ID that this promotion replaces.
    #[serde(default)]
    pub supersedes_shared_id: Option<String>,
    /// Explanation of why this knowledge should enter the shared brain or replace a prior decision.
    #[serde(default)]
    pub change_reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReviewPromotionArgs {
    /// Action: "list", "approve", or "reject".
    pub action: String,
    /// Promotion request ID (required for "approve" or "reject").
    #[serde(default)]
    pub promotion_id: Option<String>,
    /// Optional reviewer note explaining approval or rejection.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SupersedeMemoryArgs {
    /// Existing personal memory ID to supersede with updated truth.
    pub old_memory_id: String,
    /// Updated title.
    pub title: String,
    /// Updated content.
    pub content: String,
    /// Explanation of why the knowledge changed (stored in provenance).
    pub change_reason: String,
    /// Optional updated tags (inherits old tags if omitted).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

fn default_limit() -> usize {
    10
}

fn default_list_limit() -> usize {
    20
}

fn json_text(val: serde_json::Value) -> Result<CallToolResult, McpError> {
    let pretty = serde_json::to_string_pretty(&val)
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(pretty)]))
}

impl KernaMcpServer {
    pub fn new(service: KernaService, fixed_user: Option<User>) -> Self {
        Self {
            service,
            fixed_user,
            tool_router: Self::tool_router(),
        }
    }

    fn resolve_user(&self, ctx: &RequestContext<RoleServer>) -> Result<User, McpError> {
        if let Some(parts) = ctx.extensions.get::<http::request::Parts>()
            && let Some(user) = parts.extensions.get::<User>()
        {
            return Ok(user.clone());
        }
        if let Some(user) = &self.fixed_user {
            return Ok(user.clone());
        }
        Err(McpError::invalid_request(
            "unauthenticated MCP request: provide Authorization: Bearer <kerna_token>",
            None,
        ))
    }
}

#[tool_router]
impl KernaMcpServer {
    #[tool(
        description = "Dump raw unstructured text, notes, transcripts, or media blocks with ZERO required metadata. Kerna automatically extracts title, kind, tags, sensitivity, and time horizon (expiry dates), chunks & indexes it, connects related documents, auto-supersedes updated personal notes, and flags shared updates for the Promotion Gate."
    )]
    async fn dump_knowledge(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<DumpKnowledgeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let result = self
            .service
            .dump_knowledge(
                &user,
                DumpInput {
                    raw_text: args.raw_text,
                    blocks: args.blocks,
                    source: args.source.or_else(|| Some("agent:mcp-dump".into())),
                    auto_propose_shared: args.auto_propose_shared,
                },
            )
            .await?;
        json_text(json!(result))
    }

    #[tool(
        description = "Save a new memory into the caller's private Personal Brain. Everything starts private; nothing enters the shared company brain until explicitly promoted through the promotion gate."
    )]
    async fn remember_personal(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<RememberPersonalArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let mem = self
            .service
            .remember_personal(
                &user,
                CreateMemoryInput {
                    title: args.title,
                    content: args.content,
                    blocks: args.blocks,
                    time_horizon: args.time_horizon,
                    kind: args.kind,
                    tags: args.tags,
                    sensitivity: args.sensitivity,
                    allowed_teams: args.allowed_teams,
                    allowed_roles: args.allowed_roles,
                    source: args.source.or_else(|| Some("agent:mcp".into())),
                    supersedes_id: args.supersedes_id,
                    change_reason: args.change_reason,
                },
            )
            .await?;
        json_text(json!({ "memory": mem }))
    }

    #[tool(
        description = "Search the caller's private Personal Brain, the Shared Company Brain, or both. Source permissions are strictly enforced on shared memories so unauthorized team/restricted data is never exposed."
    )]
    async fn search_memory(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<SearchMemoryArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let results = self
            .service
            .search_memories_advanced(
                &user,
                SearchOptions {
                    query: args.query,
                    scope: args.scope,
                    kind: args.kind,
                    modalities: args.modalities,
                    horizons: args.horizons,
                    include_superseded: args.include_superseded,
                    include_expired: args.include_expired,
                    as_of: args.as_of,
                    limit: args.limit.min(50),
                },
            )
            .await?;
        json_text(json!({
            "count": results.len(),
            "results": results,
        }))
    }

    #[tool(
        description = "Inspect a specific memory by ID along with its full provenance and supersession history chain (who wrote it, when, from where, and why it changed)."
    )]
    async fn get_memory(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<GetMemoryArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let (memory, history) = self.service.get_memory(&user, args.scope, &args.id).await?;
        let links = self
            .service
            .get_memory_links(&user, memory.scope, &memory.id)
            .await
            .unwrap_or_default();
        json_text(json!({
            "memory": memory,
            "history": history,
            "links": links,
        }))
    }

    #[tool(
        description = "List memories in either the caller's personal brain or the permission-filtered shared company brain."
    )]
    async fn list_memories(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<ListMemoriesArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let memories = self
            .service
            .list_memories(
                &user,
                args.scope,
                args.include_superseded,
                args.kind,
                args.tag.as_deref(),
                args.limit.min(100),
            )
            .await?;
        json_text(json!({
            "scope": args.scope,
            "count": memories.len(),
            "memories": memories,
        }))
    }

    #[tool(
        description = "Submit a personal memory to the Promotion Gate to move it into the Shared Company Brain, preserving its source permissions and provenance. Evaluates organization rules (block, require human review, or explicit auto-approve)."
    )]
    async fn propose_promotion(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<ProposePromotionArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let promo = self
            .service
            .propose_promotion(
                &user,
                ProposePromotionInput {
                    personal_memory_id: args.personal_memory_id,
                    sensitivity: args.sensitivity,
                    allowed_teams: args.allowed_teams,
                    allowed_roles: args.allowed_roles,
                    supersedes_shared_id: args.supersedes_shared_id,
                    change_reason: args.change_reason,
                },
            )
            .await?;
        json_text(json!({ "promotion": promo }))
    }

    #[tool(
        description = "Inspect or act on the Promotion Gate queue. Use action='list' to view pending promotions, or action='approve'/'reject' with promotion_id (requires admin or gardener role)."
    )]
    async fn review_promotion(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<ReviewPromotionArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        match args.action.trim().to_ascii_lowercase().as_str() {
            "list" => {
                let pending = self
                    .service
                    .list_promotions(&user, Some(PromotionStatus::Pending))
                    .await?;
                json_text(json!({
                    "pending_count": pending.len(),
                    "promotions": pending,
                }))
            }
            "approve" => {
                let id = args.promotion_id.ok_or_else(|| {
                    McpError::invalid_params("promotion_id is required for approve", None)
                })?;
                let (promo, shared) = self
                    .service
                    .review_promotion(&user, &id, true, args.note)
                    .await?;
                json_text(json!({
                    "promotion": promo,
                    "shared_memory": shared,
                }))
            }
            "reject" => {
                let id = args.promotion_id.ok_or_else(|| {
                    McpError::invalid_params("promotion_id is required for reject", None)
                })?;
                let (promo, _) = self
                    .service
                    .review_promotion(&user, &id, false, args.note)
                    .await?;
                json_text(json!({ "promotion": promo }))
            }
            other => Err(McpError::invalid_params(
                format!("unknown action `{other}`; expected list, approve, or reject"),
                None,
            )),
        }
    }

    #[tool(
        description = "Replace an existing personal memory with an updated version while preserving the supersession provenance chain and recording why it changed."
    )]
    async fn supersede_memory(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(args): Parameters<SupersedeMemoryArgs>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let (old, _) = self
            .service
            .get_memory(&user, Some(BrainScope::Personal), &args.old_memory_id)
            .await?;
        let new_mem = self
            .service
            .remember_personal(
                &user,
                CreateMemoryInput {
                    title: args.title,
                    content: args.content,
                    blocks: vec![],
                    time_horizon: Some(TimeHorizonInput {
                        horizon: Some(old.time_horizon.horizon),
                        valid_from: old.time_horizon.valid_from,
                        valid_until: old.time_horizon.valid_until,
                        review_by: old.time_horizon.review_by,
                    }),
                    kind: old.kind,
                    tags: args.tags.unwrap_or(old.tags),
                    sensitivity: old.permissions.sensitivity,
                    allowed_teams: old.permissions.allowed_teams,
                    allowed_roles: old.permissions.allowed_roles,
                    source: Some("agent:mcp".into()),
                    supersedes_id: Some(old.id),
                    change_reason: Some(args.change_reason),
                },
            )
            .await?;
        json_text(json!({ "memory": new_mem }))
    }

    #[tool(
        description = "Check current user identity, teams, role, personal & shared memory counts, and pending promotions."
    )]
    async fn brain_status(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let user = self.resolve_user(&ctx)?;
        let status = self.service.brain_status(&user).await?;
        json_text(json!(status))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for KernaMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kerna", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Kerna gives each employee a private Personal Brain and connects company AI agents to one permission-enforced Shared Company Brain via an explicit Promotion Gate. Save new knowledge with `remember_personal`, query with `search_memory`, inspect provenance with `get_memory`, and promote approved knowledge via `propose_promotion`.",
            )
    }
}

/// Run Kerna as a local MCP server over `stdio` for a specific user.
pub async fn run_stdio(service: KernaService, user: User) -> anyhow::Result<()> {
    let server = KernaMcpServer::new(service, Some(user));
    let running = server.serve(stdio()).await?;
    running.waiting().await?;
    Ok(())
}

/// Build a stateless Streamable HTTP MCP service suitable for self-hosted HTTP, Fly.io, and AWS Lambda scale-to-zero.
pub fn build_streamable_http_service(
    service: KernaService,
    allowed_hosts: Vec<String>,
) -> StreamableHttpService<KernaMcpServer, NeverSessionManager> {
    let mut cfg = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None);
    if allowed_hosts.is_empty() {
        cfg = cfg.disable_allowed_hosts();
    } else {
        cfg = cfg.with_allowed_hosts(allowed_hosts);
    }

    StreamableHttpService::new(
        move || Ok(KernaMcpServer::new(service.clone(), None)),
        Arc::new(NeverSessionManager::default()),
        cfg,
    )
}
