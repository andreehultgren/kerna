use std::time::Instant;

use kerna::{
    config::{Config, StorageMode},
    models::{BrainScope, CreateMemoryInput, MemoryKind, Role, SearchOptions, Sensitivity},
    service::KernaService,
};
use tempfile::TempDir;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::test]
async fn performance_and_concurrency_evaluation() {
    let dir = TempDir::new().unwrap();
    let cfg = Config {
        storage: StorageMode::Local {
            data_dir: dir.path().to_path_buf(),
        },
        bind_addr: "127.0.0.1:0".into(),
        allowed_hosts: vec![],
        default_org_name: "PerfCorp AB".into(),
        bootstrap_admin_email: "admin@perf.se".into(),
        bootstrap_admin_name: "Admin".into(),
        bootstrap_token: None,
    };

    // 1. Cold-start initialization latency
    let t_boot = Instant::now();
    let svc = KernaService::new(&cfg).await.unwrap();
    let boot = svc.ensure_bootstrapped(&cfg).await.unwrap();
    let cold_start_ms = t_boot.elapsed().as_secs_f64() * 1000.0;
    let admin = boot.admin;

    // 2. Sustained batch write throughput (300 multi-paragraph contextualized memories)
    const N_MEMORIES: usize = 300;
    let topics = [
        "kubernetes deployment rollback strategy",
        "swedish vat invoicing compliance rules",
        "customer onboarding permission audit checklist",
        "turso database isolation backup rotation",
        "sales enterprise renewal discount floor",
        "hydraulic factory safety lockout procedure",
    ];
    let t_write = Instant::now();
    for i in 0..N_MEMORIES {
        let topic = topics[i % topics.len()];
        svc.remember_personal(
            &admin,
            CreateMemoryInput {
                title: format!("Knowledge Record #{i}: {topic}"),
                content: format!(
                    "Section A ({i}): Detailed operational guidance regarding {topic}. Teams must verify source permissions before sharing.\n\nSection B ({i}): Additional historical notes and audit trail references for record {i} in Stockholm headquarters."
                ),
                blocks: vec![],
                time_horizon: None,
                kind: MemoryKind::Sop,
                tags: vec!["bench".into(), format!("bucket-{}", i % 6)],
                sensitivity: Sensitivity::Public,
                allowed_teams: vec![],
                allowed_roles: vec![],
                source: Some("perf-bench".into()),
                supersedes_id: None,
                change_reason: None,
            },
        )
        .await
        .unwrap();
    }
    let write_secs = t_write.elapsed().as_secs_f64();
    let writes_per_sec = N_MEMORIES as f64 / write_secs;

    // 3. Search latency distribution (p50 / p95 / p99 across 100 queries)
    let queries = [
        "rollback strategy",
        "swedish vat invoicing",
        "permission audit checklist",
        "turso database isolation",
        "renewal discount floor",
        "factory safety lockout",
    ];
    let mut latencies_ms = Vec::with_capacity(100);
    for i in 0..100 {
        let q = queries[i % queries.len()];
        let t0 = Instant::now();
        let res = svc
            .search_memories_advanced(
                &admin,
                SearchOptions {
                    query: q.into(),
                    scope: Some(BrainScope::Personal),
                    limit: 10,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert!(!res.is_empty());
    }
    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = percentile(&latencies_ms, 0.50);
    let p95 = percentile(&latencies_ms, 0.95);
    let p99 = percentile(&latencies_ms, 0.99);

    // 4. Concurrency stress test: 16 parallel multi-user read/write tasks (zero SQLite lock errors!)
    let mut users = Vec::new();
    for i in 0..4 {
        let (u, _) = svc
            .create_user(
                &admin,
                format!("worker{i}@perf.se"),
                format!("Worker {i}"),
                Role::Member,
                vec!["ops".into()],
            )
            .await
            .unwrap();
        users.push(u);
    }

    let mut handles = Vec::new();
    for t in 0..16 {
        let svc = svc.clone();
        let u = users[t % users.len()].clone();
        handles.push(tokio::spawn(async move {
            for j in 0..5 {
                svc.remember_personal(
                    &u,
                    CreateMemoryInput {
                        title: format!("Concurrent {t}-{j}"),
                        content: format!("Parallel write {t}-{j} verifying WAL lock-free handling."),
                        blocks: vec![],
                        time_horizon: None,
                        kind: MemoryKind::Note,
                        tags: vec!["concurrent".into()],
                        sensitivity: Sensitivity::Team,
                        allowed_teams: vec!["ops".into()],
                        allowed_roles: vec![],
                        source: Some("stress".into()),
                        supersedes_id: None,
                        change_reason: None,
                    },
                )
                .await
                .unwrap();
                let _ = svc
                    .search_memories(&u, "Parallel write", Some(BrainScope::Personal), false, None, 5)
                    .await
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    println!(
        "PERF | cold_start={:.1}ms | ingest={:.0} mem/s ({} docs) | search p50={:.2}ms p95={:.2}ms p99={:.2}ms | 16-task concurrency=OK",
        cold_start_ms, writes_per_sec, N_MEMORIES, p50, p95, p99
    );
    assert!(p95 < 150.0, "search p95 too slow: {p95:.2}ms");
}
