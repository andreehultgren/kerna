use chrono::{DateTime, Utc};
use libsql::{Connection, params};

use crate::{
    error::{AppError, AppResult},
    models::{
        ApiTokenInfo, EmbeddingConfig, MediaBlock, MemoryKind, Organization, PromotionRequest,
        PromotionRule, PromotionStatus, Role, RuleAction, Sensitivity, SourcePermissions,
        TenantDbRecord, TimeHorizon, User,
    },
};

pub async fn init_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS organizations (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            slug TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS users (
            id TEXT PRIMARY KEY,
            org_id TEXT NOT NULL,
            email TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            role TEXT NOT NULL,
            teams_json TEXT NOT NULL,
            password_hash TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_users_org ON users(org_id);

        CREATE TABLE IF NOT EXISTS invite_tokens (
            token_hash TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            org_id TEXT NOT NULL,
            expires_at TEXT NOT NULL,
            used_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_invite_user ON invite_tokens(user_id);

        CREATE TABLE IF NOT EXISTS api_tokens (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            label TEXT NOT NULL,
            prefix TEXT NOT NULL,
            token_hash TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL,
            last_used_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_api_tokens_user ON api_tokens(user_id);

        CREATE TABLE IF NOT EXISTS promotion_requests (
            id TEXT PRIMARY KEY,
            org_id TEXT NOT NULL,
            proposer_user_id TEXT NOT NULL,
            proposer_name TEXT NOT NULL,
            personal_memory_id TEXT NOT NULL,
            title TEXT NOT NULL,
            content TEXT NOT NULL,
            blocks_json TEXT NOT NULL DEFAULT '[]',
            time_horizon_json TEXT NOT NULL DEFAULT '{}',
            kind TEXT NOT NULL,
            tags_json TEXT NOT NULL,
            permissions_json TEXT NOT NULL,
            supersedes_shared_id TEXT,
            change_reason TEXT,
            status TEXT NOT NULL,
            matched_rule_id TEXT,
            reviewer_user_id TEXT,
            reviewer_name TEXT,
            review_note TEXT,
            promoted_shared_memory_id TEXT,
            created_at TEXT NOT NULL,
            reviewed_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_promo_org_status ON promotion_requests(org_id, status);

        CREATE TABLE IF NOT EXISTS promotion_rules (
            id TEXT PRIMARY KEY,
            org_id TEXT NOT NULL,
            name TEXT NOT NULL,
            description TEXT NOT NULL,
            priority INTEGER NOT NULL,
            enabled INTEGER NOT NULL,
            action TEXT NOT NULL,
            match_kinds_json TEXT NOT NULL,
            match_tags_json TEXT NOT NULL,
            match_sensitivities_json TEXT NOT NULL,
            match_roles_json TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_promo_rules_org ON promotion_rules(org_id, priority);

        CREATE TABLE IF NOT EXISTS embedding_configs (
            org_id TEXT PRIMARY KEY,
            enabled INTEGER NOT NULL,
            provider TEXT NOT NULL,
            base_url TEXT NOT NULL,
            model TEXT NOT NULL,
            api_key TEXT,
            rerank_enabled INTEGER NOT NULL DEFAULT 0,
            rerank_url TEXT NOT NULL DEFAULT '',
            rerank_model TEXT NOT NULL DEFAULT '',
            rerank_api_key TEXT,
            llm_enabled INTEGER NOT NULL DEFAULT 0,
            llm_url TEXT NOT NULL DEFAULT '',
            llm_model TEXT NOT NULL DEFAULT '',
            llm_api_key TEXT
        );

        CREATE TABLE IF NOT EXISTS tenant_dbs (
            tenant_key TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            owner_id TEXT NOT NULL,
            db_url TEXT NOT NULL,
            db_token TEXT,
            created_at TEXT NOT NULL
        );
        "#,
    )
    .await?;
    // Safe forward migrations for existing meta DBs
    for stmt in [
        "ALTER TABLE users ADD COLUMN password_hash TEXT",
        "ALTER TABLE promotion_requests ADD COLUMN blocks_json TEXT NOT NULL DEFAULT '[]'",
        "ALTER TABLE promotion_requests ADD COLUMN time_horizon_json TEXT NOT NULL DEFAULT '{}'",
        "ALTER TABLE embedding_configs ADD COLUMN rerank_enabled INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE embedding_configs ADD COLUMN rerank_url TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE embedding_configs ADD COLUMN rerank_model TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE embedding_configs ADD COLUMN rerank_api_key TEXT",
        "ALTER TABLE embedding_configs ADD COLUMN llm_enabled INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE embedding_configs ADD COLUMN llm_url TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE embedding_configs ADD COLUMN llm_model TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE embedding_configs ADD COLUMN llm_api_key TEXT",
    ] {
        let _ = conn.execute(stmt, ()).await;
    }
    Ok(())
}

fn parse_ts(s: String) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub async fn list_orgs(conn: &Connection) -> AppResult<Vec<Organization>> {
    let mut rows = conn
        .query(
            "SELECT id, name, slug, created_at FROM organizations ORDER BY created_at ASC",
            (),
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(Organization {
            id: row.get(0)?,
            name: row.get(1)?,
            slug: row.get(2)?,
            created_at: parse_ts(row.get(3)?),
        });
    }
    Ok(out)
}

pub async fn get_org(conn: &Connection, org_id: &str) -> AppResult<Option<Organization>> {
    let mut rows = conn
        .query(
            "SELECT id, name, slug, created_at FROM organizations WHERE id = ?1",
            params![org_id],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(Organization {
            id: row.get(0)?,
            name: row.get(1)?,
            slug: row.get(2)?,
            created_at: parse_ts(row.get(3)?),
        }))
    } else {
        Ok(None)
    }
}

pub async fn insert_org(conn: &Connection, org: &Organization) -> AppResult<()> {
    conn.execute(
        "INSERT INTO organizations (id, name, slug, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![
            org.id.as_str(),
            org.name.as_str(),
            org.slug.as_str(),
            org.created_at.to_rfc3339()
        ],
    )
    .await?;
    Ok(())
}

fn row_to_user(row: &libsql::Row) -> AppResult<User> {
    let role_str: String = row.get(4)?;
    let teams_json: String = row.get(5)?;
    Ok(User {
        id: row.get(0)?,
        org_id: row.get(1)?,
        email: row.get(2)?,
        name: row.get(3)?,
        role: Role::parse(&role_str).unwrap_or(Role::Member),
        teams: serde_json::from_str(&teams_json).unwrap_or_default(),
        created_at: parse_ts(row.get(6)?),
    })
}

pub async fn insert_user(conn: &Connection, user: &User) -> AppResult<()> {
    let teams_json = serde_json::to_string(&user.teams)?;
    conn.execute(
        "INSERT INTO users (id, org_id, email, name, role, teams_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            user.id.as_str(),
            user.org_id.as_str(),
            user.email.as_str(),
            user.name.as_str(),
            user.role.as_str(),
            teams_json,
            user.created_at.to_rfc3339()
        ],
    )
    .await?;
    Ok(())
}

pub async fn update_user_role_teams(
    conn: &Connection,
    user_id: &str,
    role: Role,
    teams: &[String],
) -> AppResult<()> {
    let teams_json = serde_json::to_string(teams)?;
    conn.execute(
        "UPDATE users SET role = ?1, teams_json = ?2 WHERE id = ?3",
        params![role.as_str(), teams_json, user_id],
    )
    .await?;
    Ok(())
}

pub async fn get_user_by_id(conn: &Connection, user_id: &str) -> AppResult<Option<User>> {
    let mut rows = conn
        .query(
            "SELECT id, org_id, email, name, role, teams_json, created_at FROM users WHERE id = ?1",
            params![user_id],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(row_to_user(&row)?))
    } else {
        Ok(None)
    }
}

pub async fn get_user_by_email(conn: &Connection, email: &str) -> AppResult<Option<User>> {
    let mut rows = conn
        .query(
            "SELECT id, org_id, email, name, role, teams_json, created_at FROM users WHERE lower(email) = lower(?1)",
            params![email],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(row_to_user(&row)?))
    } else {
        Ok(None)
    }
}

pub async fn list_users_in_org(conn: &Connection, org_id: &str) -> AppResult<Vec<User>> {
    let mut rows = conn
        .query(
            "SELECT id, org_id, email, name, role, teams_json, created_at FROM users WHERE org_id = ?1 ORDER BY created_at ASC",
            params![org_id],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(row_to_user(&row)?);
    }
    Ok(out)
}

pub async fn delete_user(conn: &Connection, user_id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM api_tokens WHERE user_id = ?1", params![user_id])
        .await?;
    conn.execute("DELETE FROM invite_tokens WHERE user_id = ?1", params![user_id])
        .await?;
    conn.execute("DELETE FROM users WHERE id = ?1", params![user_id])
        .await?;
    Ok(())
}

pub async fn set_user_password_hash(
    conn: &Connection,
    user_id: &str,
    password_hash: &str,
) -> AppResult<()> {
    conn.execute(
        "UPDATE users SET password_hash = ?1 WHERE id = ?2",
        params![password_hash, user_id],
    )
    .await?;
    Ok(())
}

pub async fn get_user_with_password_by_email(
    conn: &Connection,
    email: &str,
) -> AppResult<Option<(User, Option<String>)>> {
    let mut rows = conn
        .query(
            "SELECT id, org_id, email, name, role, teams_json, created_at, password_hash FROM users WHERE lower(email) = lower(?1)",
            params![email],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let user = row_to_user(&row)?;
        let pw: Option<String> = row.get(7)?;
        Ok(Some((user, pw)))
    } else {
        Ok(None)
    }
}

pub async fn insert_invite_token(
    conn: &Connection,
    token_hash: &str,
    user_id: &str,
    org_id: &str,
    expires_at: DateTime<Utc>,
) -> AppResult<()> {
    conn.execute(
        "INSERT INTO invite_tokens (token_hash, user_id, org_id, expires_at) VALUES (?1, ?2, ?3, ?4)",
        params![token_hash, user_id, org_id, expires_at.to_rfc3339()],
    )
    .await?;
    Ok(())
}

pub async fn get_valid_invite(
    conn: &Connection,
    token_hash: &str,
) -> AppResult<Option<(User, Organization)>> {
    let mut rows = conn
        .query(
            r#"
            SELECT u.id, u.org_id, u.email, u.name, u.role, u.teams_json, u.created_at,
                   o.id, o.name, o.slug, o.created_at, i.expires_at, i.used_at
            FROM invite_tokens i
            JOIN users u ON u.id = i.user_id
            JOIN organizations o ON o.id = i.org_id
            WHERE i.token_hash = ?1
            "#,
            params![token_hash],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let used_at: Option<String> = row.get(12)?;
    if used_at.is_some() {
        return Ok(None);
    }
    let expires_at = parse_ts(row.get(11)?);
    if expires_at < Utc::now() {
        return Ok(None);
    }
    let user = row_to_user(&row)?;
    let org = Organization {
        id: row.get(7)?,
        name: row.get(8)?,
        slug: row.get(9)?,
        created_at: parse_ts(row.get(10)?),
    };
    Ok(Some((user, org)))
}

pub async fn mark_invite_used(conn: &Connection, token_hash: &str) -> AppResult<()> {
    conn.execute(
        "UPDATE invite_tokens SET used_at = ?1 WHERE token_hash = ?2",
        params![Utc::now().to_rfc3339(), token_hash],
    )
    .await?;
    Ok(())
}

pub async fn insert_api_token(
    conn: &Connection,
    id: &str,
    user_id: &str,
    label: &str,
    prefix: &str,
    token_hash: &str,
    created_at: DateTime<Utc>,
) -> AppResult<()> {
    conn.execute(
        "INSERT INTO api_tokens (id, user_id, label, prefix, token_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id,
            user_id,
            label,
            prefix,
            token_hash,
            created_at.to_rfc3339()
        ],
    )
    .await?;
    Ok(())
}

pub async fn resolve_user_by_token_hash(
    conn: &Connection,
    token_hash: &str,
) -> AppResult<Option<User>> {
    let mut rows = conn
        .query(
            r#"
            SELECT u.id, u.org_id, u.email, u.name, u.role, u.teams_json, u.created_at, t.id
            FROM api_tokens t
            JOIN users u ON u.id = t.user_id
            WHERE t.token_hash = ?1
            "#,
            params![token_hash],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let token_id: String = row.get(7)?;
        let user = row_to_user(&row)?;
        let _ = conn
            .execute(
                "UPDATE api_tokens SET last_used_at = ?1 WHERE id = ?2",
                params![Utc::now().to_rfc3339(), token_id],
            )
            .await;
        Ok(Some(user))
    } else {
        Ok(None)
    }
}

pub async fn list_api_tokens(conn: &Connection, user_id: &str) -> AppResult<Vec<ApiTokenInfo>> {
    let mut rows = conn
        .query(
            "SELECT id, user_id, label, prefix, created_at, last_used_at FROM api_tokens WHERE user_id = ?1 ORDER BY created_at DESC",
            params![user_id],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let last_used: Option<String> = row.get(5)?;
        out.push(ApiTokenInfo {
            id: row.get(0)?,
            user_id: row.get(1)?,
            label: row.get(2)?,
            prefix: row.get(3)?,
            created_at: parse_ts(row.get(4)?),
            last_used_at: last_used.map(parse_ts),
        });
    }
    Ok(out)
}

pub async fn revoke_api_token(conn: &Connection, user_id: &str, token_id: &str) -> AppResult<bool> {
    let n = conn
        .execute(
            "DELETE FROM api_tokens WHERE id = ?1 AND user_id = ?2",
            params![token_id, user_id],
        )
        .await?;
    Ok(n > 0)
}

fn row_to_promotion(row: &libsql::Row) -> AppResult<PromotionRequest> {
    let kind_s: String = row.get(7)?;
    let tags_json: String = row.get(8)?;
    let perms_json: String = row.get(9)?;
    let status_s: String = row.get(12)?;
    let reviewed_at: Option<String> = row.get(19)?;
    let blocks_json: String = row.get(20).unwrap_or_else(|_| "[]".into());
    let th_json: String = row.get(21).unwrap_or_else(|_| "{}".into());
    Ok(PromotionRequest {
        id: row.get(0)?,
        org_id: row.get(1)?,
        proposer_user_id: row.get(2)?,
        proposer_name: row.get(3)?,
        personal_memory_id: row.get(4)?,
        title: row.get(5)?,
        content: row.get(6)?,
        blocks: serde_json::from_str::<Vec<MediaBlock>>(&blocks_json).unwrap_or_default(),
        time_horizon: serde_json::from_str::<TimeHorizon>(&th_json).unwrap_or_default(),
        kind: MemoryKind::parse(&kind_s),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        permissions: serde_json::from_str::<SourcePermissions>(&perms_json).unwrap_or_default(),
        supersedes_shared_id: row.get(10)?,
        change_reason: row.get(11)?,
        status: PromotionStatus::parse(&status_s),
        matched_rule_id: row.get(13)?,
        reviewer_user_id: row.get(14)?,
        reviewer_name: row.get(15)?,
        review_note: row.get(16)?,
        promoted_shared_memory_id: row.get(17)?,
        created_at: parse_ts(row.get(18)?),
        reviewed_at: reviewed_at.map(parse_ts),
    })
}

pub async fn insert_promotion(conn: &Connection, req: &PromotionRequest) -> AppResult<()> {
    let tags_json = serde_json::to_string(&req.tags)?;
    let perms_json = serde_json::to_string(&req.permissions)?;
    let blocks_json = serde_json::to_string(&req.blocks)?;
    let th_json = serde_json::to_string(&req.time_horizon)?;
    conn.execute(
        r#"
        INSERT INTO promotion_requests (
            id, org_id, proposer_user_id, proposer_name, personal_memory_id,
            title, content, blocks_json, time_horizon_json, kind, tags_json, permissions_json,
            supersedes_shared_id, change_reason, status, matched_rule_id,
            reviewer_user_id, reviewer_name, review_note, promoted_shared_memory_id,
            created_at, reviewed_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20,
            ?21, ?22
        )
        "#,
        params![
            req.id.as_str(),
            req.org_id.as_str(),
            req.proposer_user_id.as_str(),
            req.proposer_name.as_str(),
            req.personal_memory_id.as_str(),
            req.title.as_str(),
            req.content.as_str(),
            blocks_json,
            th_json,
            req.kind.as_str(),
            tags_json,
            perms_json,
            req.supersedes_shared_id.as_deref(),
            req.change_reason.as_deref(),
            req.status.as_str(),
            req.matched_rule_id.as_deref(),
            req.reviewer_user_id.as_deref(),
            req.reviewer_name.as_deref(),
            req.review_note.as_deref(),
            req.promoted_shared_memory_id.as_deref(),
            req.created_at.to_rfc3339(),
            req.reviewed_at.map(|t| t.to_rfc3339()),
        ],
    )
    .await?;
    Ok(())
}

pub async fn get_promotion(
    conn: &Connection,
    org_id: &str,
    promotion_id: &str,
) -> AppResult<Option<PromotionRequest>> {
    let mut rows = conn
        .query(
            r#"
            SELECT id, org_id, proposer_user_id, proposer_name, personal_memory_id,
                   title, content, kind, tags_json, permissions_json,
                   supersedes_shared_id, change_reason, status, matched_rule_id,
                   reviewer_user_id, reviewer_name, review_note, promoted_shared_memory_id,
                   created_at, reviewed_at, blocks_json, time_horizon_json
            FROM promotion_requests
            WHERE id = ?1 AND org_id = ?2
            "#,
            params![promotion_id, org_id],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(row_to_promotion(&row)?))
    } else {
        Ok(None)
    }
}

pub async fn list_promotions(
    conn: &Connection,
    org_id: &str,
    status_filter: Option<PromotionStatus>,
    proposer_filter: Option<&str>,
) -> AppResult<Vec<PromotionRequest>> {
    let mut sql = String::from(
        r#"
        SELECT id, org_id, proposer_user_id, proposer_name, personal_memory_id,
               title, content, kind, tags_json, permissions_json,
               supersedes_shared_id, change_reason, status, matched_rule_id,
               reviewer_user_id, reviewer_name, review_note, promoted_shared_memory_id,
               created_at, reviewed_at, blocks_json, time_horizon_json
        FROM promotion_requests
        WHERE org_id = ?1
        "#,
    );
    if status_filter.is_some() {
        sql.push_str(" AND status = ?2");
    }
    if proposer_filter.is_some() {
        if status_filter.is_some() {
            sql.push_str(" AND proposer_user_id = ?3");
        } else {
            sql.push_str(" AND proposer_user_id = ?2");
        }
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT 200");

    let mut rows = match (status_filter, proposer_filter) {
        (Some(st), Some(uid)) => conn.query(&sql, params![org_id, st.as_str(), uid]).await?,
        (Some(st), None) => conn.query(&sql, params![org_id, st.as_str()]).await?,
        (None, Some(uid)) => conn.query(&sql, params![org_id, uid]).await?,
        (None, None) => conn.query(&sql, params![org_id]).await?,
    };

    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(row_to_promotion(&row)?);
    }
    Ok(out)
}

pub async fn update_promotion_decision(
    conn: &Connection,
    promotion_id: &str,
    status: PromotionStatus,
    reviewer_user_id: &str,
    reviewer_name: &str,
    review_note: Option<&str>,
    promoted_shared_memory_id: Option<&str>,
    reviewed_at: DateTime<Utc>,
) -> AppResult<()> {
    conn.execute(
        r#"
        UPDATE promotion_requests
        SET status = ?1,
            reviewer_user_id = ?2,
            reviewer_name = ?3,
            review_note = ?4,
            promoted_shared_memory_id = ?5,
            reviewed_at = ?6
        WHERE id = ?7
        "#,
        params![
            status.as_str(),
            reviewer_user_id,
            reviewer_name,
            review_note,
            promoted_shared_memory_id,
            reviewed_at.to_rfc3339(),
            promotion_id,
        ],
    )
    .await?;
    Ok(())
}

pub async fn count_pending_promotions(conn: &Connection, org_id: &str) -> AppResult<usize> {
    let mut rows = conn
        .query(
            "SELECT COUNT(*) FROM promotion_requests WHERE org_id = ?1 AND status = 'pending'",
            params![org_id],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let n: i64 = row.get(0)?;
        Ok(n.max(0) as usize)
    } else {
        Ok(0)
    }
}

fn row_to_rule(row: &libsql::Row) -> AppResult<PromotionRule> {
    let enabled_i: i64 = row.get(5)?;
    let action_s: String = row.get(6)?;
    let kinds_json: String = row.get(7)?;
    let tags_json: String = row.get(8)?;
    let sens_json: String = row.get(9)?;
    let roles_json: String = row.get(10)?;
    Ok(PromotionRule {
        id: row.get(0)?,
        org_id: row.get(1)?,
        name: row.get(2)?,
        description: row.get(3)?,
        priority: row.get::<i64>(4)? as i32,
        enabled: enabled_i != 0,
        action: RuleAction::parse(&action_s).ok_or_else(|| {
            AppError::Database(format!("invalid rule action `{action_s}`"))
        })?,
        match_kinds: serde_json::from_str(&kinds_json).unwrap_or_default(),
        match_tags_any: serde_json::from_str(&tags_json).unwrap_or_default(),
        match_sensitivities: serde_json::from_str::<Vec<Sensitivity>>(&sens_json)
            .unwrap_or_default(),
        match_roles: serde_json::from_str(&roles_json).unwrap_or_default(),
        created_at: parse_ts(row.get(11)?),
    })
}

pub async fn insert_promotion_rule(conn: &Connection, rule: &PromotionRule) -> AppResult<()> {
    conn.execute(
        r#"
        INSERT INTO promotion_rules (
            id, org_id, name, description, priority, enabled, action,
            match_kinds_json, match_tags_json, match_sensitivities_json, match_roles_json,
            created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#,
        params![
            rule.id.as_str(),
            rule.org_id.as_str(),
            rule.name.as_str(),
            rule.description.as_str(),
            rule.priority as i64,
            if rule.enabled { 1i64 } else { 0i64 },
            rule.action.as_str(),
            serde_json::to_string(&rule.match_kinds)?,
            serde_json::to_string(&rule.match_tags_any)?,
            serde_json::to_string(&rule.match_sensitivities)?,
            serde_json::to_string(&rule.match_roles)?,
            rule.created_at.to_rfc3339(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn list_promotion_rules(conn: &Connection, org_id: &str) -> AppResult<Vec<PromotionRule>> {
    let mut rows = conn
        .query(
            r#"
            SELECT id, org_id, name, description, priority, enabled, action,
                   match_kinds_json, match_tags_json, match_sensitivities_json, match_roles_json,
                   created_at
            FROM promotion_rules
            WHERE org_id = ?1
            ORDER BY priority ASC, created_at ASC
            "#,
            params![org_id],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(row_to_rule(&row)?);
    }
    Ok(out)
}

pub async fn delete_promotion_rule(
    conn: &Connection,
    org_id: &str,
    rule_id: &str,
) -> AppResult<bool> {
    let n = conn
        .execute(
            "DELETE FROM promotion_rules WHERE id = ?1 AND org_id = ?2",
            params![rule_id, org_id],
        )
        .await?;
    Ok(n > 0)
}

pub async fn get_embedding_config(conn: &Connection, org_id: &str) -> AppResult<EmbeddingConfig> {
    let mut rows = conn
        .query(
            "SELECT enabled, provider, base_url, model, api_key, rerank_enabled, rerank_url, rerank_model, rerank_api_key, llm_enabled, llm_url, llm_model, llm_api_key FROM embedding_configs WHERE org_id = ?1",
            params![org_id],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let enabled_i: i64 = row.get(0)?;
        let rerank_i: i64 = row.get(5).unwrap_or(0);
        let llm_i: i64 = row.get(9).unwrap_or(0);
        Ok(EmbeddingConfig {
            enabled: enabled_i != 0,
            provider: row.get(1)?,
            base_url: row.get(2)?,
            model: row.get(3)?,
            api_key: row.get(4)?,
            rerank_enabled: rerank_i != 0,
            rerank_url: row.get(6).unwrap_or_default(),
            rerank_model: row.get(7).unwrap_or_default(),
            rerank_api_key: row.get(8).unwrap_or(None),
            llm_enabled: llm_i != 0,
            llm_url: row.get(10).unwrap_or_default(),
            llm_model: row.get(11).unwrap_or_default(),
            llm_api_key: row.get(12).unwrap_or(None),
        })
    } else {
        Ok(EmbeddingConfig {
            enabled: false,
            provider: "openai".to_string(),
            base_url: String::new(),
            model: "text-embedding-3-small".to_string(),
            api_key: None,
            rerank_enabled: false,
            rerank_url: String::new(),
            rerank_model: "rerank-v3.5".to_string(),
            rerank_api_key: None,
            llm_enabled: false,
            llm_url: String::new(),
            llm_model: "gpt-4o-mini".to_string(),
            llm_api_key: None,
        })
    }
}

pub async fn upsert_embedding_config(
    conn: &Connection,
    org_id: &str,
    cfg: &EmbeddingConfig,
) -> AppResult<()> {
    conn.execute(
        r#"
        INSERT INTO embedding_configs (
            org_id, enabled, provider, base_url, model, api_key,
            rerank_enabled, rerank_url, rerank_model, rerank_api_key,
            llm_enabled, llm_url, llm_model, llm_api_key
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
        ON CONFLICT(org_id) DO UPDATE SET
            enabled = excluded.enabled,
            provider = excluded.provider,
            base_url = excluded.base_url,
            model = excluded.model,
            api_key = COALESCE(excluded.api_key, embedding_configs.api_key),
            rerank_enabled = excluded.rerank_enabled,
            rerank_url = excluded.rerank_url,
            rerank_model = excluded.rerank_model,
            rerank_api_key = COALESCE(excluded.rerank_api_key, embedding_configs.rerank_api_key),
            llm_enabled = excluded.llm_enabled,
            llm_url = excluded.llm_url,
            llm_model = excluded.llm_model,
            llm_api_key = COALESCE(excluded.llm_api_key, embedding_configs.llm_api_key)
        "#,
        params![
            org_id,
            if cfg.enabled { 1i64 } else { 0i64 },
            cfg.provider.as_str(),
            cfg.base_url.as_str(),
            cfg.model.as_str(),
            cfg.api_key.as_deref(),
            if cfg.rerank_enabled { 1i64 } else { 0i64 },
            cfg.rerank_url.as_str(),
            cfg.rerank_model.as_str(),
            cfg.rerank_api_key.as_deref(),
            if cfg.llm_enabled { 1i64 } else { 0i64 },
            cfg.llm_url.as_str(),
            cfg.llm_model.as_str(),
            cfg.llm_api_key.as_deref(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn get_tenant_db(
    conn: &Connection,
    tenant_key: &str,
) -> AppResult<Option<TenantDbRecord>> {
    let mut rows = conn
        .query(
            "SELECT tenant_key, kind, owner_id, db_url, db_token, created_at FROM tenant_dbs WHERE tenant_key = ?1",
            params![tenant_key],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(TenantDbRecord {
            tenant_key: row.get(0)?,
            kind: row.get(1)?,
            owner_id: row.get(2)?,
            db_url: row.get(3)?,
            db_token: row.get(4)?,
            created_at: parse_ts(row.get(5)?),
        }))
    } else {
        Ok(None)
    }
}

pub async fn upsert_tenant_db(conn: &Connection, rec: &TenantDbRecord) -> AppResult<()> {
    conn.execute(
        r#"
        INSERT INTO tenant_dbs (tenant_key, kind, owner_id, db_url, db_token, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(tenant_key) DO UPDATE SET
            db_url = excluded.db_url,
            db_token = excluded.db_token
        "#,
        params![
            rec.tenant_key.as_str(),
            rec.kind.as_str(),
            rec.owner_id.as_str(),
            rec.db_url.as_str(),
            rec.db_token.as_deref(),
            rec.created_at.to_rfc3339(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn delete_tenant_db(conn: &Connection, tenant_key: &str) -> AppResult<()> {
    conn.execute(
        "DELETE FROM tenant_dbs WHERE tenant_key = ?1",
        params![tenant_key],
    )
    .await?;
    Ok(())
}
