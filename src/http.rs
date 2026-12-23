use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::{Any, CorsLayer};

use crate::{
    error::{AppError, AppResult},
    mcp::build_streamable_http_service,
    models::{
        BrainScope, CreateMemoryInput, DumpInput, EmbeddingConfig, HorizonClass, MemoryKind,
        Modality, PromotionStatus, Role, SearchOptions, User,
    },
    service::{CreateRuleInput, KernaService, ProposePromotionInput},
};

const INDEX_HTML: &str = include_str!("ui/index.html");

#[derive(Clone)]
pub struct HttpState {
    pub service: KernaService,
}

pub fn build_router(service: KernaService, allowed_hosts: Vec<String>) -> Router {
    build_router_with_options(service, allowed_hosts, true)
}

pub fn build_router_with_options(
    service: KernaService,
    allowed_hosts: Vec<String>,
    enable_ui: bool,
) -> Router {
    let state = HttpState {
        service: service.clone(),
    };
    let mcp_service = build_streamable_http_service(service, allowed_hosts);

    let api_routes = Router::new()
        .route("/status", get(api_status))
        .route("/me/password", post(api_set_password))
        .route("/memories/personal", get(api_list_personal).post(api_create_personal))
        .route("/memories/dump", post(api_dump_knowledge))
        .route("/memories/personal/{id}", delete(api_delete_personal))
        .route("/memories/shared", get(api_list_shared))
        .route("/memories/search", get(api_search))
        .route("/memories/{id}", get(api_get_memory))
        .route("/memories/{scope}/{id}/archive", post(api_archive_memory))
        .route("/blobs/{scope}/{sha256}", get(api_get_blob))
        .route("/promotions", get(api_list_promotions).post(api_propose_promotion))
        .route("/promotions/{id}/review", post(api_review_promotion))
        .route("/rules", get(api_list_rules).post(api_create_rule))
        .route("/rules/{id}", delete(api_delete_rule))
        .route("/users", get(api_list_users).post(api_create_user))
        .route("/users/{id}", put(api_update_user))
        .route("/users/{id}/invite", post(api_create_invite))
        .route("/tokens", get(api_list_tokens).post(api_create_token))
        .route("/tokens/{id}", delete(api_revoke_token))
        .route("/settings/embeddings", get(api_get_embeddings).put(api_update_embeddings))
        .route("/gdpr/export/{scope}", get(api_gdpr_export))
        .route("/gdpr/personal", delete(api_gdpr_delete_personal))
        .layer(middleware::from_fn_with_state(state.clone(), require_bearer_auth));

    let mcp_route = Router::new()
        .fallback_service(mcp_service)
        .layer(middleware::from_fn_with_state(state.clone(), require_bearer_auth));

    let public_auth_routes = Router::new()
        .route("/login", post(api_auth_login))
        .route("/signup", post(api_auth_signup))
        .route("/demo", post(api_auth_demo))
        .route("/invite/{token}", get(api_auth_inspect_invite))
        .route("/accept-invite", post(api_auth_accept_invite));

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let mut router = Router::new().route("/healthz", get(healthz));
    if enable_ui {
        router = router.route("/", get(ui_index));
    }
    router
        .nest("/api/auth", public_auth_routes)
        .nest("/api", api_routes)
        .nest("/mcp", mcp_route)
        .layer(cors)
        .with_state(state)
}

async fn ui_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn healthz() -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "service": "kerna",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Deserialize)]
struct LoginBody {
    email: String,
    password: String,
}

async fn api_auth_login(
    State(state): State<HttpState>,
    Json(body): Json<LoginBody>,
) -> AppResult<impl IntoResponse> {
    let (user, token) = state
        .service
        .login_with_password(&body.email, &body.password)
        .await?;
    Ok(Json(json!({ "user": user, "api_token": token })))
}

#[derive(Deserialize)]
struct SignupBody {
    org_name: String,
    name: String,
    email: String,
    password: String,
}

async fn api_auth_signup(
    State(state): State<HttpState>,
    Json(body): Json<SignupBody>,
) -> AppResult<impl IntoResponse> {
    let (org, user, token) = state
        .service
        .signup_workspace(body.org_name, body.name, body.email, body.password)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "org": org, "user": user, "api_token": token })),
    ))
}

async fn api_auth_demo(State(state): State<HttpState>) -> AppResult<impl IntoResponse> {
    let (org, user, token) = state.service.create_demo_workspace().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "org": org, "user": user, "api_token": token })),
    ))
}

async fn api_auth_inspect_invite(
    State(state): State<HttpState>,
    Path(token): Path<String>,
) -> AppResult<impl IntoResponse> {
    let preview = state.service.inspect_invite(&token).await?;
    Ok(Json(preview))
}

#[derive(Deserialize)]
struct AcceptInviteBody {
    invite_token: String,
    password: String,
}

async fn api_auth_accept_invite(
    State(state): State<HttpState>,
    Json(body): Json<AcceptInviteBody>,
) -> AppResult<impl IntoResponse> {
    let (user, token) = state
        .service
        .accept_invite(&body.invite_token, &body.password)
        .await?;
    Ok(Json(json!({ "user": user, "api_token": token })))
}

#[derive(Deserialize)]
struct SetPasswordBody {
    password: String,
}

async fn api_set_password(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(body): Json<SetPasswordBody>,
) -> AppResult<impl IntoResponse> {
    state.service.set_password(&ext.0, &body.password).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_create_invite(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(id): Path<String>,
) -> AppResult<impl IntoResponse> {
    let invite_token = state.service.create_invite(&ext.0, &id).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "invite_token": invite_token })),
    ))
}

fn extract_bearer(req: &Request) -> Option<String> {
    if let Some(auth) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))
    {
        return Some(token.trim().to_string());
    }
    if let Some(tok) = req
        .headers()
        .get("x-kerna-token")
        .and_then(|v| v.to_str().ok())
    {
        return Some(tok.trim().to_string());
    }
    None
}

async fn require_bearer_auth(
    State(state): State<HttpState>,
    mut req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let token = extract_bearer(&req).ok_or_else(|| {
        AppError::Unauthorized("missing Authorization: Bearer <token> header".into())
    })?;
    let user = state.service.authenticate_token(&token).await?;
    req.extensions_mut().insert(user);
    Ok(next.run(req).await)
}

fn current_user(req_ext: &axum::http::Extensions) -> AppResult<User> {
    req_ext
        .get::<User>()
        .cloned()
        .ok_or_else(|| AppError::Unauthorized("missing user identity".into()))
}

async fn api_status(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
) -> AppResult<impl IntoResponse> {
    let status = state.service.brain_status(&ext.0).await?;
    Ok(Json(status))
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    include_superseded: bool,
    kind: Option<MemoryKind>,
    tag: Option<String>,
    #[serde(default = "default_limit_50")]
    limit: usize,
}

fn default_limit_50() -> usize {
    50
}

async fn api_list_personal(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Query(q): Query<ListQuery>,
) -> AppResult<impl IntoResponse> {
    let memories = state
        .service
        .list_memories(
            &ext.0,
            BrainScope::Personal,
            q.include_superseded,
            q.kind,
            q.tag.as_deref(),
            q.limit,
        )
        .await?;
    Ok(Json(json!({ "memories": memories })))
}

async fn api_create_personal(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(input): Json<CreateMemoryInput>,
) -> AppResult<impl IntoResponse> {
    let mem = state.service.remember_personal(&ext.0, input).await?;
    Ok((StatusCode::CREATED, Json(json!({ "memory": mem }))))
}

async fn api_dump_knowledge(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(input): Json<DumpInput>,
) -> AppResult<impl IntoResponse> {
    let result = state.service.dump_knowledge(&ext.0, input).await?;
    Ok((StatusCode::CREATED, Json(result)))
}

async fn api_delete_personal(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(id): Path<String>,
) -> AppResult<impl IntoResponse> {
    state.service.delete_personal_memory(&ext.0, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_list_shared(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Query(q): Query<ListQuery>,
) -> AppResult<impl IntoResponse> {
    let memories = state
        .service
        .list_memories(
            &ext.0,
            BrainScope::Shared,
            q.include_superseded,
            q.kind,
            q.tag.as_deref(),
            q.limit,
        )
        .await?;
    Ok(Json(json!({ "memories": memories })))
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    scope: Option<BrainScope>,
    kind: Option<MemoryKind>,
    /// Comma-separated modalities (e.g. image,video,text)
    modality: Option<String>,
    /// Comma-separated horizons (e.g. evergreen,strategic)
    horizon: Option<String>,
    /// Optional RFC3339 point-in-time timestamp (`as_of`)
    as_of: Option<DateTime<Utc>>,
    #[serde(default)]
    include_expired: bool,
    #[serde(default)]
    include_superseded: bool,
    #[serde(default = "default_limit_25")]
    limit: usize,
}

fn default_limit_25() -> usize {
    25
}

async fn api_search(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Query(q): Query<SearchQuery>,
) -> AppResult<impl IntoResponse> {
    let modalities: Vec<Modality> = q
        .modality
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter_map(Modality::parse)
        .collect();
    let horizons: Vec<HorizonClass> = q
        .horizon
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter_map(HorizonClass::parse)
        .collect();
    let results = state
        .service
        .search_memories_advanced(
            &ext.0,
            SearchOptions {
                query: q.q,
                scope: q.scope,
                kind: q.kind,
                modalities,
                horizons,
                include_superseded: q.include_superseded,
                include_expired: q.include_expired,
                as_of: q.as_of,
                limit: q.limit,
            },
        )
        .await?;
    Ok(Json(json!({ "results": results })))
}

async fn api_get_blob(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path((scope_s, sha256)): Path<(String, String)>,
) -> AppResult<impl IntoResponse> {
    let scope = BrainScope::parse(&scope_s)
        .ok_or_else(|| AppError::BadRequest("scope must be personal or shared".into()))?;
    let (mime, bytes) = state.service.get_blob(&ext.0, scope, &sha256).await?;
    Ok(([(header::CONTENT_TYPE, mime)], bytes))
}

#[derive(Deserialize)]
struct ScopeHint {
    scope: Option<BrainScope>,
}

async fn api_get_memory(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(id): Path<String>,
    Query(hint): Query<ScopeHint>,
) -> AppResult<impl IntoResponse> {
    let (memory, history) = state.service.get_memory(&ext.0, hint.scope, &id).await?;
    let links = state
        .service
        .get_memory_links(&ext.0, memory.scope, &memory.id)
        .await
        .unwrap_or_default();
    Ok(Json(json!({ "memory": memory, "history": history, "links": links })))
}

async fn api_archive_memory(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path((scope_s, id)): Path<(String, String)>,
) -> AppResult<impl IntoResponse> {
    let scope = BrainScope::parse(&scope_s)
        .ok_or_else(|| AppError::BadRequest("scope must be personal or shared".into()))?;
    state.service.archive_memory(&ext.0, scope, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PromoListQuery {
    status: Option<PromotionStatus>,
}

async fn api_list_promotions(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Query(q): Query<PromoListQuery>,
) -> AppResult<impl IntoResponse> {
    let promotions = state.service.list_promotions(&ext.0, q.status).await?;
    Ok(Json(json!({ "promotions": promotions })))
}

async fn api_propose_promotion(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(input): Json<ProposePromotionInput>,
) -> AppResult<impl IntoResponse> {
    let promo = state.service.propose_promotion(&ext.0, input).await?;
    Ok((StatusCode::CREATED, Json(json!({ "promotion": promo }))))
}

#[derive(Deserialize)]
struct ReviewBody {
    approve: bool,
    note: Option<String>,
}

async fn api_review_promotion(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(id): Path<String>,
    Json(body): Json<ReviewBody>,
) -> AppResult<impl IntoResponse> {
    let (promo, shared) = state
        .service
        .review_promotion(&ext.0, &id, body.approve, body.note)
        .await?;
    Ok(Json(json!({
        "promotion": promo,
        "shared_memory": shared,
    })))
}

async fn api_list_rules(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
) -> AppResult<impl IntoResponse> {
    let rules = state.service.list_rules(&ext.0).await?;
    Ok(Json(json!({ "rules": rules })))
}

async fn api_create_rule(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(input): Json<CreateRuleInput>,
) -> AppResult<impl IntoResponse> {
    let rule = state.service.create_rule(&ext.0, input).await?;
    Ok((StatusCode::CREATED, Json(json!({ "rule": rule }))))
}

async fn api_delete_rule(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(id): Path<String>,
) -> AppResult<impl IntoResponse> {
    state.service.delete_rule(&ext.0, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_list_users(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
) -> AppResult<impl IntoResponse> {
    let users = state.service.list_users(&ext.0).await?;
    Ok(Json(json!({ "users": users })))
}

#[derive(Deserialize)]
struct CreateUserBody {
    email: String,
    name: String,
    role: Role,
    #[serde(default)]
    teams: Vec<String>,
}

async fn api_create_user(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(body): Json<CreateUserBody>,
) -> AppResult<impl IntoResponse> {
    let (user, token) = state
        .service
        .create_user(&ext.0, body.email, body.name, body.role, body.teams)
        .await?;
    let invite_token = state.service.create_invite(&ext.0, &user.id).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "user": user, "api_token": token, "invite_token": invite_token })),
    ))
}

#[derive(Deserialize)]
struct UpdateUserBody {
    role: Role,
    teams: Vec<String>,
}

async fn api_update_user(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(id): Path<String>,
    Json(body): Json<UpdateUserBody>,
) -> AppResult<impl IntoResponse> {
    let user = state
        .service
        .update_user(&ext.0, &id, body.role, body.teams)
        .await?;
    Ok(Json(json!({ "user": user })))
}

async fn api_list_tokens(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
) -> AppResult<impl IntoResponse> {
    let tokens = state.service.list_tokens(&ext.0).await?;
    Ok(Json(json!({ "tokens": tokens })))
}

#[derive(Deserialize)]
struct CreateTokenBody {
    #[serde(default)]
    label: String,
    user_id: Option<String>,
}

async fn api_create_token(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(body): Json<CreateTokenBody>,
) -> AppResult<impl IntoResponse> {
    let (info, raw) = state
        .service
        .create_token(&ext.0, body.user_id.as_deref(), body.label)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "token": info, "api_token": raw })),
    ))
}

async fn api_revoke_token(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(id): Path<String>,
) -> AppResult<impl IntoResponse> {
    state.service.revoke_token(&ext.0, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_get_embeddings(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
) -> AppResult<impl IntoResponse> {
    let cfg = state.service.get_embedding_config(&ext.0).await?;
    Ok(Json(cfg.redacted()))
}

async fn api_update_embeddings(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Json(cfg): Json<EmbeddingConfig>,
) -> AppResult<impl IntoResponse> {
    let saved = state.service.update_embedding_config(&ext.0, cfg).await?;
    Ok(Json(saved.redacted()))
}

async fn api_gdpr_export(
    State(state): State<HttpState>,
    ext: axum::Extension<User>,
    Path(scope_s): Path<String>,
) -> AppResult<impl IntoResponse> {
    let scope = BrainScope::parse(&scope_s)
        .ok_or_else(|| AppError::BadRequest("scope must be personal or shared".into()))?;
    let export = state.service.gdpr_export(&ext.0, scope).await?;
    Ok(Json(export))
}

async fn api_gdpr_delete_personal(
    State(state): State<HttpState>,
    req: Request,
) -> AppResult<impl IntoResponse> {
    let user = current_user(req.extensions())?;
    state.service.gdpr_delete_personal(&user, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
