use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Full organization administration: users, teams, rules, promotions, shared brain.
    Admin,
    /// "Brain gardener": can review/approve/reject promotions and curate shared knowledge.
    Gardener,
    /// Standard employee: owns personal brain, reads permitted shared memories, proposes promotions.
    Member,
    /// Restricted employee (e.g. intern/contractor): stricter default read access.
    Intern,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Gardener => "gardener",
            Role::Member => "member",
            Role::Intern => "intern",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "admin" => Some(Role::Admin),
            "gardener" => Some(Role::Gardener),
            "member" => Some(Role::Member),
            "intern" => Some(Role::Intern),
            _ => None,
        }
    }

    pub fn can_review_promotions(self) -> bool {
        matches!(self, Role::Admin | Role::Gardener)
    }

    pub fn is_admin(self) -> bool {
        matches!(self, Role::Admin)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub org_id: String,
    pub email: String,
    pub name: String,
    pub role: Role,
    pub teams: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiTokenInfo {
    pub id: String,
    pub user_id: String,
    pub label: String,
    pub prefix: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BrainScope {
    Personal,
    Shared,
}

impl BrainScope {
    pub fn as_str(self) -> &'static str {
        match self {
            BrainScope::Personal => "personal",
            BrainScope::Shared => "shared",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "personal" => Some(BrainScope::Personal),
            "shared" => Some(BrainScope::Shared),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    #[default]
    Note,
    Decision,
    Policy,
    Sop,
    Context,
    Preference,
    Meeting,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryKind::Note => "note",
            MemoryKind::Decision => "decision",
            MemoryKind::Policy => "policy",
            MemoryKind::Sop => "sop",
            MemoryKind::Context => "context",
            MemoryKind::Preference => "preference",
            MemoryKind::Meeting => "meeting",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "decision" => MemoryKind::Decision,
            "policy" => MemoryKind::Policy,
            "sop" => MemoryKind::Sop,
            "context" => MemoryKind::Context,
            "preference" => MemoryKind::Preference,
            "meeting" => MemoryKind::Meeting,
            _ => MemoryKind::Note,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    /// Visible to everyone in the organization once in the shared brain (unless role/team further restricts).
    Public,
    /// Visible only to members of `allowed_teams` (and admins). Default for safety.
    #[default]
    Team,
    /// Sensitive material (e.g. HR, salary, board). Blocked from auto-promotion; requires explicit `allowed_teams`/`allowed_roles` and never visible to interns.
    Restricted,
}

impl Sensitivity {
    pub fn as_str(self) -> &'static str {
        match self {
            Sensitivity::Public => "public",
            Sensitivity::Team => "team",
            Sensitivity::Restricted => "restricted",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "public" => Sensitivity::Public,
            "restricted" => Sensitivity::Restricted,
            _ => Sensitivity::Team,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    #[default]
    Active,
    Superseded,
    Archived,
}

impl MemoryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryStatus::Active => "active",
            MemoryStatus::Superseded => "superseded",
            MemoryStatus::Archived => "archived",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "superseded" => MemoryStatus::Superseded,
            "archived" => MemoryStatus::Archived,
            _ => MemoryStatus::Active,
        }
    }
}

/// Unified content modality stored in the same `MediaBlock` envelope across text, images, video, audio, and documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    #[default]
    Text,
    Image,
    Video,
    Audio,
    Document,
}

impl Modality {
    pub fn as_str(self) -> &'static str {
        match self {
            Modality::Text => "text",
            Modality::Image => "image",
            Modality::Video => "video",
            Modality::Audio => "audio",
            Modality::Document => "document",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Modality::Text),
            "image" => Some(Modality::Image),
            "video" => Some(Modality::Video),
            "audio" => Some(Modality::Audio),
            "document" | "doc" | "file" => Some(Modality::Document),
            _ => None,
        }
    }

    pub fn from_mime(mime: &str) -> Self {
        let m = mime.trim().to_ascii_lowercase();
        if m.starts_with("image/") {
            Modality::Image
        } else if m.starts_with("video/") {
            Modality::Video
        } else if m.starts_with("audio/") {
            Modality::Audio
        } else if m.starts_with("text/") || m == "application/json" {
            Modality::Text
        } else {
            Modality::Document
        }
    }
}

/// Unified multimodal content block. Every modality (text, image, video, audio, document)
/// shares the exact same schema and participates in chunked hybrid retrieval.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MediaBlock {
    pub id: String,
    pub modality: Modality,
    #[serde(default = "default_mime")]
    pub mime_type: String,
    /// For `text` blocks: body text. For `image`/`video`/`audio`/`document`: extracted transcript, OCR, or searchable description.
    #[serde(default)]
    pub text: Option<String>,
    /// Short human or model-generated caption / alt text.
    #[serde(default)]
    pub caption: Option<String>,
    /// Original filename if uploaded.
    #[serde(default)]
    pub filename: Option<String>,
    /// Content-addressed SHA-256 hash when binary bytes are stored in the isolated tenant DB (`memory_blobs`).
    #[serde(default)]
    pub blob_sha256: Option<String>,
    /// Optional external URI (e.g. s3://, https://) for very large video/media assets.
    #[serde(default)]
    pub uri: Option<String>,
    /// Byte length of the media payload (when known).
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Optional media dimensions (images / video).
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    /// Optional duration in milliseconds (video / audio).
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Optional timestamp offset in milliseconds (e.g. video keyframe or transcript chapter).
    #[serde(default)]
    pub timestamp_ms: Option<u64>,
}

fn default_mime() -> String {
    "text/markdown".to_string()
}

/// Input envelope for attaching any modality (text, image, video, audio, document) when creating a memory.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MediaBlockInput {
    #[serde(default)]
    pub modality: Modality,
    #[serde(default = "default_mime")]
    pub mime_type: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    /// Optional base64-encoded binary payload (stored content-addressed in the isolated tenant DB).
    #[serde(default)]
    pub data_base64: Option<String>,
    /// Optional external URI for large assets (e.g. s3://bucket/video.mp4).
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub timestamp_ms: Option<u64>,
}

/// Expected lifespan of a piece of knowledge, governing temporal decay and freshness scoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum HorizonClass {
    /// Short-lived context (standups, drafts, daily ops): fast decay (~14d half-life).
    Ephemeral,
    /// Medium-lived context (quarterly goals, active projects, pricing campaigns): ~90d half-life.
    #[default]
    Tactical,
    /// Long-lived knowledge (architecture decisions, annual plans): ~365d half-life.
    Strategic,
    /// Timeless institutional truth (SOPs, core policies, legal rules): zero decay.
    Evergreen,
}

impl HorizonClass {
    pub fn as_str(self) -> &'static str {
        match self {
            HorizonClass::Ephemeral => "ephemeral",
            HorizonClass::Tactical => "tactical",
            HorizonClass::Strategic => "strategic",
            HorizonClass::Evergreen => "evergreen",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ephemeral" => Some(HorizonClass::Ephemeral),
            "tactical" => Some(HorizonClass::Tactical),
            "strategic" => Some(HorizonClass::Strategic),
            "evergreen" => Some(HorizonClass::Evergreen),
            _ => None,
        }
    }

    /// Default horizon inferred from memory kind when not explicitly specified.
    pub fn default_for_kind(kind: MemoryKind) -> Self {
        match kind {
            MemoryKind::Sop | MemoryKind::Policy | MemoryKind::Preference => HorizonClass::Evergreen,
            MemoryKind::Decision => HorizonClass::Strategic,
            MemoryKind::Context | MemoryKind::Note => HorizonClass::Tactical,
            MemoryKind::Meeting => HorizonClass::Ephemeral,
        }
    }

    /// Half-life in days (`None` = evergreen, never decays).
    pub fn half_life_days(self) -> Option<f64> {
        match self {
            HorizonClass::Ephemeral => Some(14.0),
            HorizonClass::Tactical => Some(90.0),
            HorizonClass::Strategic => Some(365.0),
            HorizonClass::Evergreen => None,
        }
    }
}

/// Bi-temporal validity & lifespan metadata attached to every memory.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TimeHorizon {
    #[serde(default)]
    pub horizon: HorizonClass,
    /// When this knowledge becomes true in the real world (optional; if omitted, true from `observed_at`).
    #[serde(default)]
    pub valid_from: Option<DateTime<Utc>>,
    /// When this knowledge expires in the real world (optional; `None` = open-ended).
    #[serde(default)]
    pub valid_until: Option<DateTime<Utc>>,
    /// When this knowledge was recorded/observed.
    #[serde(default = "Utc::now")]
    pub observed_at: DateTime<Utc>,
    /// Optional staleness review deadline for brain gardeners.
    #[serde(default)]
    pub review_by: Option<DateTime<Utc>>,
}

impl Default for TimeHorizon {
    fn default() -> Self {
        Self {
            horizon: HorizonClass::Tactical,
            valid_from: None,
            valid_until: None,
            observed_at: Utc::now(),
            review_by: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemporalStatus {
    Active,
    NeedsReview,
    Expired,
    Future,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TimeHorizonInput {
    pub horizon: Option<HorizonClass>,
    pub valid_from: Option<DateTime<Utc>>,
    pub valid_until: Option<DateTime<Utc>>,
    pub review_by: Option<DateTime<Utc>>,
}

/// Source permissions preserved at write time and carried across the promotion gate.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
pub struct SourcePermissions {
    pub sensitivity: Sensitivity,
    /// Teams permitted to read this memory in the shared brain (empty = all teams for `Public`, owner-only for `Team`/`Restricted`).
    #[serde(default)]
    pub allowed_teams: Vec<String>,
    /// Roles permitted to read this memory (empty = any non-excluded role; `Restricted` always excludes `Intern`).
    #[serde(default)]
    pub allowed_roles: Vec<Role>,
    /// Specific user IDs explicitly permitted (always includes original author).
    #[serde(default)]
    pub allowed_users: Vec<String>,
    /// Where the source material originated (e.g. "manual", "agent:claude", "slack:#ops", "notion:handbook").
    #[serde(default = "default_origin")]
    pub origin_source: String,
}

fn default_origin() -> String {
    "manual".to_string()
}

/// Full provenance tracking so agents and humans always know who wrote it, when, from where, and what it replaced.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Provenance {
    pub created_by_id: String,
    pub created_by_name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub source: String,
    pub promoted_from_memory_id: Option<String>,
    pub promoted_by_id: Option<String>,
    pub promoted_by_name: Option<String>,
    pub promoted_at: Option<DateTime<Utc>>,
    pub supersedes_id: Option<String>,
    pub superseded_by_id: Option<String>,
    pub change_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Memory {
    pub id: String,
    pub scope: BrainScope,
    pub title: String,
    pub content: String,
    /// Unified multimodal blocks (text, image, video, audio, document).
    #[serde(default)]
    pub blocks: Vec<MediaBlock>,
    /// Distinct modalities present in this memory.
    #[serde(default)]
    pub modalities: Vec<Modality>,
    /// Bi-temporal validity window & lifespan class.
    #[serde(default)]
    pub time_horizon: TimeHorizon,
    pub kind: MemoryKind,
    pub tags: Vec<String>,
    pub status: MemoryStatus,
    pub permissions: SourcePermissions,
    pub provenance: Provenance,
    pub has_embedding: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreateMemoryInput {
    pub title: String,
    #[serde(default)]
    pub content: String,
    /// Optional multimodal blocks (text, image, video, audio, document). If omitted, `content` is stored as a `text` block.
    #[serde(default)]
    pub blocks: Vec<MediaBlockInput>,
    /// Optional time-horizon metadata (lifespan class, valid_from, valid_until, review_by).
    #[serde(default)]
    pub time_horizon: Option<TimeHorizonInput>,
    #[serde(default)]
    pub kind: MemoryKind,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub sensitivity: Sensitivity,
    #[serde(default)]
    pub allowed_teams: Vec<String>,
    #[serde(default)]
    pub allowed_roles: Vec<Role>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub supersedes_id: Option<String>,
    #[serde(default)]
    pub change_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ScoreBreakdown {
    pub lexical: f64,
    pub semantic: f64,
    pub temporal: f64,
    pub rerank: Option<f64>,
    pub temporal_status: TemporalStatus,
    pub matched_block_id: Option<String>,
    pub matched_snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchResultItem {
    pub memory: Memory,
    pub score: f64,
    pub match_type: String,
    pub breakdown: ScoreBreakdown,
    /// 1-hop automatically connected neighboring memories (strictly ACL-filtered).
    #[serde(default)]
    pub linked_memories: Vec<LinkedNeighbor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkRelation {
    RelatesTo,
    Elaborates,
    Supersedes,
    Contradicts,
    DuplicateOf,
}

impl LinkRelation {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkRelation::RelatesTo => "relates_to",
            LinkRelation::Elaborates => "elaborates",
            LinkRelation::Supersedes => "supersedes",
            LinkRelation::Contradicts => "contradicts",
            LinkRelation::DuplicateOf => "duplicate_of",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "elaborates" => LinkRelation::Elaborates,
            "supersedes" => LinkRelation::Supersedes,
            "contradicts" => LinkRelation::Contradicts,
            "duplicate_of" => LinkRelation::DuplicateOf,
            _ => LinkRelation::RelatesTo,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MemoryLink {
    pub id: String,
    pub source_memory_id: String,
    pub target_memory_id: String,
    pub target_scope: BrainScope,
    pub target_title: String,
    pub relation: LinkRelation,
    pub confidence: f64,
    pub reason: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LinkedNeighbor {
    pub memory_id: String,
    pub scope: BrainScope,
    pub title: String,
    pub relation: LinkRelation,
    pub confidence: f64,
    pub reason: String,
}

/// Zero-metadata raw dump input: agent or human dumps raw text/media and the engine handles
/// chunking, classification, time-horizon parsing, deduplication, and document linking automatically.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DumpInput {
    /// Raw unstructured text, transcript, note, or excerpt (optional if `blocks` provided).
    #[serde(default)]
    pub raw_text: String,
    /// Optional raw multimodal blocks (images, video, audio, documents).
    #[serde(default)]
    pub blocks: Vec<MediaBlockInput>,
    /// Optional origin label (e.g. "agent:claude", "slack:#ops", "meeting").
    #[serde(default)]
    pub source: Option<String>,
    /// If true and the engine detects an update to an existing Shared Brain memory (or broad team SOP),
    /// automatically submits a Pending proposal to the Promotion Gate (never bypasses human review).
    #[serde(default)]
    pub auto_propose_shared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DumpResult {
    pub memory: Memory,
    pub links_created: Vec<MemoryLink>,
    pub auto_superseded_personal_id: Option<String>,
    pub suggested_shared_supersede_id: Option<String>,
    pub proposed_promotion: Option<PromotionRequest>,
    pub enrichment_mode: String,
}

#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub query: String,
    pub scope: Option<BrainScope>,
    pub kind: Option<MemoryKind>,
    pub modalities: Vec<Modality>,
    pub horizons: Vec<HorizonClass>,
    pub include_superseded: bool,
    pub include_expired: bool,
    /// Point-in-time evaluation timestamp (defaults to `Utc::now()`). Enables time-travel queries.
    pub as_of: Option<DateTime<Utc>>,
    pub limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromotionStatus {
    Pending,
    Approved,
    AutoApproved,
    Rejected,
    Blocked,
}

impl PromotionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PromotionStatus::Pending => "pending",
            PromotionStatus::Approved => "approved",
            PromotionStatus::AutoApproved => "auto_approved",
            PromotionStatus::Rejected => "rejected",
            PromotionStatus::Blocked => "blocked",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "approved" => PromotionStatus::Approved,
            "auto_approved" => PromotionStatus::AutoApproved,
            "rejected" => PromotionStatus::Rejected,
            "blocked" => PromotionStatus::Blocked,
            _ => PromotionStatus::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PromotionRequest {
    pub id: String,
    pub org_id: String,
    pub proposer_user_id: String,
    pub proposer_name: String,
    pub personal_memory_id: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub blocks: Vec<MediaBlock>,
    #[serde(default)]
    pub time_horizon: TimeHorizon,
    pub kind: MemoryKind,
    pub tags: Vec<String>,
    pub permissions: SourcePermissions,
    pub supersedes_shared_id: Option<String>,
    pub change_reason: Option<String>,
    pub status: PromotionStatus,
    pub matched_rule_id: Option<String>,
    pub reviewer_user_id: Option<String>,
    pub reviewer_name: Option<String>,
    pub review_note: Option<String>,
    pub promoted_shared_memory_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub reviewed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    AutoApprove,
    RequireReview,
    Block,
}

impl RuleAction {
    pub fn as_str(self) -> &'static str {
        match self {
            RuleAction::AutoApprove => "auto_approve",
            RuleAction::RequireReview => "require_review",
            RuleAction::Block => "block",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto_approve" => Some(RuleAction::AutoApprove),
            "require_review" => Some(RuleAction::RequireReview),
            "block" => Some(RuleAction::Block),
            _ => None,
        }
    }
}

/// Deliberate promotion gate rule evaluated in priority order (lower number = higher priority).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PromotionRule {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub description: String,
    pub priority: i32,
    pub enabled: bool,
    pub action: RuleAction,
    /// Optional filter: matches if empty OR memory.kind is in list.
    #[serde(default)]
    pub match_kinds: Vec<MemoryKind>,
    /// Optional filter: matches if empty OR memory.tags contains any tag in list (case-insensitive).
    #[serde(default)]
    pub match_tags_any: Vec<String>,
    /// Optional filter: matches if empty OR permissions.sensitivity is in list.
    #[serde(default)]
    pub match_sensitivities: Vec<Sensitivity>,
    /// Optional filter: matches if empty OR proposer.role is in list.
    #[serde(default)]
    pub match_roles: Vec<Role>,
    pub created_at: DateTime<Utc>,
}

/// BYOK embedding provider configuration (stored per organization; never billed to Kerna).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EmbeddingConfig {
    pub enabled: bool,
    /// "openai" | "mistral" | "ollama" | "custom"
    pub provider: String,
    pub base_url: String,
    pub model: String,
    /// Supplied by customer (BYOK). Masked in API responses.
    pub api_key: Option<String>,
    /// Optional BYOK cross-encoder reranker (e.g. Cohere / Jina / Voyage / custom `/rerank`).
    #[serde(default)]
    pub rerank_enabled: bool,
    #[serde(default)]
    pub rerank_url: String,
    #[serde(default)]
    pub rerank_model: String,
    #[serde(default)]
    pub rerank_api_key: Option<String>,
    /// Optional BYOK chat LLM (OpenAI / Mistral / Ollama compatible `/v1/chat/completions`) for automatic dump enrichment.
    #[serde(default)]
    pub llm_enabled: bool,
    #[serde(default)]
    pub llm_url: String,
    #[serde(default)]
    pub llm_model: String,
    #[serde(default)]
    pub llm_api_key: Option<String>,
}

impl EmbeddingConfig {
    pub fn redacted(&self) -> EmbeddingConfigView {
        EmbeddingConfigView {
            enabled: self.enabled,
            provider: self.provider.clone(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            has_api_key: self
                .api_key
                .as_ref()
                .is_some_and(|k| !k.trim().is_empty()),
            rerank_enabled: self.rerank_enabled,
            rerank_url: self.rerank_url.clone(),
            rerank_model: self.rerank_model.clone(),
            has_rerank_api_key: self
                .rerank_api_key
                .as_ref()
                .is_some_and(|k| !k.trim().is_empty()),
            llm_enabled: self.llm_enabled,
            llm_url: self.llm_url.clone(),
            llm_model: self.llm_model.clone(),
            has_llm_api_key: self
                .llm_api_key
                .as_ref()
                .is_some_and(|k| !k.trim().is_empty()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingConfigView {
    pub enabled: bool,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub has_api_key: bool,
    pub rerank_enabled: bool,
    pub rerank_url: String,
    pub rerank_model: String,
    pub has_rerank_api_key: bool,
    pub llm_enabled: bool,
    pub llm_url: String,
    pub llm_model: String,
    pub has_llm_api_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantDbRecord {
    pub tenant_key: String,
    pub kind: String, // "personal" | "shared"
    pub owner_id: String,
    pub db_url: String,
    pub db_token: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrainStatus {
    pub user: User,
    pub org: Organization,
    pub personal_active_count: usize,
    pub personal_total_count: usize,
    pub shared_accessible_count: usize,
    pub pending_promotions_count: usize,
    pub embeddings_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GdprExport {
    pub exported_at: DateTime<Utc>,
    pub scope: BrainScope,
    pub owner_id: String,
    pub org_id: String,
    pub memory_count: usize,
    pub memories: Vec<Memory>,
}
