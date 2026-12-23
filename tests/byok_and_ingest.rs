use std::process::Command;

use axum::{Json, Router, routing::post};
use kerna::{
    config::{Config, StorageMode},
    models::{
        BrainScope, CreateMemoryInput, EmbeddingConfig, MemoryKind, Modality, SearchOptions,
        Sensitivity,
    },
    service::KernaService,
};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Deterministic toy embedding generator that maps semantic concept clusters onto orthogonal axes
/// so queries with ZERO lexical overlap still match semantically (e.g. "automotive warranty" <-> "car repair guarantee").
fn mock_embed_text(text: &str) -> Vec<f32> {
    let t = text.to_ascii_lowercase();
    let mut v = vec![0.05f32; 8];
    // Axis 0: vehicles / warranty / repair cluster
    if ["car", "vehicle", "automotive", "repair", "warranty", "guarantee", "brake"]
        .iter()
        .any(|w| t.contains(w))
    {
        v[0] = 1.0;
    }
    // Axis 1: billing / invoice / refund cluster
    if ["invoice", "billing", "refund", "credit", "payment", "sek"]
        .iter()
        .any(|w| t.contains(w))
    {
        v[1] = 1.0;
    }
    // Axis 2: security / gdpr / encryption cluster
    if ["gdpr", "privacy", "encryption", "erasure", "compliance"]
        .iter()
        .any(|w| t.contains(w))
    {
        v[2] = 1.0;
    }
    // Normalize
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
    v.into_iter().map(|x| x / norm).collect()
}

async fn spawn_mock_byok_server() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/v1/embeddings",
            post(|Json(body): Json<Value>| async move {
                let input = body["input"].as_str().unwrap_or("");
                let vec = mock_embed_text(input);
                Json(json!({
                    "data": [{ "embedding": vec, "index": 0 }]
                }))
            }),
        )
        .route(
            "/v2/rerank",
            post(|Json(body): Json<Value>| async move {
                let query = body["query"].as_str().unwrap_or("").to_ascii_lowercase();
                let docs = body["documents"].as_array().cloned().unwrap_or_default();
                let mut results = Vec::new();
                for (idx, doc) in docs.iter().enumerate() {
                    let d = doc.as_str().unwrap_or("").to_ascii_lowercase();
                    let mut score = 0.25f64;
                    if query.contains("automotive") && d.contains("car repair") {
                        score = 0.99;
                    } else if d.contains("invoice") && query.contains("billing") {
                        score = 0.95;
                    }
                    results.push(json!({ "index": idx, "relevance_score": score }));
                }
                Json(json!({ "results": results }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn byok_semantic_embeddings_and_cross_encoder_reranking_end_to_end() {
    let (mock_base, mock_handle) = spawn_mock_byok_server().await;
    let dir = TempDir::new().unwrap();
    let cfg = Config {
        storage: StorageMode::Local {
            data_dir: dir.path().to_path_buf(),
        },
        bind_addr: "127.0.0.1:0".into(),
        allowed_hosts: vec![],
        default_org_name: "BYOK Test AB".into(),
        bootstrap_admin_email: "admin@byok.se".into(),
        bootstrap_admin_name: "Admin".into(),
        bootstrap_token: None,
    };
    let svc = KernaService::new(&cfg).await.unwrap();
    let boot = svc.ensure_bootstrapped(&cfg).await.unwrap();
    let admin = boot.admin;

    // Configure BYOK Embeddings + BYOK Cross-Encoder Reranker pointing at local mock HTTP server
    svc.update_embedding_config(
        &admin,
        EmbeddingConfig {
            enabled: true,
            provider: "custom".into(),
            base_url: format!("{mock_base}/v1/embeddings"),
            model: "mock-embed-v1".into(),
            api_key: Some("test-byok-key".into()),
            rerank_enabled: true,
            rerank_url: format!("{mock_base}/v2/rerank"),
            rerank_model: "mock-rerank-v1".into(),
            rerank_api_key: Some("test-rerank-key".into()),
            llm_enabled: false,
            llm_url: String::new(),
            llm_model: String::new(),
            llm_api_key: None,
        },
    )
    .await
    .unwrap();

    // Store two distinct memories
    let m_car = svc
        .remember_personal(
            &admin,
            CreateMemoryInput {
                title: "Fleet Maintenance Rule".into(),
                content: "Every leased car repair guarantee covers brake pads for 36 months.".into(),
                blocks: vec![],
                time_horizon: None,
                kind: MemoryKind::Policy,
                tags: vec!["fleet".into()],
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
    assert!(m_car.has_embedding, "BYOK embedding should be persisted on memory & chunks");

    svc.remember_personal(
        &admin,
        CreateMemoryInput {
            title: "Invoice Refund Procedure".into(),
            content: "Credit notes over 10,000 SEK require controller sign-off.".into(),
            blocks: vec![],
            time_horizon: None,
            kind: MemoryKind::Sop,
            tags: vec!["finance".into()],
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

    // Query using ZERO shared keywords ("automotive warranty" vs "car repair guarantee")
    let hits = svc
        .search_memories_advanced(
            &admin,
            SearchOptions {
                query: "automotive warranty".into(),
                scope: Some(BrainScope::Personal),
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(!hits.is_empty(), "semantic vector search must recall zero-keyword-overlap match");
    assert_eq!(hits[0].memory.id, m_car.id);
    assert!(hits[0].breakdown.semantic > 0.0, "semantic score must be populated");
    assert!(
        hits[0].breakdown.rerank.is_some(),
        "BYOK cross-encoder rerank score must be populated"
    );
    assert!(hits[0].match_type.contains("rerank"));

    mock_handle.abort();
}

#[tokio::test]
async fn headless_cli_ingest_fills_storage_with_multimodal_and_jsonl_without_server() {
    let data_dir = TempDir::new().unwrap();
    let corpus_dir = TempDir::new().unwrap();
    let bin = env!("CARGO_BIN_EXE_kerna");

    // Prepare mixed headless corpus: Markdown SOP, PNG image + sidecar caption, MP4 video + sidecar transcript, JSONL manifest (with sensitive salary tag to verify gate enforcement)
    std::fs::write(
        corpus_dir.path().join("onboarding_sop.md"),
        "# Onboarding\nProvision every new hire's personal brain on day one.",
    )
    .unwrap();
    std::fs::write(
        corpus_dir.path().join("rack_layout.png"),
        b"\x89PNG\r\n\x1a\nheadless-png-payload",
    )
    .unwrap();
    std::fs::write(
        corpus_dir.path().join("rack_layout.png.caption.txt"),
        "Server rack diagram showing redundant power supplies A and B.",
    )
    .unwrap();
    std::fs::write(
        corpus_dir.path().join("demo_clip.mp4"),
        b"FAKE-MP4-HEADER-PAYLOAD",
    )
    .unwrap();
    std::fs::write(
        corpus_dir.path().join("demo_clip.mp4.transcript.txt"),
        "Walkthrough of deploying Kerna binary onto Stockholm node.",
    )
    .unwrap();
    std::fs::write(
        corpus_dir.path().join("batch.jsonl"),
        concat!(
            r#"{"title":"Support Escalation","content":"P1 outages page on-call within 15 minutes.","kind":"sop","tags":["ops"],"sensitivity":"public"}"#,
            "\n",
            r#"{"title":"Executive Salaries","content":"Confidential compensation list.","kind":"note","tags":["salary"],"sensitivity":"restricted"}"#,
            "\n"
        ),
    )
    .unwrap();

    // Run `kerna ingest` completely headlessly (no HTTP/MCP server running!)
    let output = Command::new(bin)
        .args([
            "--data-dir",
            data_dir.path().to_str().unwrap(),
            "ingest",
            "--from",
            corpus_dir.path().to_str().unwrap(),
            "--sensitivity",
            "public",
            "--horizon",
            "evergreen",
            "--propose",
            "--approve",
        ])
        .output()
        .expect("execute kerna ingest");

    assert!(
        output.status.success(),
        "kerna ingest failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("json report");
    assert_eq!(report["ingested"], 5, "expected 3 asset files + 2 jsonl rows: {report}");
    assert_eq!(report["promoted_shared"], 4, "4 safe items promoted to shared: {report}");
    assert_eq!(
        report["blocked_promotions"], 1,
        "salary-tagged item must still be blocked by promotion gate during headless ingest: {report}"
    );

    // Open storage directly and verify multimodal search + blob retrieval work immediately
    let cfg = Config {
        storage: StorageMode::Local {
            data_dir: data_dir.path().to_path_buf(),
        },
        bind_addr: "127.0.0.1:0".into(),
        allowed_hosts: vec![],
        default_org_name: "Acme".into(),
        bootstrap_admin_email: "admin@kerna.local".into(),
        bootstrap_admin_name: "Admin".into(),
        bootstrap_token: None,
    };
    let svc = KernaService::new(&cfg).await.unwrap();
    let boot = svc.ensure_bootstrapped(&cfg).await.unwrap();

    let img_hits = svc
        .search_memories_advanced(
            &boot.admin,
            SearchOptions {
                query: "redundant power supplies".into(),
                scope: Some(BrainScope::Shared),
                modalities: vec![Modality::Image],
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(img_hits.len(), 1);
    let sha = img_hits[0].memory.blocks[0]
        .blob_sha256
        .as_deref()
        .expect("image blob sha");
    let (mime, bytes) = svc
        .get_blob(&boot.admin, BrainScope::Shared, sha)
        .await
        .unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(bytes, b"\x89PNG\r\n\x1a\nheadless-png-payload");

    let vid_hits = svc
        .search_memories_advanced(
            &boot.admin,
            SearchOptions {
                query: "Stockholm node".into(),
                scope: Some(BrainScope::Shared),
                modalities: vec![Modality::Video],
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(vid_hits.len(), 1);
}
