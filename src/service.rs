use base64::Engine;
use chrono::Utc;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    auth::{
        can_read_shared_memory, generate_api_token, generate_invite_token, hash_password,
        hash_token, verify_password,
    },
    autoconnect::{AutoConnectEngine, classify_candidate_links},
    config::Config,
    db::{TenantDbManager, brain, meta},
    embeddings::EmbeddingClient,
    error::{AppError, AppResult},
    models::{
        ApiTokenInfo, BrainScope, BrainStatus, CreateMemoryInput, DumpInput, DumpResult,
        EmbeddingConfig, GdprExport, HorizonClass, LinkRelation, LinkedNeighbor, MediaBlock,
        MediaBlockInput, Memory, MemoryKind, MemoryLink, MemoryStatus, Modality, Organization,
        PromotionRequest, PromotionRule, PromotionStatus, Provenance, Role, RuleAction,
        SearchOptions, SearchResultItem, Sensitivity, SourcePermissions, TimeHorizon,
        TimeHorizonInput, User,
    },
    retrieval::{RerankClient, apply_mmr_diversity, build_memory_chunks, summarize_blocks_text},
};

#[derive(Clone)]
pub struct KernaService {
    pub db: TenantDbManager,
    pub embeddings: EmbeddingClient,
    pub reranker: RerankClient,
    pub autoconnect: AutoConnectEngine,
}

#[derive(Debug, Clone)]
pub struct BootstrapResult {
    pub org: Organization,
    pub admin: User,
    pub created_fresh: bool,
    pub bootstrap_token: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct InvitePreview {
    pub email: String,
    pub name: String,
    pub org_name: String,
    pub role: Role,
    pub teams: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProposePromotionInput {
    pub personal_memory_id: String,
    /// Optional override of sensitivity when moving to shared brain.
    pub sensitivity: Option<Sensitivity>,
    /// Optional override of allowed teams when moving to shared brain.
    pub allowed_teams: Option<Vec<String>>,
    /// Optional override of allowed roles when moving to shared brain.
    pub allowed_roles: Option<Vec<Role>>,
    /// Optional shared memory ID that this promotion replaces.
    pub supersedes_shared_id: Option<String>,
    /// Why this knowledge is being promoted or replacing an older shared memory.
    pub change_reason: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CreateRuleInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_priority")]
    pub priority: i32,
    pub action: RuleAction,
    #[serde(default)]
    pub match_kinds: Vec<MemoryKind>,
    #[serde(default)]
    pub match_tags_any: Vec<String>,
    #[serde(default)]
    pub match_sensitivities: Vec<Sensitivity>,
    #[serde(default)]
    pub match_roles: Vec<Role>,
}

fn default_priority() -> i32 {
    50
}

impl KernaService {
    pub async fn new(config: &Config) -> AppResult<Self> {
        let db = TenantDbManager::connect(config.storage.clone()).await?;
        Ok(Self {
            db,
            embeddings: EmbeddingClient::new(),
            reranker: RerankClient::new(),
            autoconnect: AutoConnectEngine::new(),
        })
    }

    /// Ensures at least one organization, default promotion guardrails, and an admin user exist.
    pub async fn ensure_bootstrapped(&self, config: &Config) -> AppResult<BootstrapResult> {
        let conn = self.db.meta_conn()?;
        let existing_orgs = meta::list_orgs(&conn).await?;
        if let Some(org) = existing_orgs.into_iter().next() {
            let users = meta::list_users_in_org(&conn, &org.id).await?;
            let admin = users
                .into_iter()
                .find(|u| u.role == Role::Admin)
                .ok_or_else(|| AppError::Internal("org has no admin user".into()))?;
            return Ok(BootstrapResult {
                org,
                admin,
                created_fresh: false,
                bootstrap_token: None,
            });
        }

        let now = Utc::now();
        let slug: String = config
            .default_org_name
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let org = Organization {
            id: format!("org_{}", Uuid::new_v4().simple()),
            name: config.default_org_name.clone(),
            slug: if slug.is_empty() { "default".into() } else { slug },
            created_at: now,
        };
        meta::insert_org(&conn, &org).await?;

        // Install sensible default promotion gate guardrails
        let default_rules = vec![
            PromotionRule {
                id: format!("rule_{}", Uuid::new_v4().simple()),
                org_id: org.id.clone(),
                name: "Block sensitive HR/secret tags".into(),
                description: "Hard-blocks memories tagged salary, payroll, secret, or private from ever entering the shared brain.".into(),
                priority: 10,
                enabled: true,
                action: RuleAction::Block,
                match_kinds: vec![],
                match_tags_any: vec![
                    "salary".into(),
                    "payroll".into(),
                    "secret".into(),
                    "private".into(),
                ],
                match_sensitivities: vec![],
                match_roles: vec![],
                created_at: now,
            },
            PromotionRule {
                id: format!("rule_{}", Uuid::new_v4().simple()),
                org_id: org.id.clone(),
                name: "Require human review for restricted memories".into(),
                description: "Restricted memories always require explicit human approval before promotion.".into(),
                priority: 20,
                enabled: true,
                action: RuleAction::RequireReview,
                match_kinds: vec![],
                match_tags_any: vec![],
                match_sensitivities: vec![Sensitivity::Restricted],
                match_roles: vec![],
                created_at: now,
            },
        ];
        for r in &default_rules {
            meta::insert_promotion_rule(&conn, r).await?;
        }

        let admin = User {
            id: format!("usr_{}", Uuid::new_v4().simple()),
            org_id: org.id.clone(),
            email: config.bootstrap_admin_email.clone(),
            name: config.bootstrap_admin_name.clone(),
            role: Role::Admin,
            teams: vec!["leadership".into(), "engineering".into()],
            created_at: now,
        };
        meta::insert_user(&conn, &admin).await?;

        // Pre-initialize admin personal brain and org shared brain DBs
        let _ = self.db.personal_conn(&admin.id).await?;
        let _ = self.db.shared_conn(&org.id).await?;

        let (raw_token, token_hash, prefix) = match &config.bootstrap_token {
            Some(fixed) if !fixed.trim().is_empty() => {
                let t = fixed.trim().to_string();
                let h = hash_token(&t);
                let p = t.chars().take(12).collect();
                (t, h, p)
            }
            _ => generate_api_token(),
        };
        meta::insert_api_token(
            &conn,
            &format!("tok_{}", Uuid::new_v4().simple()),
            &admin.id,
            "bootstrap-admin",
            &prefix,
            &token_hash,
            now,
        )
        .await?;

        Ok(BootstrapResult {
            org,
            admin,
            created_fresh: true,
            bootstrap_token: Some(raw_token),
        })
    }

    pub async fn authenticate_token(&self, raw_token: &str) -> AppResult<User> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Err(AppError::Unauthorized("missing bearer token".into()));
        }
        let hash = hash_token(trimmed);
        let conn = self.db.meta_conn()?;
        meta::resolve_user_by_token_hash(&conn, &hash)
            .await?
            .ok_or_else(|| AppError::Unauthorized("invalid API token".into()))
    }

    async fn install_default_rules(&self, org_id: &str) -> AppResult<()> {
        let now = Utc::now();
        let conn = self.db.meta_conn()?;
        let default_rules = vec![
            PromotionRule {
                id: format!("rule_{}", Uuid::new_v4().simple()),
                org_id: org_id.to_string(),
                name: "Block sensitive HR/secret tags".into(),
                description: "Hard-blocks memories tagged salary, payroll, secret, or private from ever entering the shared brain.".into(),
                priority: 10,
                enabled: true,
                action: RuleAction::Block,
                match_kinds: vec![],
                match_tags_any: vec![
                    "salary".into(),
                    "payroll".into(),
                    "secret".into(),
                    "private".into(),
                ],
                match_sensitivities: vec![],
                match_roles: vec![],
                created_at: now,
            },
            PromotionRule {
                id: format!("rule_{}", Uuid::new_v4().simple()),
                org_id: org_id.to_string(),
                name: "Require human review for restricted memories".into(),
                description: "Restricted memories always require explicit human approval before promotion.".into(),
                priority: 20,
                enabled: true,
                action: RuleAction::RequireReview,
                match_kinds: vec![],
                match_tags_any: vec![],
                match_sensitivities: vec![Sensitivity::Restricted],
                match_roles: vec![],
                created_at: now,
            },
        ];
        for r in &default_rules {
            meta::insert_promotion_rule(&conn, r).await?;
        }
        Ok(())
    }

    /// Self-serve workspace creation: creates an isolated company org + admin personal brain + password auth.
    pub async fn signup_workspace(
        &self,
        org_name: String,
        name: String,
        email: String,
        password: String,
    ) -> AppResult<(Organization, User, String)> {
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() || !email.contains('@') {
            return Err(AppError::BadRequest("valid work email is required".into()));
        }
        if password.len() < 8 {
            return Err(AppError::BadRequest(
                "password must be at least 8 characters".into(),
            ));
        }
        let org_name = org_name.trim().to_string();
        if org_name.is_empty() {
            return Err(AppError::BadRequest("company name is required".into()));
        }
        let name = if name.trim().is_empty() {
            email.split('@').next().unwrap_or("Admin").to_string()
        } else {
            name.trim().to_string()
        };

        let conn = self.db.meta_conn()?;
        if meta::get_user_by_email(&conn, &email).await?.is_some() {
            return Err(AppError::Conflict(format!(
                "an account for `{email}` already exists — sign in instead"
            )));
        }

        let now = Utc::now();
        let base_slug: String = org_name
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let slug = format!(
            "{}-{}",
            base_slug.trim_matches('-'),
            &Uuid::new_v4().simple().to_string()[..6]
        );
        let org = Organization {
            id: format!("org_{}", Uuid::new_v4().simple()),
            name: org_name,
            slug,
            created_at: now,
        };
        meta::insert_org(&conn, &org).await?;
        self.install_default_rules(&org.id).await?;

        let user = User {
            id: format!("usr_{}", Uuid::new_v4().simple()),
            org_id: org.id.clone(),
            email,
            name,
            role: Role::Admin,
            teams: vec!["leadership".into(), "operations".into()],
            created_at: now,
        };
        meta::insert_user(&conn, &user).await?;
        let pw_hash = hash_password(&password);
        meta::set_user_password_hash(&conn, &user.id, &pw_hash).await?;

        let _ = self.db.personal_conn(&user.id).await?;
        let _ = self.db.shared_conn(&org.id).await?;

        let (raw_token, token_hash, prefix) = generate_api_token();
        meta::insert_api_token(
            &conn,
            &format!("tok_{}", Uuid::new_v4().simple()),
            &user.id,
            "web-session",
            &prefix,
            &token_hash,
            now,
        )
        .await?;

        Ok((org, user, raw_token))
    }

    /// Authenticate an employee with email + password and issue a web session token.
    pub async fn login_with_password(
        &self,
        email: &str,
        password: &str,
    ) -> AppResult<(User, String)> {
        let email = email.trim().to_ascii_lowercase();
        let conn = self.db.meta_conn()?;
        let (user, stored_hash) = meta::get_user_with_password_by_email(&conn, &email)
            .await?
            .ok_or_else(|| AppError::Unauthorized("invalid email or password".into()))?;

        let hash = stored_hash.ok_or_else(|| {
            AppError::Unauthorized(
                "no password set on this account yet — use your invite link or CLI token".into(),
            )
        })?;
        if !verify_password(password, &hash) {
            return Err(AppError::Unauthorized("invalid email or password".into()));
        }

        let (raw_token, token_hash, prefix) = generate_api_token();
        meta::insert_api_token(
            &conn,
            &format!("tok_{}", Uuid::new_v4().simple()),
            &user.id,
            "web-session",
            &prefix,
            &token_hash,
            Utc::now(),
        )
        .await?;
        Ok((user, raw_token))
    }

    pub async fn set_password(&self, user: &User, new_password: &str) -> AppResult<()> {
        if new_password.len() < 8 {
            return Err(AppError::BadRequest(
                "password must be at least 8 characters".into(),
            ));
        }
        let conn = self.db.meta_conn()?;
        let hash = hash_password(new_password);
        meta::set_user_password_hash(&conn, &user.id, &hash).await?;
        Ok(())
    }

    /// Generate a 7-day onboarding invite link token for an employee in the caller's organization.
    pub async fn create_invite(&self, actor: &User, target_user_id: &str) -> AppResult<String> {
        if !actor.role.is_admin() {
            return Err(AppError::Forbidden(
                "only admins can create employee invite links".into(),
            ));
        }
        let conn = self.db.meta_conn()?;
        let target = meta::get_user_by_id(&conn, target_user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))?;
        if target.org_id != actor.org_id {
            return Err(AppError::Forbidden(
                "cross-organization access denied".into(),
            ));
        }
        let (raw, hash) = generate_invite_token();
        let expires = Utc::now() + chrono::Duration::days(7);
        meta::insert_invite_token(&conn, &hash, &target.id, &target.org_id, expires).await?;
        Ok(raw)
    }

    pub async fn inspect_invite(&self, raw_token: &str) -> AppResult<InvitePreview> {
        let hash = hash_token(raw_token.trim());
        let conn = self.db.meta_conn()?;
        let (user, org) = meta::get_valid_invite(&conn, &hash)
            .await?
            .ok_or_else(|| AppError::NotFound("invite link is invalid or expired".into()))?;
        Ok(InvitePreview {
            email: user.email,
            name: user.name,
            org_name: org.name,
            role: user.role,
            teams: user.teams,
        })
    }

    pub async fn accept_invite(
        &self,
        raw_token: &str,
        password: &str,
    ) -> AppResult<(User, String)> {
        if password.len() < 8 {
            return Err(AppError::BadRequest(
                "password must be at least 8 characters".into(),
            ));
        }
        let hash = hash_token(raw_token.trim());
        let conn = self.db.meta_conn()?;
        let (user, _org) = meta::get_valid_invite(&conn, &hash)
            .await?
            .ok_or_else(|| AppError::NotFound("invite link is invalid or expired".into()))?;

        let pw_hash = hash_password(password);
        meta::set_user_password_hash(&conn, &user.id, &pw_hash).await?;
        meta::mark_invite_used(&conn, &hash).await?;

        let (raw_session, sess_hash, prefix) = generate_api_token();
        meta::insert_api_token(
            &conn,
            &format!("tok_{}", Uuid::new_v4().simple()),
            &user.id,
            "web-session",
            &prefix,
            &sess_hash,
            Utc::now(),
        )
        .await?;
        Ok((user, raw_session))
    }

    /// Spin up an isolated, pre-seeded interactive demo workspace so prospects can experience
    /// Personal Brain -> Promotion Gate -> Shared Brain in one click without touching any real tenant.
    pub async fn create_demo_workspace(&self) -> AppResult<(Organization, User, String)> {
        let tag = &Uuid::new_v4().simple().to_string()[..6];
        let (org, admin, token) = self
            .signup_workspace(
                "Nordic Ops AB (Demo)".into(),
                "Astrid Lind".into(),
                format!("demo-{tag}@nordicops.demo"),
                format!("demo-pass-{tag}"),
            )
            .await?;

        let _ = self
            .create_user(
                &admin,
                format!("maja-{tag}@nordicops.demo"),
                "Maja Holm".into(),
                Role::Gardener,
                vec!["operations".into(), "hr".into()],
            )
            .await?;
        let _ = self
            .create_user(
                &admin,
                format!("erik-{tag}@nordicops.demo"),
                "Erik Berg".into(),
                Role::Member,
                vec!["sales".into()],
            )
            .await?;
        let _ = self
            .create_user(
                &admin,
                format!("leo-{tag}@nordicops.demo"),
                "Leo Nystrom".into(),
                Role::Intern,
                vec!["engineering".into()],
            )
            .await?;

        let now = Utc::now();

        // 1. Seed Onboarding SOP v1 -> v2 supersession chain in Shared Brain
        let sop_v1 = self
            .remember_personal(
                &admin,
                CreateMemoryInput {
                    title: "Customer Onboarding SLA".into(),
                    content: "Schedule kickoff call within 5 business days of contract signature.".into(),
                    blocks: vec![],
                    time_horizon: Some(TimeHorizonInput {
                        horizon: Some(HorizonClass::Evergreen),
                        valid_from: None,
                        valid_until: None,
                        review_by: None,
                    }),
                    kind: MemoryKind::Sop,
                    tags: vec!["onboarding".into(), "sop".into()],
                    sensitivity: Sensitivity::Public,
                    allowed_teams: vec![],
                    allowed_roles: vec![],
                    source: Some("handbook".into()),
                    supersedes_id: None,
                    change_reason: None,
                },
            )
            .await?;
        let p1 = self
            .propose_promotion(
                &admin,
                ProposePromotionInput {
                    personal_memory_id: sop_v1.id.clone(),
                    sensitivity: Some(Sensitivity::Public),
                    allowed_teams: None,
                    allowed_roles: None,
                    supersedes_shared_id: None,
                    change_reason: Some("Initial company onboarding SLA".into()),
                },
            )
            .await?;
        let (_, sh1) = self.review_promotion(&admin, &p1.id, true, Some("Published".into())).await?;
        let sh1_id = sh1.unwrap().id;

        let sop_v2 = self
            .remember_personal(
                &admin,
                CreateMemoryInput {
                    title: "Customer Onboarding SLA".into(),
                    content: "Schedule kickoff call within 48 hours of signature and complete the folder permission audit before connecting shared drives.".into(),
                    blocks: vec![MediaBlockInput {
                        modality: Modality::Video,
                        mime_type: "video/mp4".into(),
                        text: Some("Walkthrough clip showing the 10-minute permission audit checklist.".into()),
                        caption: Some("Permission Audit Walkthrough (3m 10s)".into()),
                        filename: Some("permission-audit-walkthrough.mp4".into()),
                        data_base64: None,
                        uri: Some("https://kerna.fly.dev/#demo-video".into()),
                        width: Some(1920),
                        height: Some(1080),
                        duration_ms: Some(190_000),
                        timestamp_ms: Some(45_000),
                    }],
                    time_horizon: Some(TimeHorizonInput {
                        horizon: Some(HorizonClass::Evergreen),
                        valid_from: None,
                        valid_until: None,
                        review_by: None,
                    }),
                    kind: MemoryKind::Sop,
                    tags: vec!["onboarding".into(), "sop".into(), "security".into()],
                    sensitivity: Sensitivity::Public,
                    allowed_teams: vec![],
                    allowed_roles: vec![],
                    source: Some("handbook".into()),
                    supersedes_id: Some(sop_v1.id),
                    change_reason: Some("Cut kickoff SLA from 5 days to 48h after Q3 pilot feedback".into()),
                },
            )
            .await?;
        let p2 = self
            .propose_promotion(
                &admin,
                ProposePromotionInput {
                    personal_memory_id: sop_v2.id,
                    sensitivity: Some(Sensitivity::Public),
                    allowed_teams: None,
                    allowed_roles: None,
                    supersedes_shared_id: Some(sh1_id),
                    change_reason: Some("Cut kickoff SLA from 5 days to 48h after Q3 pilot feedback".into()),
                },
            )
            .await?;
        let _ = self.review_promotion(&admin, &p2.id, true, Some("Approved updated SLA".into())).await?;

        // 2. Seed a tactical pricing decision and leave it Pending in Promotion Gate
        let pricing = self
            .remember_personal(
                &admin,
                CreateMemoryInput {
                    title: "Q4 Deployment Pricing Floor".into(),
                    content: "Fixed-scope 6-week deployment starts at 180,000 SEK. Optional monthly brain-gardener retainer is 18,000 SEK/mo.".into(),
                    blocks: vec![],
                    time_horizon: Some(TimeHorizonInput {
                        horizon: Some(HorizonClass::Tactical),
                        valid_from: Some(now - chrono::Duration::days(5)),
                        valid_until: Some(now + chrono::Duration::days(85)),
                        review_by: Some(now + chrono::Duration::days(60)),
                    }),
                    kind: MemoryKind::Decision,
                    tags: vec!["pricing".into(), "sales".into()],
                    sensitivity: Sensitivity::Team,
                    allowed_teams: vec!["sales".into(), "leadership".into()],
                    allowed_roles: vec![],
                    source: Some("leadership-sync".into()),
                    supersedes_id: None,
                    change_reason: None,
                },
            )
            .await?;
        let _ = self
            .propose_promotion(
                &admin,
                ProposePromotionInput {
                    personal_memory_id: pricing.id,
                    sensitivity: Some(Sensitivity::Team),
                    allowed_teams: Some(vec!["sales".into(), "leadership".into()]),
                    allowed_roles: None,
                    supersedes_shared_id: None,
                    change_reason: Some("Share Q4 pricing floor with sales & leadership agents".into()),
                },
            )
            .await?;

        // 3. Seed a private personal draft note (never leaves Personal Brain)
        let _ = self
            .remember_personal(
                &admin,
                CreateMemoryInput {
                    title: "Private Meeting Notes — Pilot #2 Discovery".into(),
                    content: "85-person manufacturing firm in Gothenburg. Messy SharePoint + Slack. Keep HR drive strictly isolated during phase 1 rollout.".into(),
                    blocks: vec![],
                    time_horizon: Some(TimeHorizonInput {
                        horizon: Some(HorizonClass::Ephemeral),
                        valid_from: None,
                        valid_until: None,
                        review_by: None,
                    }),
                    kind: MemoryKind::Meeting,
                    tags: vec!["pilot".into(), "draft".into()],
                    sensitivity: Sensitivity::Team,
                    allowed_teams: vec!["leadership".into()],
                    allowed_roles: vec![],
                    source: Some("agent:claude".into()),
                    supersedes_id: None,
                    change_reason: None,
                },
            )
            .await?;

        Ok((org, admin, token))
    }

    pub async fn resolve_user_by_email_or_id(&self, ident: &str) -> AppResult<User> {
        let conn = self.db.meta_conn()?;
        if let Some(u) = meta::get_user_by_id(&conn, ident).await? {
            return Ok(u);
        }
        if let Some(u) = meta::get_user_by_email(&conn, ident).await? {
            return Ok(u);
        }
        Err(AppError::NotFound(format!("user `{ident}` not found")))
    }

    pub async fn get_org(&self, org_id: &str) -> AppResult<Organization> {
        let conn = self.db.meta_conn()?;
        meta::get_org(&conn, org_id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("organization `{org_id}` not found")))
    }

    pub async fn create_user(
        &self,
        actor: &User,
        email: String,
        name: String,
        role: Role,
        teams: Vec<String>,
    ) -> AppResult<(User, String)> {
        if !actor.role.is_admin() {
            return Err(AppError::Forbidden("only admins can create users".into()));
        }
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() || !email.contains('@') {
            return Err(AppError::BadRequest("valid email is required".into()));
        }
        let conn = self.db.meta_conn()?;
        if meta::get_user_by_email(&conn, &email).await?.is_some() {
            return Err(AppError::Conflict(format!("user `{email}` already exists")));
        }
        let now = Utc::now();
        let clean_teams: Vec<String> = teams
            .into_iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let user = User {
            id: format!("usr_{}", Uuid::new_v4().simple()),
            org_id: actor.org_id.clone(),
            email,
            name: if name.trim().is_empty() {
                "Employee".into()
            } else {
                name.trim().to_string()
            },
            role,
            teams: clean_teams,
            created_at: now,
        };
        meta::insert_user(&conn, &user).await?;
        // Provision isolated personal brain DB immediately
        let _ = self.db.personal_conn(&user.id).await?;

        let (raw_token, token_hash, prefix) = generate_api_token();
        meta::insert_api_token(
            &conn,
            &format!("tok_{}", Uuid::new_v4().simple()),
            &user.id,
            "initial-token",
            &prefix,
            &token_hash,
            now,
        )
        .await?;

        Ok((user, raw_token))
    }

    pub async fn update_user(
        &self,
        actor: &User,
        user_id: &str,
        role: Role,
        teams: Vec<String>,
    ) -> AppResult<User> {
        if !actor.role.is_admin() {
            return Err(AppError::Forbidden("only admins can update users".into()));
        }
        let conn = self.db.meta_conn()?;
        let target = meta::get_user_by_id(&conn, user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))?;
        if target.org_id != actor.org_id {
            return Err(AppError::Forbidden("cross-organization access denied".into()));
        }
        let clean_teams: Vec<String> = teams
            .into_iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        meta::update_user_role_teams(&conn, user_id, role, &clean_teams).await?;
        meta::get_user_by_id(&conn, user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))
    }

    pub async fn list_users(&self, actor: &User) -> AppResult<Vec<User>> {
        let conn = self.db.meta_conn()?;
        meta::list_users_in_org(&conn, &actor.org_id).await
    }

    pub async fn create_token(
        &self,
        actor: &User,
        target_user_id: Option<&str>,
        label: String,
    ) -> AppResult<(ApiTokenInfo, String)> {
        let uid = match target_user_id {
            Some(other) if other != actor.id => {
                if !actor.role.is_admin() {
                    return Err(AppError::Forbidden(
                        "only admins can issue tokens for other users".into(),
                    ));
                }
                other
            }
            _ => &actor.id,
        };
        let conn = self.db.meta_conn()?;
        let target = meta::get_user_by_id(&conn, uid)
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))?;
        if target.org_id != actor.org_id {
            return Err(AppError::Forbidden("cross-organization access denied".into()));
        }
        let (raw, hash, prefix) = generate_api_token();
        let now = Utc::now();
        let id = format!("tok_{}", Uuid::new_v4().simple());
        let label = if label.trim().is_empty() {
            "agent-token".to_string()
        } else {
            label.trim().to_string()
        };
        meta::insert_api_token(&conn, &id, uid, &label, &prefix, &hash, now).await?;
        Ok((
            ApiTokenInfo {
                id,
                user_id: uid.to_string(),
                label,
                prefix,
                created_at: now,
                last_used_at: None,
            },
            raw,
        ))
    }

    pub async fn list_tokens(&self, actor: &User) -> AppResult<Vec<ApiTokenInfo>> {
        let conn = self.db.meta_conn()?;
        meta::list_api_tokens(&conn, &actor.id).await
    }

    pub async fn revoke_token(&self, actor: &User, token_id: &str) -> AppResult<()> {
        let conn = self.db.meta_conn()?;
        let deleted = meta::revoke_api_token(&conn, &actor.id, token_id).await?;
        if !deleted {
            return Err(AppError::NotFound("token not found".into()));
        }
        Ok(())
    }

    async fn compute_embedding_best_effort(&self, org_id: &str, text: &str) -> Option<Vec<f32>> {
        let Ok(conn) = self.db.meta_conn() else {
            return None;
        };
        let Ok(cfg) = meta::get_embedding_config(&conn, org_id).await else {
            return None;
        };
        if !cfg.enabled {
            return None;
        }
        match self.embeddings.embed(&cfg, text).await {
            Ok(vec) => vec,
            Err(err) => {
                tracing::warn!(error = %err, "BYOK embedding failed; falling back to FTS5");
                None
            }
        }
    }

    async fn embed_chunks_best_effort(
        &self,
        org_id: &str,
        memory: &Memory,
    ) -> Vec<(crate::retrieval::ChunkDraft, Option<Vec<f32>>)> {
        let drafts = build_memory_chunks(memory);
        let cfg = self
            .db
            .meta_conn()
            .ok()
            .and_then(|c| Some(c));
        let emb_enabled = if let Some(c) = cfg {
            meta::get_embedding_config(&c, org_id)
                .await
                .map(|e| e.enabled)
                .unwrap_or(false)
        } else {
            false
        };

        let mut out = Vec::with_capacity(drafts.len());
        for draft in drafts {
            let vec = if emb_enabled {
                self.compute_embedding_best_effort(org_id, &draft.indexed_text)
                    .await
            } else {
                None
            };
            out.push((draft, vec));
        }
        out
    }

    async fn ingest_blocks(
        conn: &libsql::Connection,
        raw_content: &str,
        inputs: Vec<MediaBlockInput>,
    ) -> AppResult<(Vec<MediaBlock>, Vec<Modality>, String)> {
        let mut blocks = Vec::new();

        if inputs.is_empty() {
            if !raw_content.trim().is_empty() {
                blocks.push(MediaBlock {
                    id: format!("blk_{}", Uuid::new_v4().simple()),
                    modality: Modality::Text,
                    mime_type: "text/markdown".into(),
                    text: Some(raw_content.trim().to_string()),
                    caption: None,
                    filename: None,
                    blob_sha256: None,
                    uri: None,
                    size_bytes: Some(raw_content.len() as u64),
                    width: None,
                    height: None,
                    duration_ms: None,
                    timestamp_ms: None,
                });
            }
        } else {
            // If caller provided both top-level `content` and media blocks (e.g. text note + attached image/video),
            // include the top-level text as the first unified block unless already present.
            if !raw_content.trim().is_empty()
                && !inputs
                    .iter()
                    .any(|b| b.modality == Modality::Text && b.text.as_deref() == Some(raw_content.trim()))
            {
                blocks.push(MediaBlock {
                    id: format!("blk_{}", Uuid::new_v4().simple()),
                    modality: Modality::Text,
                    mime_type: "text/markdown".into(),
                    text: Some(raw_content.trim().to_string()),
                    caption: None,
                    filename: None,
                    blob_sha256: None,
                    uri: None,
                    size_bytes: Some(raw_content.len() as u64),
                    width: None,
                    height: None,
                    duration_ms: None,
                    timestamp_ms: None,
                });
            }

            for inp in inputs {
                let mime = if inp.mime_type.trim().is_empty() {
                    match inp.modality {
                        Modality::Text => "text/markdown".to_string(),
                        Modality::Image => "image/png".to_string(),
                        Modality::Video => "video/mp4".to_string(),
                        Modality::Audio => "audio/mpeg".to_string(),
                        Modality::Document => "application/octet-stream".to_string(),
                    }
                } else {
                    inp.mime_type.trim().to_string()
                };
                let modality = if inp.modality == Modality::Text && !mime.starts_with("text/") {
                    Modality::from_mime(&mime)
                } else {
                    inp.modality
                };

                let (blob_sha256, size_bytes) = if let Some(b64) = inp.data_base64.as_deref().filter(|s| !s.trim().is_empty()) {
                    // Strip optional data URI prefix (`data:image/png;base64,...`)
                    let pure = b64
                        .split_once(",")
                        .map(|(_, rhs)| rhs)
                        .unwrap_or(b64)
                        .trim();
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(pure)
                        .map_err(|e| AppError::BadRequest(format!("invalid base64 media payload: {e}")))?;
                    // Cap inline DB blobs at 25 MiB (recommend `uri` for larger raw videos)
                    if bytes.len() > 25 * 1024 * 1024 {
                        return Err(AppError::BadRequest(
                            "inline media block exceeds 25 MiB limit; pass an external `uri` for larger videos".into(),
                        ));
                    }
                    let mut hasher = Sha256::new();
                    hasher.update(&bytes);
                    let digest = hex::encode(hasher.finalize());
                    brain::put_blob(conn, &digest, &mime, &bytes).await?;
                    (Some(digest), Some(bytes.len() as u64))
                } else {
                    let len = inp.text.as_ref().map(|t| t.len() as u64);
                    (None, len)
                };

                blocks.push(MediaBlock {
                    id: format!("blk_{}", Uuid::new_v4().simple()),
                    modality,
                    mime_type: mime,
                    text: inp.text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
                    caption: inp.caption.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()),
                    filename: inp.filename.map(|f| f.trim().to_string()).filter(|f| !f.is_empty()),
                    blob_sha256,
                    uri: inp.uri.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
                    size_bytes,
                    width: inp.width,
                    height: inp.height,
                    duration_ms: inp.duration_ms,
                    timestamp_ms: inp.timestamp_ms,
                });
            }
        }

        let mut modalities = Vec::new();
        for b in &blocks {
            if !modalities.contains(&b.modality) {
                modalities.push(b.modality);
            }
        }
        if modalities.is_empty() {
            modalities.push(Modality::Text);
        }
        let derived_content = if !raw_content.trim().is_empty() {
            raw_content.trim().to_string()
        } else {
            summarize_blocks_text(&blocks)
        };
        Ok((blocks, modalities, derived_content))
    }

    // -------------------------------------------------------------------------
    // Personal Brain (100% private per employee, isolated database)
    // -------------------------------------------------------------------------

    pub async fn remember_personal(
        &self,
        user: &User,
        input: CreateMemoryInput,
    ) -> AppResult<Memory> {
        if input.title.trim().is_empty()
            && input.content.trim().is_empty()
            && input.blocks.is_empty()
        {
            return Err(AppError::BadRequest(
                "title, content, or at least one media block must be provided".into(),
            ));
        }
        let now = Utc::now();
        let id = format!("mem_{}", Uuid::new_v4().simple());
        let tags: Vec<String> = input
            .tags
            .into_iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let source = input
            .source
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "manual".to_string());

        let allowed_teams = if input.allowed_teams.is_empty() && input.sensitivity == Sensitivity::Team {
            user.teams.clone()
        } else {
            input
                .allowed_teams
                .into_iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect()
        };

        let conn = self.db.personal_conn(&user.id).await?;

        if let Some(ref old_id) = input.supersedes_id
            && brain::get_memory(&conn, old_id).await?.is_none()
        {
            return Err(AppError::NotFound(format!(
                "supersedes_id `{old_id}` not found in personal brain"
            )));
        }

        let (blocks, modalities, content) =
            Self::ingest_blocks(&conn, &input.content, input.blocks).await?;

        let title = if input.title.trim().is_empty() {
            content.chars().take(80).collect()
        } else {
            input.title.trim().to_string()
        };

        let time_horizon = match input.time_horizon {
            Some(th) => {
                if let (Some(vf), Some(vu)) = (th.valid_from, th.valid_until)
                    && vu < vf
                {
                    return Err(AppError::BadRequest(
                        "time_horizon.valid_until cannot be earlier than valid_from".into(),
                    ));
                }
                TimeHorizon {
                    horizon: th.horizon.unwrap_or_else(|| HorizonClass::default_for_kind(input.kind)),
                    valid_from: th.valid_from,
                    valid_until: th.valid_until,
                    observed_at: now,
                    review_by: th.review_by,
                }
            }
            None => TimeHorizon {
                horizon: HorizonClass::default_for_kind(input.kind),
                valid_from: None,
                valid_until: None,
                observed_at: now,
                review_by: None,
            },
        };

        let emb_text = format!("{title}\n{content}\n{}", tags.join(" "));
        let embedding = self.compute_embedding_best_effort(&user.org_id, &emb_text).await;

        let mut memory = Memory {
            id: id.clone(),
            scope: BrainScope::Personal,
            title,
            content,
            blocks,
            modalities,
            time_horizon,
            kind: input.kind,
            tags,
            status: MemoryStatus::Active,
            permissions: SourcePermissions {
                sensitivity: input.sensitivity,
                allowed_teams,
                allowed_roles: input.allowed_roles,
                allowed_users: vec![user.id.clone()],
                origin_source: source.clone(),
            },
            provenance: Provenance {
                created_by_id: user.id.clone(),
                created_by_name: user.name.clone(),
                created_at: now,
                updated_at: now,
                source,
                promoted_from_memory_id: None,
                promoted_by_id: None,
                promoted_by_name: None,
                promoted_at: None,
                supersedes_id: input.supersedes_id.clone(),
                superseded_by_id: None,
                change_reason: input.change_reason,
            },
            has_embedding: embedding.is_some(),
        };

        let chunks = self.embed_chunks_best_effort(&user.org_id, &memory).await;
        if chunks.iter().any(|(_, e)| e.is_some()) {
            memory.has_embedding = true;
        }
        brain::insert_memory(&conn, &memory, embedding.as_deref(), &chunks).await?;
        if let Some(old_id) = &input.supersedes_id {
            brain::mark_superseded(&conn, old_id, &memory.id, now).await?;
        }
        Ok(memory)
    }

    /// Fetch an isolated media blob (image, video, audio, document), enforcing source permissions on shared blobs.
    pub async fn get_blob(
        &self,
        user: &User,
        scope: BrainScope,
        sha256: &str,
    ) -> AppResult<(String, Vec<u8>)> {
        match scope {
            BrainScope::Personal => {
                let conn = self.db.personal_conn(&user.id).await?;
                brain::get_blob(&conn, sha256)
                    .await?
                    .ok_or_else(|| AppError::NotFound("media blob not found".into()))
            }
            BrainScope::Shared => {
                let conn = self.db.shared_conn(&user.org_id).await?;
                let referencing = brain::find_memories_with_blob(&conn, sha256).await?;
                if !referencing.iter().any(|m| can_read_shared_memory(user, m)) {
                    return Err(AppError::NotFound("media blob not found".into()));
                }
                brain::get_blob(&conn, sha256)
                    .await?
                    .ok_or_else(|| AppError::NotFound("media blob not found".into()))
            }
        }
    }

    pub async fn delete_personal_memory(&self, user: &User, memory_id: &str) -> AppResult<()> {
        let conn = self.db.personal_conn(&user.id).await?;
        if !brain::delete_memory(&conn, memory_id).await? {
            return Err(AppError::NotFound("personal memory not found".into()));
        }
        Ok(())
    }

    /// Zero-metadata raw dump: agent or user dumps raw text/media; Kerna automatically enriches metadata
    /// (title, kind, tags, sensitivity, time horizon), chunks & indexes it, matches & links related docs,
    /// auto-supersedes personal updates, and optionally submits shared updates to the Promotion Gate.
    pub async fn dump_knowledge(&self, user: &User, input: DumpInput) -> AppResult<DumpResult> {
        if input.raw_text.trim().is_empty() && input.blocks.is_empty() {
            return Err(AppError::BadRequest(
                "raw_text or at least one media block is required".into(),
            ));
        }
        let meta_conn = self.db.meta_conn()?;
        let emb_cfg = meta::get_embedding_config(&meta_conn, &user.org_id).await?;

        // 1. Auto-enrich (BYOK LLM when enabled, fast heuristic fallback otherwise)
        let enriched = self
            .autoconnect
            .enrich(&emb_cfg, &input.raw_text, &input.blocks)
            .await;

        // 2. Find candidate related memories across Personal Brain + ACL-filtered Shared Brain BEFORE write
        let match_query = format!(
            "{} {}",
            enriched.title,
            enriched.tags.join(" ")
        );
        let raw_candidates = self
            .search_memories_advanced(
                user,
                SearchOptions {
                    query: match_query,
                    scope: None,
                    limit: 10,
                    ..Default::default()
                },
            )
            .await
            .unwrap_or_default();
        let cand_pairs: Vec<(Memory, f64)> = raw_candidates
            .into_iter()
            .map(|item| (item.memory, item.score))
            .collect();

        let preview_content = if !input.raw_text.trim().is_empty() {
            input.raw_text.trim().to_string()
        } else {
            enriched.title.clone()
        };
        let detected = classify_candidate_links(
            &enriched.title,
            &preview_content,
            &enriched.tags,
            &cand_pairs,
        );

        // Auto-wire personal supersession when a high-confidence Supersedes link targets a personal memory
        let auto_superseded_personal_id = detected
            .iter()
            .find(|d| d.target.scope == BrainScope::Personal && d.relation == LinkRelation::Supersedes)
            .map(|d| d.target.id.clone());

        let suggested_shared_supersede_id = detected
            .iter()
            .find(|d| {
                d.target.scope == BrainScope::Shared
                    && matches!(d.relation, LinkRelation::Supersedes | LinkRelation::Contradicts)
            })
            .map(|d| d.target.id.clone());

        // 3. Persist enriched memory into Personal Brain (always starts private!)
        let memory = self
            .remember_personal(
                user,
                CreateMemoryInput {
                    title: enriched.title,
                    content: input.raw_text,
                    blocks: input.blocks,
                    time_horizon: Some(enriched.time_horizon),
                    kind: enriched.kind,
                    tags: enriched.tags,
                    sensitivity: enriched.sensitivity,
                    allowed_teams: if enriched.sensitivity == Sensitivity::Team {
                        user.teams.clone()
                    } else {
                        vec![]
                    },
                    allowed_roles: vec![],
                    source: input.source.or_else(|| Some("dump:auto".into())),
                    supersedes_id: auto_superseded_personal_id.clone(),
                    change_reason: auto_superseded_personal_id
                        .as_ref()
                        .map(|_| "Auto-superseded by newer dumped knowledge".to_string()),
                },
            )
            .await?;

        // 4. Persist automatic document links into Personal Brain DB
        let now = Utc::now();
        let pconn = self.db.personal_conn(&user.id).await?;
        let mut links_created = Vec::new();
        for det in detected {
            let link = MemoryLink {
                id: format!("lnk_{}", Uuid::new_v4().simple()),
                source_memory_id: memory.id.clone(),
                target_memory_id: det.target.id.clone(),
                target_scope: det.target.scope,
                target_title: det.target.title.clone(),
                relation: det.relation,
                confidence: det.confidence,
                reason: det.reason,
                created_at: now,
            };
            brain::insert_link(&pconn, &link).await?;
            links_created.push(link);
        }

        // 5. Optional Promotion Gate submission (never silently overwrites Shared Brain!)
        let proposed_promotion = if input.auto_propose_shared {
            let promo = self
                .propose_promotion(
                    user,
                    ProposePromotionInput {
                        personal_memory_id: memory.id.clone(),
                        sensitivity: None,
                        allowed_teams: None,
                        allowed_roles: None,
                        supersedes_shared_id: suggested_shared_supersede_id.clone(),
                        change_reason: Some(if suggested_shared_supersede_id.is_some() {
                            "Auto-detected update to existing shared knowledge".into()
                        } else {
                            "Auto-proposed from raw dump".into()
                        }),
                    },
                )
                .await?;
            Some(promo)
        } else {
            None
        };

        Ok(DumpResult {
            memory,
            links_created,
            auto_superseded_personal_id,
            suggested_shared_supersede_id,
            proposed_promotion,
            enrichment_mode: enriched.mode,
        })
    }

    /// Fetch connected document links for a memory (filtering any shared targets through caller ACLs).
    pub async fn get_memory_links(
        &self,
        user: &User,
        scope: BrainScope,
        memory_id: &str,
    ) -> AppResult<Vec<MemoryLink>> {
        let raw = match scope {
            BrainScope::Personal => {
                let conn = self.db.personal_conn(&user.id).await?;
                brain::list_links_for_memory(&conn, memory_id).await?
            }
            BrainScope::Shared => {
                let conn = self.db.shared_conn(&user.org_id).await?;
                brain::list_links_for_memory(&conn, memory_id).await?
            }
        };
        let sconn = self.db.shared_conn(&user.org_id).await?;
        let mut visible = Vec::with_capacity(raw.len());
        for link in raw {
            if link.target_scope == BrainScope::Shared {
                if let Some(target) = brain::get_memory(&sconn, &link.target_memory_id).await?
                    && can_read_shared_memory(user, &target)
                {
                    visible.push(link);
                }
            } else {
                visible.push(link);
            }
        }
        Ok(visible)
    }

    pub async fn archive_memory(
        &self,
        user: &User,
        scope: BrainScope,
        memory_id: &str,
    ) -> AppResult<()> {
        match scope {
            BrainScope::Personal => {
                let conn = self.db.personal_conn(&user.id).await?;
                if !brain::archive_memory(&conn, memory_id).await? {
                    return Err(AppError::NotFound("personal memory not found".into()));
                }
            }
            BrainScope::Shared => {
                if !user.role.can_review_promotions() {
                    return Err(AppError::Forbidden(
                        "only admins or brain gardeners can archive shared memories".into(),
                    ));
                }
                let conn = self.db.shared_conn(&user.org_id).await?;
                if !brain::archive_memory(&conn, memory_id).await? {
                    return Err(AppError::NotFound("shared memory not found".into()));
                }
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Search, Read, List & Provenance History (strict isolation + ACL filtering)
    // -------------------------------------------------------------------------

    pub async fn get_memory(
        &self,
        user: &User,
        scope: Option<BrainScope>,
        memory_id: &str,
    ) -> AppResult<(Memory, Vec<Memory>)> {
        if scope != Some(BrainScope::Shared) {
            let pconn = self.db.personal_conn(&user.id).await?;
            if let Some(mem) = brain::get_memory(&pconn, memory_id).await? {
                let history = brain::get_provenance_history(&pconn, memory_id).await?;
                return Ok((mem, history));
            }
        }
        if scope != Some(BrainScope::Personal) {
            let sconn = self.db.shared_conn(&user.org_id).await?;
            if let Some(mem) = brain::get_memory(&sconn, memory_id).await? {
                if !can_read_shared_memory(user, &mem) {
                    // Do not leak existence of restricted shared memory
                    return Err(AppError::NotFound("memory not found".into()));
                }
                let history = brain::get_provenance_history(&sconn, memory_id)
                    .await?
                    .into_iter()
                    .filter(|m| can_read_shared_memory(user, m))
                    .collect();
                return Ok((mem, history));
            }
        }
        Err(AppError::NotFound("memory not found".into()))
    }

    pub async fn list_memories(
        &self,
        user: &User,
        scope: BrainScope,
        include_superseded: bool,
        kind: Option<MemoryKind>,
        tag: Option<&str>,
        limit: usize,
    ) -> AppResult<Vec<Memory>> {
        let limit = limit.clamp(1, 200);
        match scope {
            BrainScope::Personal => {
                let conn = self.db.personal_conn(&user.id).await?;
                brain::list_memories(&conn, include_superseded, kind, tag, limit).await
            }
            BrainScope::Shared => {
                let conn = self.db.shared_conn(&user.org_id).await?;
                let all = brain::list_memories(&conn, include_superseded, kind, tag, 500).await?;
                Ok(all
                    .into_iter()
                    .filter(|m| can_read_shared_memory(user, m))
                    .take(limit)
                    .collect())
            }
        }
    }

    pub async fn search_memories(
        &self,
        user: &User,
        query: &str,
        scope: Option<BrainScope>,
        include_superseded: bool,
        kind: Option<MemoryKind>,
        limit: usize,
    ) -> AppResult<Vec<SearchResultItem>> {
        self.search_memories_advanced(
            user,
            SearchOptions {
                query: query.to_string(),
                scope,
                kind,
                modalities: vec![],
                horizons: vec![],
                include_superseded,
                include_expired: false,
                as_of: None,
                limit,
            },
        )
        .await
    }

    /// Full SOTA retrieval pipeline: chunked hybrid FTS5 + BYOK vector search, bi-temporal `as_of` filtering,
    /// horizon decay, modality filtering, optional BYOK cross-encoder reranking, and MMR diversity.
    pub async fn search_memories_advanced(
        &self,
        user: &User,
        opts: SearchOptions,
    ) -> AppResult<Vec<SearchResultItem>> {
        let limit = opts.limit.clamp(1, 100);
        let as_of = opts.as_of.unwrap_or_else(Utc::now);
        let query_embedding = if !opts.query.trim().is_empty() {
            self.compute_embedding_best_effort(&user.org_id, &opts.query)
                .await
        } else {
            None
        };

        let candidate_limit = (limit * 3).max(24);
        let mut combined = Vec::new();

        if opts.scope != Some(BrainScope::Shared) {
            let pconn = self.db.personal_conn(&user.id).await?;
            let personal = brain::search_memories(
                &pconn,
                &opts.query,
                query_embedding.as_deref(),
                opts.include_superseded,
                opts.include_expired,
                as_of,
                opts.kind,
                &opts.modalities,
                &opts.horizons,
                candidate_limit,
            )
            .await?;
            combined.extend(personal);
        }

        if opts.scope != Some(BrainScope::Personal) {
            let sconn = self.db.shared_conn(&user.org_id).await?;
            let shared = brain::search_memories(
                &sconn,
                &opts.query,
                query_embedding.as_deref(),
                opts.include_superseded,
                opts.include_expired,
                as_of,
                opts.kind,
                &opts.modalities,
                &opts.horizons,
                candidate_limit * 2,
            )
            .await?;
            combined.extend(
                shared
                    .into_iter()
                    .filter(|item| can_read_shared_memory(user, &item.memory)),
            );
        }

        combined.sort_by(|a, b| b.score.total_cmp(&a.score));

        // Stage 3: Optional BYOK Cross-Encoder Reranking over top candidates
        if !opts.query.trim().is_empty() && !combined.is_empty() {
            if let Ok(meta_conn) = self.db.meta_conn()
                && let Ok(cfg) = meta::get_embedding_config(&meta_conn, &user.org_id).await
                && cfg.rerank_enabled
            {
                let top_n = combined.len().min(30);
                let docs: Vec<String> = combined[..top_n]
                    .iter()
                    .map(|item| {
                        let snip = item
                            .breakdown
                            .matched_snippet
                            .as_deref()
                            .unwrap_or(&item.memory.content);
                        format!("{}\n{}", item.memory.title, snip)
                    })
                    .collect();
                match self.reranker.rerank(&cfg, &opts.query, &docs).await {
                    Ok(Some(scores)) => {
                        for (idx, rel) in scores {
                            if let Some(item) = combined.get_mut(idx) {
                                item.breakdown.rerank = Some(rel);
                                // Fuse cross-encoder score with temporal freshness weight
                                item.score = rel * (0.40 + 0.60 * item.breakdown.temporal);
                                item.match_type = format!("{}+rerank", item.match_type);
                            }
                        }
                        combined.sort_by(|a, b| b.score.total_cmp(&a.score));
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "BYOK reranker failed; using RRF+temporal rank");
                    }
                    Ok(None) => {}
                }
            }
        }

        // Stage 4: MMR Diversity deduplication for top-K context quality
        let mut diversified: Vec<SearchResultItem> = if opts.query.trim().is_empty() {
            combined.into_iter().take(limit).collect()
        } else {
            apply_mmr_diversity(combined, limit, 0.80)
        };

        // Stage 5: Attach 1-hop automatically connected neighbor summaries (ACL-filtered)
        for item in &mut diversified {
            if let Ok(links) = self
                .get_memory_links(user, item.memory.scope, &item.memory.id)
                .await
            {
                item.linked_memories = links
                    .into_iter()
                    .take(4)
                    .map(|l| {
                        let (neighbor_id, neighbor_title) = if l.source_memory_id == item.memory.id {
                            (l.target_memory_id, l.target_title)
                        } else {
                            (l.source_memory_id, l.target_title)
                        };
                        LinkedNeighbor {
                            memory_id: neighbor_id,
                            scope: l.target_scope,
                            title: neighbor_title,
                            relation: l.relation,
                            confidence: l.confidence,
                            reason: l.reason,
                        }
                    })
                    .collect();
            }
        }
        Ok(diversified)
    }

    // -------------------------------------------------------------------------
    // The Promotion Gate (Personal -> Shared with Rules, Permissions, Provenance)
    // -------------------------------------------------------------------------

    fn rule_matches(
        rule: &PromotionRule,
        proposer: &User,
        kind: MemoryKind,
        tags: &[String],
        perms: &SourcePermissions,
    ) -> bool {
        if !rule.enabled {
            return false;
        }
        if !rule.match_kinds.is_empty() && !rule.match_kinds.contains(&kind) {
            return false;
        }
        if !rule.match_sensitivities.is_empty()
            && !rule.match_sensitivities.contains(&perms.sensitivity)
        {
            return false;
        }
        if !rule.match_roles.is_empty() && !rule.match_roles.contains(&proposer.role) {
            return false;
        }
        if !rule.match_tags_any.is_empty() {
            let has_match = rule.match_tags_any.iter().any(|rt| {
                tags.iter()
                    .any(|t| t.eq_ignore_ascii_case(rt.trim()))
            });
            if !has_match {
                return false;
            }
        }
        true
    }

    /// Propose promoting a memory from the caller's personal brain into the shared company brain.
    /// Evaluates deliberate Promotion Rules in priority order; defaults to `Pending` human review.
    pub async fn propose_promotion(
        &self,
        user: &User,
        input: ProposePromotionInput,
    ) -> AppResult<PromotionRequest> {
        let pconn = self.db.personal_conn(&user.id).await?;
        let personal = brain::get_memory(&pconn, &input.personal_memory_id)
            .await?
            .ok_or_else(|| {
                AppError::NotFound("personal memory not found in your personal brain".into())
            })?;

        let mut perms = personal.permissions.clone();
        if let Some(sens) = input.sensitivity {
            perms.sensitivity = sens;
        }
        if let Some(teams) = input.allowed_teams {
            perms.allowed_teams = teams
                .into_iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect();
        }
        if let Some(roles) = input.allowed_roles {
            perms.allowed_roles = roles;
        }
        if !perms.allowed_users.contains(&user.id) {
            perms.allowed_users.push(user.id.clone());
        }

        // Validate supersession target if specified
        if let Some(ref target_id) = input.supersedes_shared_id {
            let sconn = self.db.shared_conn(&user.org_id).await?;
            let target = brain::get_memory(&sconn, target_id)
                .await?
                .ok_or_else(|| {
                    AppError::NotFound(format!("shared memory `{target_id}` not found"))
                })?;
            if !can_read_shared_memory(user, &target) {
                return Err(AppError::Forbidden(
                    "cannot supersede a shared memory you do not have access to".into(),
                ));
            }
        }

        let meta_conn = self.db.meta_conn()?;
        let rules = meta::list_promotion_rules(&meta_conn, &user.org_id).await?;
        let matched = rules
            .into_iter()
            .find(|r| Self::rule_matches(r, user, personal.kind, &personal.tags, &perms));

        let now = Utc::now();
        let mut promo = PromotionRequest {
            id: format!("prm_{}", Uuid::new_v4().simple()),
            org_id: user.org_id.clone(),
            proposer_user_id: user.id.clone(),
            proposer_name: user.name.clone(),
            personal_memory_id: personal.id.clone(),
            title: personal.title.clone(),
            content: personal.content.clone(),
            blocks: personal.blocks.clone(),
            time_horizon: personal.time_horizon.clone(),
            kind: personal.kind,
            tags: personal.tags.clone(),
            permissions: perms,
            supersedes_shared_id: input.supersedes_shared_id,
            change_reason: input.change_reason.or(personal.provenance.change_reason),
            status: PromotionStatus::Pending,
            matched_rule_id: matched.as_ref().map(|r| r.id.clone()),
            reviewer_user_id: None,
            reviewer_name: None,
            review_note: None,
            promoted_shared_memory_id: None,
            created_at: now,
            reviewed_at: None,
        };

        match matched.as_ref().map(|r| r.action) {
            Some(RuleAction::Block) => {
                let rule = matched.as_ref().unwrap();
                promo.status = PromotionStatus::Blocked;
                promo.review_note = Some(format!("Blocked by rule `{}`: {}", rule.name, rule.description));
                promo.reviewed_at = Some(now);
                meta::insert_promotion(&meta_conn, &promo).await?;
                Ok(promo)
            }
            Some(RuleAction::AutoApprove) => {
                let rule = matched.as_ref().unwrap();
                let shared = self
                    .commit_promotion_to_shared(&promo, &user.id, &format!("rule:{}", rule.name))
                    .await?;
                promo.status = PromotionStatus::AutoApproved;
                promo.reviewer_user_id = Some(user.id.clone());
                promo.reviewer_name = Some(format!("Auto-rule: {}", rule.name));
                promo.review_note = Some(format!("Auto-promoted by rule `{}`", rule.name));
                promo.promoted_shared_memory_id = Some(shared.id);
                promo.reviewed_at = Some(now);
                meta::insert_promotion(&meta_conn, &promo).await?;
                Ok(promo)
            }
            Some(RuleAction::RequireReview) | None => {
                promo.status = PromotionStatus::Pending;
                meta::insert_promotion(&meta_conn, &promo).await?;
                Ok(promo)
            }
        }
    }

    async fn commit_promotion_to_shared(
        &self,
        promo: &PromotionRequest,
        approver_id: &str,
        approver_name: &str,
    ) -> AppResult<Memory> {
        let now = Utc::now();
        let shared_id = format!("shm_{}", Uuid::new_v4().simple());
        let emb_text = format!("{}\n{}\n{}", promo.title, promo.content, promo.tags.join(" "));
        let embedding = self.compute_embedding_best_effort(&promo.org_id, &emb_text).await;

        let mut modalities = Vec::new();
        for b in &promo.blocks {
            if !modalities.contains(&b.modality) {
                modalities.push(b.modality);
            }
        }
        if modalities.is_empty() {
            modalities.push(Modality::Text);
        }

        let mut shared_mem = Memory {
            id: shared_id.clone(),
            scope: BrainScope::Shared,
            title: promo.title.clone(),
            content: promo.content.clone(),
            blocks: promo.blocks.clone(),
            modalities,
            time_horizon: promo.time_horizon.clone(),
            kind: promo.kind,
            tags: promo.tags.clone(),
            status: MemoryStatus::Active,
            permissions: promo.permissions.clone(),
            provenance: Provenance {
                created_by_id: promo.proposer_user_id.clone(),
                created_by_name: promo.proposer_name.clone(),
                created_at: now,
                updated_at: now,
                source: promo.permissions.origin_source.clone(),
                promoted_from_memory_id: Some(promo.personal_memory_id.clone()),
                promoted_by_id: Some(approver_id.to_string()),
                promoted_by_name: Some(approver_name.to_string()),
                promoted_at: Some(now),
                supersedes_id: promo.supersedes_shared_id.clone(),
                superseded_by_id: None,
                change_reason: promo.change_reason.clone(),
            },
            has_embedding: embedding.is_some(),
        };

        let sconn = self.db.shared_conn(&promo.org_id).await?;

        // Copy any content-addressed media blobs (images, videos, audio, docs) from proposer's personal DB
        // into the isolated shared company DB so strict tenant isolation holds even if proposer's personal DB is deleted.
        let pconn = self.db.personal_conn(&promo.proposer_user_id).await?;
        for blk in &promo.blocks {
            if let Some(sha) = &blk.blob_sha256
                && let Some((mime, bytes)) = brain::get_blob(&pconn, sha).await?
            {
                brain::put_blob(&sconn, sha, &mime, &bytes).await?;
            }
        }

        let chunks = self.embed_chunks_best_effort(&promo.org_id, &shared_mem).await;
        if chunks.iter().any(|(_, e)| e.is_some()) {
            shared_mem.has_embedding = true;
        }
        brain::insert_memory(&sconn, &shared_mem, embedding.as_deref(), &chunks).await?;

        // Copy shared-target links from proposer's personal DB onto the newly promoted shared memory
        if let Ok(personal_links) = brain::list_links_for_memory(&pconn, &promo.personal_memory_id).await {
            for mut lnk in personal_links {
                if lnk.target_scope == BrainScope::Shared && lnk.source_memory_id == promo.personal_memory_id {
                    lnk.id = format!("lnk_{}", Uuid::new_v4().simple());
                    lnk.source_memory_id = shared_mem.id.clone();
                    let _ = brain::insert_link(&sconn, &lnk).await;
                }
            }
        }
        if let Some(ref old_id) = promo.supersedes_shared_id {
            brain::mark_superseded(&sconn, old_id, &shared_mem.id, now).await?;
        }
        Ok(shared_mem)
    }

    pub async fn list_promotions(
        &self,
        user: &User,
        status: Option<PromotionStatus>,
    ) -> AppResult<Vec<PromotionRequest>> {
        let conn = self.db.meta_conn()?;
        let proposer_filter = if user.role.can_review_promotions() {
            None
        } else {
            Some(user.id.as_str())
        };
        meta::list_promotions(&conn, &user.org_id, status, proposer_filter).await
    }

    pub async fn review_promotion(
        &self,
        reviewer: &User,
        promotion_id: &str,
        approve: bool,
        note: Option<String>,
    ) -> AppResult<(PromotionRequest, Option<Memory>)> {
        if !reviewer.role.can_review_promotions() {
            return Err(AppError::Forbidden(
                "only admins or brain gardeners can approve/reject promotions".into(),
            ));
        }
        let conn = self.db.meta_conn()?;
        let mut promo = meta::get_promotion(&conn, &reviewer.org_id, promotion_id)
            .await?
            .ok_or_else(|| AppError::NotFound("promotion request not found".into()))?;

        if promo.status != PromotionStatus::Pending {
            return Err(AppError::Conflict(format!(
                "promotion request is already `{}`",
                promo.status.as_str()
            )));
        }

        let now = Utc::now();
        if approve {
            let shared = self
                .commit_promotion_to_shared(&promo, &reviewer.id, &reviewer.name)
                .await?;
            meta::update_promotion_decision(
                &conn,
                &promo.id,
                PromotionStatus::Approved,
                &reviewer.id,
                &reviewer.name,
                note.as_deref(),
                Some(&shared.id),
                now,
            )
            .await?;
            promo.status = PromotionStatus::Approved;
            promo.reviewer_user_id = Some(reviewer.id.clone());
            promo.reviewer_name = Some(reviewer.name.clone());
            promo.review_note = note;
            promo.promoted_shared_memory_id = Some(shared.id.clone());
            promo.reviewed_at = Some(now);
            Ok((promo, Some(shared)))
        } else {
            meta::update_promotion_decision(
                &conn,
                &promo.id,
                PromotionStatus::Rejected,
                &reviewer.id,
                &reviewer.name,
                note.as_deref(),
                None,
                now,
            )
            .await?;
            promo.status = PromotionStatus::Rejected;
            promo.reviewer_user_id = Some(reviewer.id.clone());
            promo.reviewer_name = Some(reviewer.name.clone());
            promo.review_note = note;
            promo.reviewed_at = Some(now);
            Ok((promo, None))
        }
    }

    // -------------------------------------------------------------------------
    // Promotion Rules & BYOK Embedding Settings
    // -------------------------------------------------------------------------

    pub async fn list_rules(&self, user: &User) -> AppResult<Vec<PromotionRule>> {
        let conn = self.db.meta_conn()?;
        meta::list_promotion_rules(&conn, &user.org_id).await
    }

    pub async fn create_rule(
        &self,
        actor: &User,
        input: CreateRuleInput,
    ) -> AppResult<PromotionRule> {
        if !actor.role.is_admin() {
            return Err(AppError::Forbidden(
                "only admins can create promotion rules".into(),
            ));
        }
        if input.name.trim().is_empty() {
            return Err(AppError::BadRequest("rule name is required".into()));
        }
        let rule = PromotionRule {
            id: format!("rule_{}", Uuid::new_v4().simple()),
            org_id: actor.org_id.clone(),
            name: input.name.trim().to_string(),
            description: input.description.trim().to_string(),
            priority: input.priority,
            enabled: true,
            action: input.action,
            match_kinds: input.match_kinds,
            match_tags_any: input
                .match_tags_any
                .into_iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect(),
            match_sensitivities: input.match_sensitivities,
            match_roles: input.match_roles,
            created_at: Utc::now(),
        };
        let conn = self.db.meta_conn()?;
        meta::insert_promotion_rule(&conn, &rule).await?;
        Ok(rule)
    }

    pub async fn delete_rule(&self, actor: &User, rule_id: &str) -> AppResult<()> {
        if !actor.role.is_admin() {
            return Err(AppError::Forbidden(
                "only admins can delete promotion rules".into(),
            ));
        }
        let conn = self.db.meta_conn()?;
        if !meta::delete_promotion_rule(&conn, &actor.org_id, rule_id).await? {
            return Err(AppError::NotFound("promotion rule not found".into()));
        }
        Ok(())
    }

    pub async fn get_embedding_config(&self, user: &User) -> AppResult<EmbeddingConfig> {
        let conn = self.db.meta_conn()?;
        meta::get_embedding_config(&conn, &user.org_id).await
    }

    pub async fn update_embedding_config(
        &self,
        actor: &User,
        cfg: EmbeddingConfig,
    ) -> AppResult<EmbeddingConfig> {
        if !actor.role.is_admin() {
            return Err(AppError::Forbidden(
                "only admins can update BYOK embedding settings".into(),
            ));
        }
        let conn = self.db.meta_conn()?;
        meta::upsert_embedding_config(&conn, &actor.org_id, &cfg).await?;
        meta::get_embedding_config(&conn, &actor.org_id).await
    }

    // -------------------------------------------------------------------------
    // Status & GDPR (Export + Clean Isolated DB Deletion)
    // -------------------------------------------------------------------------

    pub async fn brain_status(&self, user: &User) -> AppResult<BrainStatus> {
        let meta_conn = self.db.meta_conn()?;
        let org = self.get_org(&user.org_id).await?;
        let pconn = self.db.personal_conn(&user.id).await?;
        let (personal_active_count, personal_total_count) = brain::count_memories(&pconn).await?;
        let shared_accessible = self
            .list_memories(user, BrainScope::Shared, false, None, None, 200)
            .await?;
        let pending_promotions_count = meta::count_pending_promotions(&meta_conn, &user.org_id).await?;
        let emb = meta::get_embedding_config(&meta_conn, &user.org_id).await?;

        Ok(BrainStatus {
            user: user.clone(),
            org,
            personal_active_count,
            personal_total_count,
            shared_accessible_count: shared_accessible.len(),
            pending_promotions_count,
            embeddings_enabled: emb.enabled,
        })
    }

    pub async fn gdpr_export(&self, user: &User, scope: BrainScope) -> AppResult<GdprExport> {
        match scope {
            BrainScope::Personal => {
                let conn = self.db.personal_conn(&user.id).await?;
                let memories = brain::list_all_memories(&conn).await?;
                Ok(GdprExport {
                    exported_at: Utc::now(),
                    scope,
                    owner_id: user.id.clone(),
                    org_id: user.org_id.clone(),
                    memory_count: memories.len(),
                    memories,
                })
            }
            BrainScope::Shared => {
                if !user.role.is_admin() {
                    return Err(AppError::Forbidden(
                        "only admins can export the full shared brain".into(),
                    ));
                }
                let conn = self.db.shared_conn(&user.org_id).await?;
                let memories = brain::list_all_memories(&conn).await?;
                Ok(GdprExport {
                    exported_at: Utc::now(),
                    scope,
                    owner_id: user.org_id.clone(),
                    org_id: user.org_id.clone(),
                    memory_count: memories.len(),
                    memories,
                })
            }
        }
    }

    /// Cleanly delete a user's isolated personal database (GDPR right to erasure).
    pub async fn gdpr_delete_personal(&self, actor: &User, target_user_id: Option<&str>) -> AppResult<()> {
        let uid = match target_user_id {
            Some(other) if other != actor.id => {
                if !actor.role.is_admin() {
                    return Err(AppError::Forbidden(
                        "only admins can delete another user's personal brain".into(),
                    ));
                }
                other
            }
            _ => &actor.id,
        };
        self.db.delete_tenant_db("personal", uid).await?;
        Ok(())
    }
}
