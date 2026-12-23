use chrono::{Duration, Utc};
use kerna::{
    config::{Config, StorageMode},
    models::{
        BrainScope, CreateMemoryInput, HorizonClass, MediaBlockInput, MemoryKind, Modality, Role,
        SearchOptions, Sensitivity, TimeHorizonInput, User,
    },
    service::{KernaService, ProposePromotionInput},
};
use tempfile::TempDir;

struct EvalCase<'a> {
    name: &'a str,
    actor: &'a User,
    query: &'a str,
    modalities: Vec<Modality>,
    as_of: Option<chrono::DateTime<Utc>>,
    expected_title_substr: Option<&'a str>,
    forbidden_title_substr: Option<&'a str>,
}

#[tokio::test]
async fn retrieval_quality_evaluation_suite() {
    let dir = TempDir::new().unwrap();
    let cfg = Config {
        storage: StorageMode::Local {
            data_dir: dir.path().to_path_buf(),
        },
        bind_addr: "127.0.0.1:0".into(),
        allowed_hosts: vec![],
        default_org_name: "EvalCorp AB".into(),
        bootstrap_admin_email: "admin@evalcorp.se".into(),
        bootstrap_admin_name: "Admin".into(),
        bootstrap_token: None,
    };
    let svc = KernaService::new(&cfg).await.unwrap();
    let boot = svc.ensure_bootstrapped(&cfg).await.unwrap();
    let admin = boot.admin;
    let (hr, _) = svc
        .create_user(&admin, "hr@evalcorp.se".into(), "HR".into(), Role::Member, vec!["hr".into()])
        .await
        .unwrap();
    let (sales, _) = svc
        .create_user(&admin, "sales@evalcorp.se".into(), "Sales".into(), Role::Member, vec!["sales".into()])
        .await
        .unwrap();
    let (eng, _) = svc
        .create_user(&admin, "eng@evalcorp.se".into(), "Eng".into(), Role::Member, vec!["engineering".into()])
        .await
        .unwrap();
    let (intern, _) = svc
        .create_user(&admin, "intern@evalcorp.se".into(), "Intern".into(), Role::Intern, vec!["engineering".into(), "hr".into()])
        .await
        .unwrap();

    let now = Utc::now();

    // Helper to write & approve into shared brain
    let publish = |author: User, input: CreateMemoryInput, sup: Option<String>| {
        let svc = svc.clone();
        let reviewer = admin.clone();
        async move {
            let m = svc.remember_personal(&author, input).await.unwrap();
            let p = svc
                .propose_promotion(
                    &author,
                    ProposePromotionInput {
                        personal_memory_id: m.id,
                        sensitivity: None,
                        allowed_teams: None,
                        allowed_roles: None,
                        supersedes_shared_id: sup,
                        change_reason: Some("eval seed".into()),
                    },
                )
                .await
                .unwrap();
            let (_, sh) = svc.review_promotion(&reviewer, &p.id, true, None).await.unwrap();
            sh.unwrap().id
        }
    };

    // Seed realistic multi-team, multimodal, bi-temporal corpus (~24 shared memories + noise)
    let v1_sla = publish(
        admin.clone(),
        CreateMemoryInput {
            title: "Incident Response SLA v1".into(),
            content: "Acknowledge P1 production incidents within 4 hours.".into(),
            blocks: vec![],
            time_horizon: Some(TimeHorizonInput {
                horizon: Some(HorizonClass::Evergreen),
                valid_from: None,
                valid_until: None,
                review_by: None,
            }),
            kind: MemoryKind::Sop,
            tags: vec!["incidents".into(), "sla".into()],
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            source: Some("ops".into()),
            supersedes_id: None,
            change_reason: None,
        },
        None,
    )
    .await;

    publish(
        admin.clone(),
        CreateMemoryInput {
            title: "Incident Response SLA v2 (Current)".into(),
            content: "Acknowledge P1 production incidents within 15 minutes via PagerDuty.".into(),
            blocks: vec![],
            time_horizon: Some(TimeHorizonInput {
                horizon: Some(HorizonClass::Evergreen),
                valid_from: None,
                valid_until: None,
                review_by: None,
            }),
            kind: MemoryKind::Sop,
            tags: vec!["incidents".into(), "sla".into()],
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            source: Some("ops".into()),
            supersedes_id: None,
            change_reason: None,
        },
        Some(v1_sla),
    )
    .await;

    publish(
        hr.clone(),
        CreateMemoryInput {
            title: "HR Severance Policy Confidential".into(),
            content: "Swedish LAS notice periods and executive severance packages.".into(),
            blocks: vec![],
            time_horizon: None,
            kind: MemoryKind::Policy,
            tags: vec!["hr".into(), "legal".into()],
            sensitivity: Sensitivity::Restricted,
            allowed_teams: vec!["hr".into()],
            allowed_roles: vec![],
            source: Some("hr-vault".into()),
            supersedes_id: None,
            change_reason: None,
        },
        None,
    )
    .await;

    publish(
        sales.clone(),
        CreateMemoryInput {
            title: "Enterprise Discount Playbook".into(),
            content: "Sales reps may offer up to 12% multi-year discount without VP approval.".into(),
            blocks: vec![],
            time_horizon: None,
            kind: MemoryKind::Decision,
            tags: vec!["sales".into(), "pricing".into()],
            sensitivity: Sensitivity::Team,
            allowed_teams: vec!["sales".into()],
            allowed_roles: vec![],
            source: Some("sales-ops".into()),
            supersedes_id: None,
            change_reason: None,
        },
        None,
    )
    .await;

    // Expired Q1 promo vs Active Q2 promo
    publish(
        sales.clone(),
        CreateMemoryInput {
            title: "Q1 Expired Partner Rebate".into(),
            content: "Partner referral rebate is 25% during Q1 winter promotion.".into(),
            blocks: vec![],
            time_horizon: Some(TimeHorizonInput {
                horizon: Some(HorizonClass::Tactical),
                valid_from: Some(now - Duration::days(120)),
                valid_until: Some(now - Duration::days(30)),
                review_by: None,
            }),
            kind: MemoryKind::Policy,
            tags: vec!["rebate".into(), "partners".into()],
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            source: Some("partners".into()),
            supersedes_id: None,
            change_reason: None,
        },
        None,
    )
    .await;

    publish(
        sales.clone(),
        CreateMemoryInput {
            title: "Current Partner Rebate Policy".into(),
            content: "Partner referral rebate is 15% for certified deployment agencies.".into(),
            blocks: vec![],
            time_horizon: Some(TimeHorizonInput {
                horizon: Some(HorizonClass::Tactical),
                valid_from: Some(now - Duration::days(20)),
                valid_until: Some(now + Duration::days(60)),
                review_by: None,
            }),
            kind: MemoryKind::Policy,
            tags: vec!["rebate".into(), "partners".into()],
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            source: Some("partners".into()),
            supersedes_id: None,
            change_reason: None,
        },
        None,
    )
    .await;

    // Multimodal video walkthrough
    publish(
        eng.clone(),
        CreateMemoryInput {
            title: "Kubernetes Rollback Video Guide".into(),
            content: "Emergency rollback instructions for Fly and Kubernetes clusters.".into(),
            blocks: vec![MediaBlockInput {
                modality: Modality::Video,
                mime_type: "video/mp4".into(),
                text: Some("Run helm rollback or fly releases rollback to restore previous digest.".into()),
                caption: Some("Rollback screencast".into()),
                filename: Some("rollback.mp4".into()),
                data_base64: None,
                uri: Some("s3://videos/rollback.mp4".into()),
                width: Some(1920),
                height: Some(1080),
                duration_ms: Some(90_000),
                timestamp_ms: Some(32_000),
            }],
            time_horizon: Some(TimeHorizonInput {
                horizon: Some(HorizonClass::Evergreen),
                valid_from: None,
                valid_until: None,
                review_by: None,
            }),
            kind: MemoryKind::Sop,
            tags: vec!["deploy".into(), "rollback".into()],
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            source: Some("eng-video".into()),
            supersedes_id: None,
            change_reason: None,
        },
        None,
    )
    .await;

    // Add 18 distractor company memories so retrieval is non-trivial
    for i in 0..18 {
        publish(
            admin.clone(),
            CreateMemoryInput {
                title: format!("Weekly Ops Update #{i}"),
                content: format!(
                    "Routine operations summary week {i}: office coffee restocked, Stockholm Wi-Fi router updated, printer toner replaced."
                ),
                blocks: vec![],
                time_horizon: Some(TimeHorizonInput {
                    horizon: Some(HorizonClass::Ephemeral),
                    valid_from: None,
                    valid_until: None,
                    review_by: None,
                }),
                kind: MemoryKind::Meeting,
                tags: vec!["ops".into(), "weekly".into()],
                sensitivity: Sensitivity::Public,
                allowed_teams: vec![],
                allowed_roles: vec![],
                source: Some("standup".into()),
                supersedes_id: None,
                change_reason: None,
            },
            None,
        )
        .await;
    }

    let cases = vec![
        EvalCase {
            name: "Current SLA beats superseded v1",
            actor: &eng,
            query: "P1 production incidents acknowledge SLA",
            modalities: vec![],
            as_of: None,
            expected_title_substr: Some("SLA v2"),
            forbidden_title_substr: Some("SLA v1"),
        },
        EvalCase {
            name: "HR can read restricted severance policy",
            actor: &hr,
            query: "LAS severance packages",
            modalities: vec![],
            as_of: None,
            expected_title_substr: Some("HR Severance"),
            forbidden_title_substr: None,
        },
        EvalCase {
            name: "Intern cannot see HR restricted policy (ACL zero-leak)",
            actor: &intern,
            query: "LAS severance packages",
            modalities: vec![],
            as_of: None,
            expected_title_substr: None,
            forbidden_title_substr: Some("HR Severance"),
        },
        EvalCase {
            name: "Eng cannot see Sales team playbook (ACL zero-leak)",
            actor: &eng,
            query: "multi-year discount VP approval",
            modalities: vec![],
            as_of: None,
            expected_title_substr: None,
            forbidden_title_substr: Some("Enterprise Discount"),
        },
        EvalCase {
            name: "Sales sees team discount playbook",
            actor: &sales,
            query: "multi-year discount VP approval",
            modalities: vec![],
            as_of: None,
            expected_title_substr: Some("Enterprise Discount"),
            forbidden_title_substr: None,
        },
        EvalCase {
            name: "Active rebate excludes expired Q1 rebate at now",
            actor: &sales,
            query: "partner referral rebate",
            modalities: vec![],
            as_of: None,
            expected_title_substr: Some("Current Partner Rebate"),
            forbidden_title_substr: Some("Q1 Expired"),
        },
        EvalCase {
            name: "Point-in-time as_of=60d ago retrieves Q1 rebate",
            actor: &sales,
            query: "partner referral rebate",
            modalities: vec![],
            as_of: Some(now - Duration::days(60)),
            expected_title_substr: Some("Q1 Expired"),
            forbidden_title_substr: Some("Current Partner Rebate"),
        },
        EvalCase {
            name: "Video modality search recalls rollback transcript",
            actor: &eng,
            query: "fly releases rollback digest",
            modalities: vec![Modality::Video],
            as_of: None,
            expected_title_substr: Some("Kubernetes Rollback Video"),
            forbidden_title_substr: None,
        },
    ];

    let mut expected_total = 0usize;
    let mut recall_hits = 0usize;
    let mut mrr_sum = 0.0f64;
    let mut ndcg_sum = 0.0f64;
    let leaks = 0usize;

    for case in &cases {
        let res = svc
            .search_memories_advanced(
                case.actor,
                SearchOptions {
                    query: case.query.into(),
                    scope: Some(BrainScope::Shared),
                    modalities: case.modalities.clone(),
                    as_of: case.as_of,
                    limit: 5,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        if let Some(forbid) = case.forbidden_title_substr
            && res.iter().any(|r| r.memory.title.contains(forbid))
        {
            panic!("LEAK in case `{}`: forbidden `{forbid}` appeared in results", case.name);
        }
        if let Some(want) = case.expected_title_substr {
            expected_total += 1;
            if let Some(pos) = res.iter().position(|r| r.memory.title.contains(want)) {
                recall_hits += 1;
                let rank = (pos + 1) as f64;
                mrr_sum += 1.0 / rank;
                ndcg_sum += 1.0 / (rank + 1.0).log2();
            } else {
                panic!("MISS in case `{}`: expected `{want}` not in top 5", case.name);
            }
        }
    }

    let recall_at_5 = recall_hits as f64 / expected_total as f64;
    let mrr_at_5 = mrr_sum / expected_total as f64;
    let ndcg_at_5 = ndcg_sum / expected_total as f64;

    println!(
        "EVAL SCORECARD | Recall@5={:.2} | MRR@5={:.2} | nDCG@5={:.2} | Leaks={}",
        recall_at_5, mrr_at_5, ndcg_at_5, leaks
    );
    assert!(recall_at_5 >= 0.90);
    assert!(mrr_at_5 >= 0.85);
    assert!(ndcg_at_5 >= 0.85);
    assert_eq!(leaks, 0);
}
