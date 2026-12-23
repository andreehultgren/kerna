use axum::{Json, Router, routing::post};
use kerna::{
    config::{Config, StorageMode},
    models::{
        BrainScope, CreateMemoryInput, DumpInput, EmbeddingConfig, LinkRelation, MemoryKind,
        MemoryStatus, PromotionStatus, SearchOptions, Sensitivity,
    },
    service::{KernaService, ProposePromotionInput},
};
use serde_json::{Value, json};
use tempfile::TempDir;

async fn test_svc() -> (TempDir, KernaService, kerna::models::User) {
    let dir = TempDir::new().unwrap();
    let cfg = Config {
        storage: StorageMode::Local {
            data_dir: dir.path().to_path_buf(),
        },
        bind_addr: "127.0.0.1:0".into(),
        allowed_hosts: vec![],
        default_org_name: "AutoConnect AB".into(),
        bootstrap_admin_email: "admin@auto.se".into(),
        bootstrap_admin_name: "Astrid".into(),
        bootstrap_token: None,
    };
    let svc = KernaService::new(&cfg).await.unwrap();
    let boot = svc.ensure_bootstrapped(&cfg).await.unwrap();
    (dir, svc, boot.admin)
}

#[tokio::test]
async fn dump_auto_enriches_links_and_supersedes_safely() {
    let (_dir, svc, admin) = test_svc().await;

    // 1. Raw zero-metadata dump of a policy with an expiry date
    let d1 = svc
        .dump_knowledge(
            &admin,
            DumpInput {
                raw_text: "# Stockholm Onboarding SLA\nKickoff call must happen within 5 days of contract signing. Policy expires 2027-06-30. #onboarding #sla".into(),
                blocks: vec![],
                source: Some("agent:claude".into()),
                auto_propose_shared: false,
            },
        )
        .await
        .unwrap();

    assert_eq!(d1.enrichment_mode, "heuristic");
    assert_eq!(d1.memory.title, "Stockholm Onboarding SLA");
    assert_eq!(d1.memory.kind, MemoryKind::Sop);
    assert!(d1.memory.time_horizon.valid_until.is_some());
    assert!(d1.memory.tags.contains(&"onboarding".to_string()));

    // 2. Dump a related note -> engine automatically connects them (`relates_to` / `elaborates`)
    let d2 = svc
        .dump_knowledge(
            &admin,
            DumpInput {
                raw_text: "Onboarding folder checklist for Stockholm clients: audit SharePoint permissions before kickoff call. #onboarding".into(),
                blocks: vec![],
                source: Some("agent:cursor".into()),
                auto_propose_shared: false,
            },
        )
        .await
        .unwrap();
    assert!(
        !d2.links_created.is_empty(),
        "engine must auto-link related onboarding docs"
    );
    assert!(
        d2.links_created
            .iter()
            .any(|l| l.target_memory_id == d1.memory.id)
    );

    // Searching returns 1-hop `linked_memories` automatically
    let search_hits = svc
        .search_memories_advanced(
            &admin,
            SearchOptions {
                query: "SharePoint permissions kickoff".into(),
                scope: Some(BrainScope::Personal),
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!search_hits.is_empty());
    assert!(
        !search_hits[0].linked_memories.is_empty(),
        "search results should surface 1-hop auto-connected neighbors"
    );

    // 3. Dump an updated version of the personal SLA -> auto-supersedes d1 in Personal Brain!
    let d3 = svc
        .dump_knowledge(
            &admin,
            DumpInput {
                raw_text: "# Stockholm Onboarding SLA\nUpdated SLA: kickoff call must now happen within 48 hours instead of 5 days. #onboarding #sla".into(),
                blocks: vec![],
                source: Some("agent:claude".into()),
                auto_propose_shared: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        d3.auto_superseded_personal_id.as_deref(),
        Some(d1.memory.id.as_str()),
        "personal update dump must automatically supersede old personal SLA"
    );
    let (old_d1, _) = svc
        .get_memory(&admin, Some(BrainScope::Personal), &d1.memory.id)
        .await
        .unwrap();
    assert_eq!(old_d1.status, MemoryStatus::Superseded);

    // 4. Shared Brain safety: seed a shared policy, then dump an update with `auto_propose_shared = true`.
    // Engine MUST NOT overwrite Shared Brain silently — it queues a Pending Promotion Gate request pre-wired to supersede!
    let seed = svc
        .remember_personal(
            &admin,
            CreateMemoryInput {
                title: "Refund Approval Limit".into(),
                content: "Support leads may approve refunds up to 5000 SEK without finance sign-off.".into(),
                blocks: vec![],
                time_horizon: None,
                kind: MemoryKind::Policy,
                tags: vec!["refunds".into(), "finance".into()],
                sensitivity: Sensitivity::Public,
                allowed_teams: vec![],
                allowed_roles: vec![],
                source: Some("finance".into()),
                supersedes_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();
    let p = svc
        .propose_promotion(
            &admin,
            ProposePromotionInput {
                personal_memory_id: seed.id,
                sensitivity: Some(Sensitivity::Public),
                allowed_teams: None,
                allowed_roles: None,
                supersedes_shared_id: None,
                change_reason: Some("initial".into()),
            },
        )
        .await
        .unwrap();
    let (_, shared_refund) = svc.review_promotion(&admin, &p.id, true, None).await.unwrap();
    let shared_refund = shared_refund.unwrap();

    let shared_update_dump = svc
        .dump_knowledge(
            &admin,
            DumpInput {
                raw_text: "# Refund Approval Limit\nUpdated policy: support leads may now approve refunds up to 12000 SEK without finance sign-off. #refunds #finance".into(),
                blocks: vec![],
                source: Some("agent:claude".into()),
                auto_propose_shared: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        shared_update_dump.suggested_shared_supersede_id.as_deref(),
        Some(shared_refund.id.as_str())
    );
    let promo = shared_update_dump
        .proposed_promotion
        .expect("should queue pending promotion");
    assert_eq!(promo.status, PromotionStatus::Pending);
    assert_eq!(
        promo.supersedes_shared_id.as_deref(),
        Some(shared_refund.id.as_str())
    );
    assert!(
        shared_update_dump
            .links_created
            .iter()
            .any(|l| l.target_memory_id == shared_refund.id && l.relation == LinkRelation::Supersedes)
    );

    // Shared memory is STILL Active (not overwritten silently before human review!)
    let (still_active, _) = svc
        .get_memory(&admin, Some(BrainScope::Shared), &shared_refund.id)
        .await
        .unwrap();
    assert_eq!(still_active.status, MemoryStatus::Active);
}

#[tokio::test]
async fn dump_uses_byok_llm_when_configured() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(_body): Json<Value>| async move {
            Json(json!({
                "choices": [{
                    "message": {
                        "content": serde_json::to_string(&json!({
                            "title": "EU Data Residency Commitment",
                            "kind": "decision",
                            "tags": ["gdpr", "eu", "infra"],
                            "sensitivity": "public",
                            "horizon": "strategic",
                            "valid_from": null,
                            "valid_until": "2028-12-31T23:59:59Z"
                        })).unwrap()
                    }
                }]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let (_dir, svc, admin) = test_svc().await;
    svc.update_embedding_config(
        &admin,
        EmbeddingConfig {
            enabled: false,
            provider: "openai".into(),
            base_url: String::new(),
            model: String::new(),
            api_key: None,
            rerank_enabled: false,
            rerank_url: String::new(),
            rerank_model: String::new(),
            rerank_api_key: None,
            llm_enabled: true,
            llm_url: format!("http://{addr}/v1/chat/completions"),
            llm_model: "mock-llm".into(),
            llm_api_key: Some("sk-test".into()),
        },
    )
    .await
    .unwrap();

    let res = svc
        .dump_knowledge(
            &admin,
            DumpInput {
                raw_text: "We told clients all data stays in Frankfurt through 2028.".into(),
                blocks: vec![],
                source: Some("agent:claude".into()),
                auto_propose_shared: false,
            },
        )
        .await
        .unwrap();

    assert_eq!(res.enrichment_mode, "byok_llm");
    assert_eq!(res.memory.title, "EU Data Residency Commitment");
    assert_eq!(res.memory.kind, MemoryKind::Decision);
    assert!(res.memory.tags.contains(&"gdpr".to_string()));
    assert!(res.memory.time_horizon.valid_until.is_some());

    handle.abort();
}
