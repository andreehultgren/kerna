use base64::Engine;
use chrono::{Duration, Utc};
use kerna::{
    config::{Config, StorageMode},
    http::build_router,
    models::{
        BrainScope, CreateMemoryInput, HorizonClass, MediaBlockInput, MemoryKind, MemoryStatus,
        Modality, PromotionStatus, Role, RuleAction, SearchOptions, Sensitivity, TemporalStatus,
        TimeHorizonInput,
    },
    service::{CreateRuleInput, KernaService, ProposePromotionInput},
};
use serde_json::{Value, json};
use tempfile::TempDir;

async fn test_service() -> (TempDir, Config, KernaService, kerna::service::BootstrapResult) {
    let dir = TempDir::new().expect("tempdir");
    let cfg = Config {
        storage: StorageMode::Local {
            data_dir: dir.path().to_path_buf(),
        },
        bind_addr: "127.0.0.1:0".into(),
        allowed_hosts: vec![],
        default_org_name: "Nordic Ops AB".into(),
        bootstrap_admin_email: "ceo@nordicops.se".into(),
        bootstrap_admin_name: "Astrid".into(),
        bootstrap_token: None,
    };
    let svc = KernaService::new(&cfg).await.expect("service");
    let boot = svc.ensure_bootstrapped(&cfg).await.expect("bootstrap");
    (dir, cfg, svc, boot)
}

#[tokio::test]
async fn isolated_personal_brains_and_promotion_gate_with_permissions() {
    let (dir, _cfg, svc, boot) = test_service().await;
    let admin = boot.admin;

    // Create users across teams & roles
    let (hr_lead, _) = svc
        .create_user(
            &admin,
            "hr@nordicops.se".into(),
            "Maja HR".into(),
            Role::Member,
            vec!["hr".into()],
        )
        .await
        .unwrap();
    let (sales_rep, _) = svc
        .create_user(
            &admin,
            "sales@nordicops.se".into(),
            "Erik Sales".into(),
            Role::Member,
            vec!["sales".into()],
        )
        .await
        .unwrap();
    let (intern, _) = svc
        .create_user(
            &admin,
            "intern@nordicops.se".into(),
            "Leo Intern".into(),
            Role::Intern,
            vec!["engineering".into(), "hr".into()],
        )
        .await
        .unwrap();
    let (gardener, _) = svc
        .create_user(
            &admin,
            "gardener@nordicops.se".into(),
            "Sara Gardener".into(),
            Role::Gardener,
            vec!["ops".into()],
        )
        .await
        .unwrap();

    // Verify physical per-tenant DB isolation on disk
    let tenants_dir = dir.path().join("tenants");
    assert!(tenants_dir.join(format!("personal_{}.db", hr_lead.id)).exists());
    assert!(tenants_dir.join(format!("personal_{}.db", sales_rep.id)).exists());
    assert!(tenants_dir.join(format!("shared_{}.db", boot.org.id)).exists());

    // 1. Personal brain isolation: Erik cannot see Maja's personal memory
    let hr_note = svc
        .remember_personal(
            &hr_lead,
            CreateMemoryInput {
                title: "Q4 Hiring Freeze Guidelines".into(),
                content: "Only critical backfills approved by HR and CEO.".into(),
                blocks: vec![],
                time_horizon: None,
                kind: MemoryKind::Policy,
                tags: vec!["hiring".into()],
                sensitivity: Sensitivity::Restricted,
                allowed_teams: vec!["hr".into()],
                allowed_roles: vec![],
                source: Some("hr-meeting".into()),
                supersedes_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();

    assert!(
        svc.get_memory(&sales_rep, None, &hr_note.id).await.is_err(),
        "personal memory must never leak to another user"
    );

    // 2. Default hard-block rule prevents `salary` tagged memory from ever entering shared brain
    let salary_mem = svc
        .remember_personal(
            &hr_lead,
            CreateMemoryInput {
                title: "2026 Compensation Bands".into(),
                content: "Senior eng 65k SEK/mo".into(),
                blocks: vec![],
                time_horizon: None,
                kind: MemoryKind::Note,
                tags: vec!["salary".into()],
                sensitivity: Sensitivity::Restricted,
                allowed_teams: vec!["hr".into()],
                allowed_roles: vec![],
                source: Some("manual".into()),
                supersedes_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();
    let blocked = svc
        .propose_promotion(
            &hr_lead,
            ProposePromotionInput {
                personal_memory_id: salary_mem.id.clone(),
                sensitivity: None,
                allowed_teams: None,
                allowed_roles: None,
                supersedes_shared_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(blocked.status, PromotionStatus::Blocked);
    assert!(blocked.promoted_shared_memory_id.is_none());

    // 3. Restricted HR policy enters Pending queue (human click required)
    let promo_hr = svc
        .propose_promotion(
            &hr_lead,
            ProposePromotionInput {
                personal_memory_id: hr_note.id.clone(),
                sensitivity: Some(Sensitivity::Restricted),
                allowed_teams: Some(vec!["hr".into()]),
                allowed_roles: None,
                supersedes_shared_id: None,
                change_reason: Some("Share with HR team".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(promo_hr.status, PromotionStatus::Pending);

    // Non-reviewer cannot approve
    assert!(
        svc.review_promotion(&sales_rep, &promo_hr.id, true, None)
            .await
            .is_err()
    );

    // Gardener approves promotion -> lands in shared brain with preserved source permissions
    let (approved, shared_hr) = svc
        .review_promotion(&gardener, &promo_hr.id, true, Some("Verified with HR".into()))
        .await
        .unwrap();
    assert_eq!(approved.status, PromotionStatus::Approved);
    let shared_hr = shared_hr.expect("shared memory created");
    assert_eq!(shared_hr.scope, BrainScope::Shared);
    assert_eq!(shared_hr.permissions.sensitivity, Sensitivity::Restricted);
    assert_eq!(shared_hr.provenance.promoted_from_memory_id.as_deref(), Some(hr_note.id.as_str()));
    assert_eq!(shared_hr.provenance.promoted_by_id.as_deref(), Some(gardener.id.as_str()));

    // 4. Cross-team & Intern leak prevention:
    // Intern (even though in `hr` team!) must NEVER see Restricted HR memory
    let intern_hits = svc
        .search_memories(&intern, "Hiring Freeze", Some(BrainScope::Shared), false, None, 10)
        .await
        .unwrap();
    assert!(intern_hits.is_empty(), "intern must never see restricted memory");
    assert!(svc.get_memory(&intern, Some(BrainScope::Shared), &shared_hr.id).await.is_err());

    // Sales rep must NOT see HR restricted memory
    assert!(svc.get_memory(&sales_rep, Some(BrainScope::Shared), &shared_hr.id).await.is_err());

    // Admin outside `hr` team must NOT see HR restricted memory either
    assert!(svc.get_memory(&admin, Some(BrainScope::Shared), &shared_hr.id).await.is_err());

    // HR member CAN search and read it
    let hr_hits = svc
        .search_memories(&hr_lead, "Hiring Freeze", Some(BrainScope::Shared), false, None, 10)
        .await
        .unwrap();
    assert_eq!(hr_hits.len(), 1);
    assert_eq!(hr_hits[0].memory.id, shared_hr.id);

    // 5. Explicit auto-approve rule + supersession provenance chain ("why things changed")
    svc.create_rule(
        &admin,
        CreateRuleInput {
            name: "Auto-promote public SOPs by admins".into(),
            description: "Admins can publish public SOPs directly".into(),
            priority: 30,
            action: RuleAction::AutoApprove,
            match_kinds: vec![MemoryKind::Sop],
            match_tags_any: vec![],
            match_sensitivities: vec![Sensitivity::Public],
            match_roles: vec![Role::Admin],
        },
    )
    .await
    .unwrap();

    let sop_v1_personal = svc
        .remember_personal(
            &admin,
            CreateMemoryInput {
                title: "Customer Onboarding SOP".into(),
                content: "Kickoff call within 5 business days.".into(),
                blocks: vec![],
                time_horizon: None,
                kind: MemoryKind::Sop,
                tags: vec!["onboarding".into()],
                sensitivity: Sensitivity::Public,
                allowed_teams: vec![],
                allowed_roles: vec![],
                source: Some("handbook".into()),
                supersedes_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();
    let promo_v1 = svc
        .propose_promotion(
            &admin,
            ProposePromotionInput {
                personal_memory_id: sop_v1_personal.id.clone(),
                sensitivity: Some(Sensitivity::Public),
                allowed_teams: None,
                allowed_roles: None,
                supersedes_shared_id: None,
                change_reason: Some("Initial SOP".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(promo_v1.status, PromotionStatus::AutoApproved);
    let shared_v1_id = promo_v1.promoted_shared_memory_id.unwrap();

    // Intern CAN read Public SOP
    let intern_sop = svc
        .search_memories(&intern, "Onboarding SOP", Some(BrainScope::Shared), false, None, 10)
        .await
        .unwrap();
    assert_eq!(intern_sop.len(), 1);

    // Now supersede shared SOP v1 with v2 and record why it changed
    let sop_v2_personal = svc
        .remember_personal(
            &admin,
            CreateMemoryInput {
                title: "Customer Onboarding SOP".into(),
                content: "Kickoff call within 48 hours of contract signature.".into(),
                blocks: vec![],
                time_horizon: None,
                kind: MemoryKind::Sop,
                tags: vec!["onboarding".into()],
                sensitivity: Sensitivity::Public,
                allowed_teams: vec![],
                allowed_roles: vec![],
                source: Some("handbook".into()),
                supersedes_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();
    let promo_v2 = svc
        .propose_promotion(
            &admin,
            ProposePromotionInput {
                personal_memory_id: sop_v2_personal.id.clone(),
                sensitivity: Some(Sensitivity::Public),
                allowed_teams: None,
                allowed_roles: None,
                supersedes_shared_id: Some(shared_v1_id.clone()),
                change_reason: Some("Cut SLA from 5 days to 48h after Q3 churn review".into()),
            },
        )
        .await
        .unwrap();
    let shared_v2_id = promo_v2.promoted_shared_memory_id.unwrap();

    // Default search returns ONLY the active v2 SOP (not stale v1)
    let active_search = svc
        .search_memories(&intern, "Onboarding SOP", Some(BrainScope::Shared), false, None, 10)
        .await
        .unwrap();
    assert_eq!(active_search.len(), 1);
    assert_eq!(active_search[0].memory.id, shared_v2_id);

    // Provenance history returns v1 -> v2 with exact change_reason
    let (current, history) = svc
        .get_memory(&intern, Some(BrainScope::Shared), &shared_v2_id)
        .await
        .unwrap();
    assert_eq!(current.status, MemoryStatus::Active);
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].id, shared_v1_id);
    assert_eq!(history[0].status, MemoryStatus::Superseded);
    assert_eq!(history[1].id, shared_v2_id);
    assert_eq!(
        history[1].provenance.change_reason.as_deref(),
        Some("Cut SLA from 5 days to 48h after Q3 churn review")
    );

    // 6. GDPR export & clean physical DB deletion
    let export = svc.gdpr_export(&hr_lead, BrainScope::Personal).await.unwrap();
    assert_eq!(export.memory_count, 2);
    let hr_db_path = tenants_dir.join(format!("personal_{}.db", hr_lead.id));
    assert!(hr_db_path.exists());
    svc.gdpr_delete_personal(&hr_lead, None).await.unwrap();
    assert!(!hr_db_path.exists(), "GDPR deletion must remove isolated personal DB file");
}

#[tokio::test]
async fn http_api_and_stateless_streamable_http_mcp_end_to_end() {
    let (_dir, _cfg, svc, boot) = test_service().await;
    let token = boot.bootstrap_token.expect("bootstrap token");

    let app = build_router(svc, vec![]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Health & Embedded Web UI
    let health: Value = client
        .get(format!("{base}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "kerna");

    let html = client
        .get(format!("{base}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("Kerna — Shared Brain, Personal Brain"));
    assert!(html.contains("Try Interactive Demo"));

    // 1b. Self-serve signup, login, invite link onboarding, and one-click demo sandbox
    let signup_resp: Value = client
        .post(format!("{base}/api/auth/signup"))
        .json(&json!({
            "org_name": "Klara Studio AB",
            "name": "Klara",
            "email": "klara@studio.se",
            "password": "super-secret-password"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let klara_token = signup_resp["api_token"].as_str().expect("signup token").to_string();

    let login_resp: Value = client
        .post(format!("{base}/api/auth/login"))
        .json(&json!({
            "email": "klara@studio.se",
            "password": "super-secret-password"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(login_resp["user"]["email"], "klara@studio.se");

    // Admin creates employee -> receives invite link token -> employee accepts invite and logs in
    let created_emp: Value = client
        .post(format!("{base}/api/users"))
        .bearer_auth(&klara_token)
        .json(&json!({
            "email": "johan@studio.se",
            "name": "Johan",
            "role": "member",
            "teams": ["design"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv_tok = created_emp["invite_token"].as_str().expect("invite token");
    let preview: Value = client
        .get(format!("{base}/api/auth/invite/{inv_tok}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preview["org_name"], "Klara Studio AB");
    assert_eq!(preview["email"], "johan@studio.se");

    let accepted: Value = client
        .post(format!("{base}/api/auth/accept-invite"))
        .json(&json!({
            "invite_token": inv_tok,
            "password": "johan-password-123"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["user"]["email"], "johan@studio.se");

    // One-click isolated demo workspace
    let demo: Value = client
        .post(format!("{base}/api/auth/demo"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let demo_tok = demo["api_token"].as_str().expect("demo token");
    let demo_status: Value = client
        .get(format!("{base}/api/status"))
        .bearer_auth(demo_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(demo_status["pending_promotions_count"], 1);
    assert!(demo_status["personal_active_count"].as_u64().unwrap() >= 3);
    assert!(demo_status["shared_accessible_count"].as_u64().unwrap() >= 1);

    // 2. Unauthenticated request rejected with 401
    let unauth = client
        .get(format!("{base}/api/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // 3. Authenticated REST API check
    let status: Value = client
        .get(format!("{base}/api/status"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["org"]["name"], "Nordic Ops AB");

    // 4. Stateless Streamable HTTP MCP: initialize -> tools/list -> tools/call (remember_personal + search_memory)
    let mcp_headers = |req: reqwest::RequestBuilder| {
        req.bearer_auth(&token)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
    };

    let init_resp: Value = mcp_headers(client.post(format!("{base}/mcp")))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "kerna-test", "version": "0.1.0" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "kerna");

    let list_resp: Value = mcp_headers(client.post(format!("{base}/mcp")))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tool_names: Vec<&str> = list_resp["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"remember_personal"));
    assert!(tool_names.contains(&"search_memory"));
    assert!(tool_names.contains(&"propose_promotion"));
    assert!(tool_names.contains(&"review_promotion"));
    assert!(tool_names.contains(&"get_memory"));

    // Call `remember_personal` over MCP
    let save_resp: Value = mcp_headers(client.post(format!("{base}/mcp")))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "remember_personal",
                "arguments": {
                    "title": "Fly.io Stockholm Region",
                    "content": "Primary deployment region is arn (Stockholm).",
                    "kind": "decision",
                    "tags": ["infra", "flyio"],
                    "sensitivity": "public"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let save_text = save_resp["result"]["content"][0]["text"]
        .as_str()
        .expect("tool text");
    let saved_json: Value = serde_json::from_str(save_text).unwrap();
    assert_eq!(saved_json["memory"]["title"], "Fly.io Stockholm Region");

    // Call `search_memory` over MCP
    let search_resp: Value = mcp_headers(client.post(format!("{base}/mcp")))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "search_memory",
                "arguments": {
                    "query": "Stockholm",
                    "scope": "personal"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let search_text = search_resp["result"]["content"][0]["text"]
        .as_str()
        .expect("search text");
    let search_json: Value = serde_json::from_str(search_text).unwrap();
    assert_eq!(search_json["count"], 1);
    assert_eq!(
        search_json["results"][0]["memory"]["title"],
        "Fly.io Stockholm Region"
    );

    server_task.abort();
}

#[tokio::test]
async fn unified_multimodal_storage_bitemporal_time_horizon_and_chunked_retrieval() {
    let (_dir, _cfg, svc, boot) = test_service().await;
    let admin = boot.admin;
    let (sales, _) = svc
        .create_user(
            &admin,
            "sales@nordicops.se".into(),
            "Erik".into(),
            Role::Member,
            vec!["sales".into()],
        )
        .await
        .unwrap();
    let (eng, _) = svc
        .create_user(
            &admin,
            "eng@nordicops.se".into(),
            "Klara".into(),
            Role::Member,
            vec!["engineering".into()],
        )
        .await
        .unwrap();

    // 1. Store Text + Image (binary blob) + Video (timestamped transcript + URI) in ONE unified memory
    let fake_png_bytes = b"\x89PNG\r\n\x1a\nfake-architecture-diagram";
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(fake_png_bytes);

    let multimodal = svc
        .remember_personal(
            &admin,
            CreateMemoryInput {
                title: "Factory Line 3 Safety Walkthrough".into(),
                content: "Always lock out the hydraulic press before clearing sensors.".into(),
                blocks: vec![
                    MediaBlockInput {
                        modality: Modality::Image,
                        mime_type: "image/png".into(),
                        text: Some("Diagram showing red emergency shutoff valve on east wall".into()),
                        caption: Some("East wall shutoff valve diagram".into()),
                        filename: Some("shutoff-valve.png".into()),
                        data_base64: Some(png_b64),
                        uri: None,
                        width: Some(1200),
                        height: Some(800),
                        duration_ms: None,
                        timestamp_ms: None,
                    },
                    MediaBlockInput {
                        modality: Modality::Video,
                        mime_type: "video/mp4".into(),
                        text: Some("At minute 02:15 operator resets the torque calibration dial to 42 Nm.".into()),
                        caption: Some("Walkthrough clip — torque calibration".into()),
                        filename: Some("line3-walkthrough.mp4".into()),
                        data_base64: None,
                        uri: Some("s3://nordicops-media/line3-walkthrough.mp4".into()),
                        width: Some(1920),
                        height: Some(1080),
                        duration_ms: Some(185_000),
                        timestamp_ms: Some(135_000),
                    },
                ],
                time_horizon: Some(TimeHorizonInput {
                    horizon: Some(HorizonClass::Evergreen),
                    valid_from: None,
                    valid_until: None,
                    review_by: None,
                }),
                kind: MemoryKind::Sop,
                tags: vec!["safety".into(), "factory".into()],
                sensitivity: Sensitivity::Team,
                allowed_teams: vec!["engineering".into()],
                allowed_roles: vec![],
                source: Some("ops-walkthrough".into()),
                supersedes_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(multimodal.blocks.len(), 3); // text + image + video in one unified format
    assert!(multimodal.modalities.contains(&Modality::Text));
    assert!(multimodal.modalities.contains(&Modality::Image));
    assert!(multimodal.modalities.contains(&Modality::Video));
    let img_block = multimodal
        .blocks
        .iter()
        .find(|b| b.modality == Modality::Image)
        .unwrap();
    let img_sha = img_block.blob_sha256.clone().expect("content-addressed blob sha");

    // Chunked retrieval finds the exact video transcript block & snippet!
    let video_hits = svc
        .search_memories_advanced(
            &admin,
            SearchOptions {
                query: "torque calibration 42 Nm".into(),
                scope: Some(BrainScope::Personal),
                modalities: vec![Modality::Video],
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(video_hits.len(), 1);
    assert!(
        video_hits[0]
            .breakdown
            .matched_snippet
            .as_deref()
            .unwrap_or("")
            .contains("42 Nm")
    );

    // Modality filter excludes non-audio memory
    let audio_hits = svc
        .search_memories_advanced(
            &admin,
            SearchOptions {
                query: "torque calibration".into(),
                scope: Some(BrainScope::Personal),
                modalities: vec![Modality::Audio],
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(audio_hits.is_empty());

    // Promote multimodal memory to Shared Brain (scoped to `engineering`) -> copies blob into shared DB
    let promo = svc
        .propose_promotion(
            &admin,
            ProposePromotionInput {
                personal_memory_id: multimodal.id.clone(),
                sensitivity: Some(Sensitivity::Team),
                allowed_teams: Some(vec!["engineering".into()]),
                allowed_roles: None,
                supersedes_shared_id: None,
                change_reason: Some("Publish Line 3 safety SOP to engineering".into()),
            },
        )
        .await
        .unwrap();
    svc.review_promotion(&admin, &promo.id, true, None).await.unwrap();

    // Engineering CAN fetch the shared PNG blob; Sales CANNOT (ACL enforced on media blobs too!)
    let (mime, bytes) = svc.get_blob(&eng, BrainScope::Shared, &img_sha).await.unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(bytes, fake_png_bytes);
    assert!(
        svc.get_blob(&sales, BrainScope::Shared, &img_sha).await.is_err(),
        "unauthorized team must not download restricted/team-scoped media blobs"
    );

    // 2. Time-Horizon & Bi-Temporal Point-in-Time Retrieval (`as_of`)
    let now = Utc::now();
    let q1_start = now - Duration::days(120);
    let q1_end = now - Duration::days(30);
    let future_start = now + Duration::days(30);
    let future_end = now + Duration::days(120);

    // Expired Q1 discount policy
    svc.remember_personal(
        &admin,
        CreateMemoryInput {
            title: "Q1 Winter Discount Campaign".into(),
            content: "Offer 20% off pilot packages during Q1 winter campaign.".into(),
            blocks: vec![],
            time_horizon: Some(TimeHorizonInput {
                horizon: Some(HorizonClass::Tactical),
                valid_from: Some(q1_start),
                valid_until: Some(q1_end),
                review_by: None,
            }),
            kind: MemoryKind::Policy,
            tags: vec!["discount".into()],
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            source: Some("sales".into()),
            supersedes_id: None,
            change_reason: None,
        },
    )
    .await
    .unwrap();

    // Future upcoming summer discount policy
    svc.remember_personal(
        &admin,
        CreateMemoryInput {
            title: "Summer Expansion Discount".into(),
            content: "Offer 15% off pilot packages during summer campaign.".into(),
            blocks: vec![],
            time_horizon: Some(TimeHorizonInput {
                horizon: Some(HorizonClass::Tactical),
                valid_from: Some(future_start),
                valid_until: Some(future_end),
                review_by: None,
            }),
            kind: MemoryKind::Policy,
            tags: vec!["discount".into()],
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            source: Some("sales".into()),
            supersedes_id: None,
            change_reason: None,
        },
    )
    .await
    .unwrap();

    // Querying `now` returns NEITHER expired Q1 NOR future Summer discount
    let now_hits = svc
        .search_memories_advanced(
            &admin,
            SearchOptions {
                query: "discount pilot packages".into(),
                scope: Some(BrainScope::Personal),
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(now_hits.is_empty(), "expired and future facts must be excluded at `now`");

    // Point-in-time time-travel (`as_of` = 60 days ago) retrieves Q1 Winter Discount as Active!
    let past_hits = svc
        .search_memories_advanced(
            &admin,
            SearchOptions {
                query: "discount pilot packages".into(),
                scope: Some(BrainScope::Personal),
                as_of: Some(now - Duration::days(60)),
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(past_hits.len(), 1);
    assert_eq!(past_hits[0].memory.title, "Q1 Winter Discount Campaign");
    assert_eq!(past_hits[0].breakdown.temporal_status, TemporalStatus::Active);

    // Point-in-time time-travel (`as_of` = +60 days) retrieves Summer Expansion Discount!
    let future_hits = svc
        .search_memories_advanced(
            &admin,
            SearchOptions {
                query: "discount pilot packages".into(),
                scope: Some(BrainScope::Personal),
                as_of: Some(now + Duration::days(60)),
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(future_hits.len(), 1);
    assert_eq!(future_hits[0].memory.title, "Summer Expansion Discount");
    assert_eq!(future_hits[0].breakdown.temporal_status, TemporalStatus::Active);
}
