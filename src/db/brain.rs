use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use libsql::{Connection, Value, params};
use uuid::Uuid;

use crate::{
    embeddings::{cosine_similarity, decode_f32_le, encode_f32_le},
    error::{AppError, AppResult},
    models::{
        BrainScope, HorizonClass, LinkRelation, MediaBlock, Memory, MemoryKind, MemoryLink,
        MemoryStatus, Modality, Provenance, ScoreBreakdown, SearchResultItem, SourcePermissions,
        TemporalStatus, TimeHorizon,
    },
    retrieval::{ChunkDraft, lexical_coverage_score, temporal_weight},
};

pub async fn init_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS memories (
            id TEXT PRIMARY KEY,
            scope TEXT NOT NULL,
            title TEXT NOT NULL,
            content TEXT NOT NULL,
            blocks_json TEXT NOT NULL DEFAULT '[]',
            modalities_json TEXT NOT NULL DEFAULT '["text"]',
            time_horizon_json TEXT NOT NULL DEFAULT '{}',
            kind TEXT NOT NULL,
            tags_json TEXT NOT NULL,
            status TEXT NOT NULL,
            permissions_json TEXT NOT NULL,
            provenance_json TEXT NOT NULL,
            embedding BLOB,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_memories_status_updated ON memories(status, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_memories_kind ON memories(kind);

        CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
            memory_id UNINDEXED,
            title,
            content,
            tags
        );

        CREATE TABLE IF NOT EXISTS memory_blobs (
            sha256 TEXT PRIMARY KEY,
            mime_type TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            data BLOB NOT NULL,
            created_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS memory_chunks (
            id TEXT PRIMARY KEY,
            memory_id TEXT NOT NULL,
            block_id TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            snippet TEXT NOT NULL,
            indexed_text TEXT NOT NULL,
            embedding BLOB
        );
        CREATE INDEX IF NOT EXISTS idx_chunks_memory ON memory_chunks(memory_id);

        CREATE VIRTUAL TABLE IF NOT EXISTS memory_chunks_fts USING fts5(
            chunk_id UNINDEXED,
            memory_id UNINDEXED,
            block_id UNINDEXED,
            indexed_text
        );

        CREATE TABLE IF NOT EXISTS memory_links (
            id TEXT PRIMARY KEY,
            source_memory_id TEXT NOT NULL,
            target_memory_id TEXT NOT NULL,
            target_scope TEXT NOT NULL,
            target_title TEXT NOT NULL,
            relation TEXT NOT NULL,
            confidence REAL NOT NULL,
            reason TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_links_source ON memory_links(source_memory_id);
        CREATE INDEX IF NOT EXISTS idx_links_target ON memory_links(target_memory_id);
        "#,
    )
    .await?;
    // Safe forward migrations for existing local/Turso brain databases
    for stmt in [
        "ALTER TABLE memories ADD COLUMN blocks_json TEXT NOT NULL DEFAULT '[]'",
        "ALTER TABLE memories ADD COLUMN modalities_json TEXT NOT NULL DEFAULT '[\"text\"]'",
        "ALTER TABLE memories ADD COLUMN time_horizon_json TEXT NOT NULL DEFAULT '{}'",
    ] {
        let _ = conn.execute(stmt, ()).await;
    }
    Ok(())
}

fn row_to_memory(row: &libsql::Row) -> AppResult<Memory> {
    let scope_s: String = row.get(1)?;
    let kind_s: String = row.get(4)?;
    let tags_json: String = row.get(5)?;
    let status_s: String = row.get(6)?;
    let perms_json: String = row.get(7)?;
    let prov_json: String = row.get(8)?;
    let has_embedding: i64 = row.get(9)?;
    let blocks_json: String = row.get(10).unwrap_or_else(|_| "[]".into());
    let modalities_json: String = row.get(11).unwrap_or_else(|_| "[\"text\"]".into());
    let th_json: String = row.get(12).unwrap_or_else(|_| "{}".into());

    let provenance = serde_json::from_str::<Provenance>(&prov_json)
        .map_err(|e| AppError::Database(format!("corrupt provenance json: {e}")))?;
    let mut time_horizon = serde_json::from_str::<TimeHorizon>(&th_json).unwrap_or_else(|_| TimeHorizon {
        horizon: HorizonClass::default_for_kind(MemoryKind::parse(&kind_s)),
        valid_from: None,
        valid_until: None,
        observed_at: provenance.created_at,
        review_by: None,
    });
    if th_json.trim() == "{}" {
        time_horizon.observed_at = provenance.created_at;
    }

    Ok(Memory {
        id: row.get(0)?,
        scope: BrainScope::parse(&scope_s).unwrap_or(BrainScope::Personal),
        title: row.get(2)?,
        content: row.get(3)?,
        blocks: serde_json::from_str::<Vec<MediaBlock>>(&blocks_json).unwrap_or_default(),
        modalities: serde_json::from_str::<Vec<Modality>>(&modalities_json).unwrap_or_else(|_| vec![Modality::Text]),
        time_horizon,
        kind: MemoryKind::parse(&kind_s),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        status: MemoryStatus::parse(&status_s),
        permissions: serde_json::from_str::<SourcePermissions>(&perms_json).unwrap_or_default(),
        provenance,
        has_embedding: has_embedding != 0,
    })
}

const MEMORY_SELECT: &str = r#"
    SELECT id, scope, title, content, kind, tags_json, status,
           permissions_json, provenance_json,
           CASE WHEN embedding IS NOT NULL AND length(embedding) > 0 THEN 1 ELSE 0 END AS has_emb,
           blocks_json, modalities_json, time_horizon_json
    FROM memories
"#;

pub async fn put_blob(
    conn: &Connection,
    sha256: &str,
    mime_type: &str,
    data: &[u8],
) -> AppResult<()> {
    conn.execute(
        r#"
        INSERT OR IGNORE INTO memory_blobs (sha256, mime_type, size_bytes, data, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5)
        "#,
        params![
            sha256,
            mime_type,
            data.len() as i64,
            Value::Blob(data.to_vec()),
            Utc::now().to_rfc3339(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn get_blob(conn: &Connection, sha256: &str) -> AppResult<Option<(String, Vec<u8>)>> {
    let mut rows = conn
        .query(
            "SELECT mime_type, data FROM memory_blobs WHERE sha256 = ?1",
            params![sha256],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let mime: String = row.get(0)?;
        let data: Vec<u8> = row.get(1)?;
        Ok(Some((mime, data)))
    } else {
        Ok(None)
    }
}

pub async fn find_memories_with_blob(conn: &Connection, sha256: &str) -> AppResult<Vec<Memory>> {
    let pat = format!("%{sha256}%");
    let sql = format!("{MEMORY_SELECT} WHERE blocks_json LIKE ?1");
    let mut rows = conn.query(&sql, params![pat]).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(row_to_memory(&row)?);
    }
    Ok(out)
}

pub async fn insert_memory(
    conn: &Connection,
    memory: &Memory,
    embedding: Option<&[f32]>,
    chunks: &[(ChunkDraft, Option<Vec<f32>>)],
) -> AppResult<()> {
    let tags_json = serde_json::to_string(&memory.tags)?;
    let perms_json = serde_json::to_string(&memory.permissions)?;
    let prov_json = serde_json::to_string(&memory.provenance)?;
    let blocks_json = serde_json::to_string(&memory.blocks)?;
    let modalities_json = serde_json::to_string(&memory.modalities)?;
    let th_json = serde_json::to_string(&memory.time_horizon)?;
    let emb_val = match embedding {
        Some(vec) => Value::Blob(encode_f32_le(vec)),
        None => Value::Null,
    };
    let tags_text = memory.tags.join(" ");

    let tx = conn.transaction().await?;
    tx.execute(
        r#"
        INSERT INTO memories (
            id, scope, title, content, blocks_json, modalities_json, time_horizon_json,
            kind, tags_json, status,
            permissions_json, provenance_json, embedding, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
        "#,
        params![
            memory.id.as_str(),
            memory.scope.as_str(),
            memory.title.as_str(),
            memory.content.as_str(),
            blocks_json,
            modalities_json,
            th_json,
            memory.kind.as_str(),
            tags_json,
            memory.status.as_str(),
            perms_json,
            prov_json,
            emb_val,
            memory.provenance.created_at.to_rfc3339(),
            memory.provenance.updated_at.to_rfc3339(),
        ],
    )
    .await?;

    tx.execute(
        "INSERT INTO memories_fts (memory_id, title, content, tags) VALUES (?1, ?2, ?3, ?4)",
        params![
            memory.id.as_str(),
            memory.title.as_str(),
            memory.content.as_str(),
            tags_text
        ],
    )
    .await?;

    for (chunk, chunk_emb) in chunks {
        let chunk_id = format!("chk_{}", Uuid::new_v4().simple());
        let c_emb = match chunk_emb {
            Some(vec) => Value::Blob(encode_f32_le(vec)),
            None => Value::Null,
        };
        tx.execute(
            r#"
            INSERT INTO memory_chunks (id, memory_id, block_id, chunk_index, snippet, indexed_text, embedding)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            "#,
            params![
                chunk_id.as_str(),
                memory.id.as_str(),
                chunk.block_id.as_str(),
                chunk.chunk_index as i64,
                chunk.snippet.as_str(),
                chunk.indexed_text.as_str(),
                c_emb,
            ],
        )
        .await?;
        tx.execute(
            "INSERT INTO memory_chunks_fts (chunk_id, memory_id, block_id, indexed_text) VALUES (?1, ?2, ?3, ?4)",
            params![
                chunk_id.as_str(),
                memory.id.as_str(),
                chunk.block_id.as_str(),
                chunk.indexed_text.as_str(),
            ],
        )
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/// Atomically mark an existing memory as `superseded` and record `superseded_by_id`.
pub async fn mark_superseded(
    conn: &Connection,
    old_id: &str,
    new_id: &str,
    updated_at: chrono::DateTime<chrono::Utc>,
) -> AppResult<Option<Memory>> {
    let Some(mut old) = get_memory(conn, old_id).await? else {
        return Ok(None);
    };
    old.status = MemoryStatus::Superseded;
    old.provenance.superseded_by_id = Some(new_id.to_string());
    old.provenance.updated_at = updated_at;
    let prov_json = serde_json::to_string(&old.provenance)?;
    conn.execute(
        "UPDATE memories SET status = 'superseded', provenance_json = ?1, updated_at = ?2 WHERE id = ?3",
        params![prov_json, updated_at.to_rfc3339(), old_id],
    )
    .await?;
    Ok(Some(old))
}

pub async fn archive_memory(conn: &Connection, id: &str) -> AppResult<bool> {
    let n = conn
        .execute(
            "UPDATE memories SET status = 'archived', updated_at = ?1 WHERE id = ?2",
            params![chrono::Utc::now().to_rfc3339(), id],
        )
        .await?;
    Ok(n > 0)
}

pub async fn insert_link(conn: &Connection, link: &MemoryLink) -> AppResult<()> {
    conn.execute(
        r#"
        INSERT OR REPLACE INTO memory_links (
            id, source_memory_id, target_memory_id, target_scope, target_title,
            relation, confidence, reason, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        "#,
        params![
            link.id.as_str(),
            link.source_memory_id.as_str(),
            link.target_memory_id.as_str(),
            link.target_scope.as_str(),
            link.target_title.as_str(),
            link.relation.as_str(),
            link.confidence,
            link.reason.as_str(),
            link.created_at.to_rfc3339(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn list_links_for_memory(
    conn: &Connection,
    memory_id: &str,
) -> AppResult<Vec<MemoryLink>> {
    let mut rows = conn
        .query(
            r#"
            SELECT id, source_memory_id, target_memory_id, target_scope, target_title,
                   relation, confidence, reason, created_at
            FROM memory_links
            WHERE source_memory_id = ?1 OR target_memory_id = ?1
            ORDER BY confidence DESC, created_at DESC
            LIMIT 25
            "#,
            params![memory_id],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let scope_s: String = row.get(3)?;
        let rel_s: String = row.get(5)?;
        let ts_s: String = row.get(8)?;
        out.push(MemoryLink {
            id: row.get(0)?,
            source_memory_id: row.get(1)?,
            target_memory_id: row.get(2)?,
            target_scope: BrainScope::parse(&scope_s).unwrap_or(BrainScope::Personal),
            target_title: row.get(4)?,
            relation: LinkRelation::parse(&rel_s),
            confidence: row.get(6)?,
            reason: row.get(7)?,
            created_at: DateTime::parse_from_rfc3339(&ts_s)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
        });
    }
    Ok(out)
}

pub async fn delete_memory(conn: &Connection, id: &str) -> AppResult<bool> {
    let tx = conn.transaction().await?;
    tx.execute("DELETE FROM memories_fts WHERE memory_id = ?1", params![id])
        .await?;
    tx.execute("DELETE FROM memory_chunks_fts WHERE memory_id = ?1", params![id])
        .await?;
    tx.execute("DELETE FROM memory_chunks WHERE memory_id = ?1", params![id])
        .await?;
    tx.execute(
        "DELETE FROM memory_links WHERE source_memory_id = ?1 OR target_memory_id = ?1",
        params![id],
    )
    .await?;
    let n = tx
        .execute("DELETE FROM memories WHERE id = ?1", params![id])
        .await?;
    tx.commit().await?;
    Ok(n > 0)
}

pub async fn get_memory(conn: &Connection, id: &str) -> AppResult<Option<Memory>> {
    let sql = format!("{MEMORY_SELECT} WHERE id = ?1");
    let mut rows = conn.query(&sql, params![id]).await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(row_to_memory(&row)?))
    } else {
        Ok(None)
    }
}

pub async fn list_memories(
    conn: &Connection,
    include_superseded: bool,
    kind: Option<MemoryKind>,
    tag: Option<&str>,
    limit: usize,
) -> AppResult<Vec<Memory>> {
    let mut sql = format!("{MEMORY_SELECT} WHERE 1=1");
    if !include_superseded {
        sql.push_str(" AND status = 'active'");
    }
    if kind.is_some() {
        sql.push_str(" AND kind = ?1");
    }
    sql.push_str(" ORDER BY updated_at DESC LIMIT 500");

    let mut rows = if let Some(k) = kind {
        conn.query(&sql, params![k.as_str()]).await?
    } else {
        conn.query(&sql, ()).await?
    };

    let tag_lc = tag.map(|t| t.trim().to_ascii_lowercase());
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let mem = row_to_memory(&row)?;
        if let Some(ref wanted) = tag_lc
            && !mem.tags.iter().any(|t| t.eq_ignore_ascii_case(wanted))
        {
            continue;
        }
        out.push(mem);
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

pub async fn list_all_memories(conn: &Connection) -> AppResult<Vec<Memory>> {
    let sql = format!("{MEMORY_SELECT} ORDER BY created_at ASC");
    let mut rows = conn.query(&sql, ()).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(row_to_memory(&row)?);
    }
    Ok(out)
}

pub async fn count_memories(conn: &Connection) -> AppResult<(usize, usize)> {
    let mut rows = conn
        .query(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status = 'active' THEN 1 ELSE 0 END), 0) FROM memories",
            (),
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let total: i64 = row.get(0)?;
        let active: i64 = row.get(1)?;
        Ok((active.max(0) as usize, total.max(0) as usize))
    } else {
        Ok((0, 0))
    }
}

/// Walk the `supersedes_id` / `superseded_by_id` chain to show full context of why knowledge changed.
pub async fn get_provenance_history(conn: &Connection, id: &str) -> AppResult<Vec<Memory>> {
    let Some(start) = get_memory(conn, id).await? else {
        return Ok(Vec::new());
    };
    let mut seen = HashSet::new();
    seen.insert(start.id.clone());

    let mut older = Vec::new();
    let mut cursor = start.provenance.supersedes_id.clone();
    while let Some(prev_id) = cursor {
        if !seen.insert(prev_id.clone()) {
            break;
        }
        match get_memory(conn, &prev_id).await? {
            Some(prev) => {
                cursor = prev.provenance.supersedes_id.clone();
                older.push(prev);
            }
            None => break,
        }
    }
    older.reverse();

    let mut newer = Vec::new();
    let mut cursor = start.provenance.superseded_by_id.clone();
    while let Some(next_id) = cursor {
        if !seen.insert(next_id.clone()) {
            break;
        }
        match get_memory(conn, &next_id).await? {
            Some(next) => {
                cursor = next.provenance.superseded_by_id.clone();
                newer.push(next);
            }
            None => break,
        }
    }

    let mut chain = older;
    chain.push(start);
    chain.extend(newer);
    Ok(chain)
}

/// Sanitize arbitrary user/agent query text into a safe FTS5 MATCH expression.
fn build_fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"*", w.replace('"', "")))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" OR "))
    }
}

/// SOTA multi-stage retrieval inside each isolated tenant DB:
/// 1. Contextual chunk-level & memory-level FTS5 BM25 search + substring fallback
/// 2. Chunk-level & memory-level BYOK dense semantic vector search
/// 3. Bi-temporal `as_of` filtering & `HorizonClass` decay weighting
/// 4. Modality & horizon filtering + transparent `ScoreBreakdown` with exact matched chunk snippet
#[allow(clippy::too_many_arguments)]
pub async fn search_memories(
    conn: &Connection,
    query: &str,
    query_embedding: Option<&[f32]>,
    include_superseded: bool,
    include_expired: bool,
    as_of: DateTime<Utc>,
    kind: Option<MemoryKind>,
    modalities: &[Modality],
    horizons: &[HorizonClass],
    limit: usize,
) -> AppResult<Vec<SearchResultItem>> {
    let passes_filters = |mem: &Memory| -> Option<(f64, TemporalStatus)> {
        if kind.is_some_and(|k| mem.kind != k) {
            return None;
        }
        if !modalities.is_empty() && !modalities.iter().any(|m| mem.modalities.contains(m)) {
            return None;
        }
        if !horizons.is_empty() && !horizons.contains(&mem.time_horizon.horizon) {
            return None;
        }
        let (t_weight, t_status) = temporal_weight(&mem.time_horizon, as_of);
        if !include_expired
            && matches!(t_status, TemporalStatus::Expired | TemporalStatus::Future)
        {
            return None;
        }
        Some((t_weight, t_status))
    };

    let trimmed = query.trim();
    if trimmed.is_empty() {
        let recent = list_memories(conn, include_superseded, kind, None, limit * 3).await?;
        return Ok(recent
            .into_iter()
            .filter_map(|memory| {
                let (t_weight, t_status) = passes_filters(&memory)?;
                let snippet = memory.content.chars().take(240).collect();
                Some(SearchResultItem {
                    memory,
                    score: t_weight,
                    match_type: "recent".into(),
                    breakdown: ScoreBreakdown {
                        lexical: 0.0,
                        semantic: 0.0,
                        temporal: t_weight,
                        rerank: None,
                        temporal_status: t_status,
                        matched_block_id: None,
                        matched_snippet: Some(snippet),
                    },
                    linked_memories: vec![],
                })
            })
            .take(limit)
            .collect());
    }

    let mut fts_ranks: HashMap<String, usize> = HashMap::new();
    let mut candidates: HashMap<String, Memory> = HashMap::new();
    let mut best_snippets: HashMap<String, (String, String)> = HashMap::new(); // memory_id -> (block_id, snippet)

    if let Some(fts_expr) = build_fts_query(trimmed) {
        let status_clause = if include_superseded {
            ""
        } else {
            "AND m.status = 'active'"
        };

        // 1a. Contextual chunk-level FTS5 BM25 (finds exact passages in long docs, images, video transcripts)
        let chunk_sql = format!(
            r#"
            SELECT c.memory_id, c.block_id, c.snippet,
                   m.id, m.scope, m.title, m.content, m.kind, m.tags_json, m.status,
                   m.permissions_json, m.provenance_json,
                   CASE WHEN m.embedding IS NOT NULL AND length(m.embedding) > 0 THEN 1 ELSE 0 END AS has_emb,
                   m.blocks_json, m.modalities_json, m.time_horizon_json
            FROM memory_chunks_fts f
            JOIN memory_chunks c ON c.id = f.chunk_id
            JOIN memories m ON m.id = c.memory_id
            WHERE memory_chunks_fts MATCH ?1 {status_clause}
            ORDER BY bm25(memory_chunks_fts) ASC
            LIMIT 150
            "#
        );
        if let Ok(mut rows) = conn.query(&chunk_sql, params![fts_expr.clone()]).await {
            let mut rank = 1usize;
            while let Some(row) = rows.next().await? {
                let block_id: String = row.get(1)?;
                let snippet: String = row.get(2)?;
                // Build memory from offset 3..16
                let mem = row_to_memory_offset(&row, 3)?;
                if passes_filters(&mem).is_none() {
                    continue;
                }
                fts_ranks.entry(mem.id.clone()).or_insert_with(|| {
                    let r = rank;
                    rank += 1;
                    r
                });
                best_snippets
                    .entry(mem.id.clone())
                    .or_insert((block_id, snippet));
                candidates.entry(mem.id.clone()).or_insert(mem);
            }
        }

        // 1b. Memory-level FTS5 BM25 (boosts title & tag matches)
        let sql = format!(
            r#"
            SELECT m.id, m.scope, m.title, m.content, m.kind, m.tags_json, m.status,
                   m.permissions_json, m.provenance_json,
                   CASE WHEN m.embedding IS NOT NULL AND length(m.embedding) > 0 THEN 1 ELSE 0 END AS has_emb,
                   m.blocks_json, m.modalities_json, m.time_horizon_json
            FROM memories_fts f
            JOIN memories m ON m.id = f.memory_id
            WHERE memories_fts MATCH ?1 {status_clause}
            ORDER BY bm25(memories_fts, 3.0, 1.0, 2.0) ASC
            LIMIT 100
            "#
        );
        if let Ok(mut rows) = conn.query(&sql, params![fts_expr]).await {
            let mut rank = 1usize;
            while let Some(row) = rows.next().await? {
                let mem = row_to_memory(&row)?;
                if passes_filters(&mem).is_none() {
                    continue;
                }
                fts_ranks
                    .entry(mem.id.clone())
                    .and_modify(|existing| *existing = (*existing).min(rank))
                    .or_insert(rank);
                candidates.entry(mem.id.clone()).or_insert(mem);
                rank += 1;
            }
        }
    }

    // 2. Substring fallback if FTS returned nothing
    if fts_ranks.is_empty() {
        let like_pat = format!("%{}%", trimmed.to_ascii_lowercase());
        let status_clause = if include_superseded {
            ""
        } else {
            "AND status = 'active'"
        };
        let sql = format!(
            "{MEMORY_SELECT} WHERE (lower(title) LIKE ?1 OR lower(content) LIKE ?1 OR lower(tags_json) LIKE ?1 OR lower(blocks_json) LIKE ?1) {status_clause} ORDER BY updated_at DESC LIMIT 50"
        );
        let mut rows = conn.query(&sql, params![like_pat]).await?;
        let mut rank = 1usize;
        while let Some(row) = rows.next().await? {
            let mem = row_to_memory(&row)?;
            if passes_filters(&mem).is_none() {
                continue;
            }
            fts_ranks.insert(mem.id.clone(), rank);
            candidates.entry(mem.id.clone()).or_insert(mem);
            rank += 1;
        }
    }

    // 3. Chunk-level dense semantic vector search when BYOK embedding is available
    let mut vec_ranks: HashMap<String, (usize, f64)> = HashMap::new();
    if let Some(q_vec) = query_embedding {
        let status_clause = if include_superseded {
            ""
        } else {
            "AND m.status = 'active'"
        };
        let sql = format!(
            r#"
            SELECT c.block_id, c.snippet, c.embedding,
                   m.id, m.scope, m.title, m.content, m.kind, m.tags_json, m.status,
                   m.permissions_json, m.provenance_json,
                   1 AS has_emb, m.blocks_json, m.modalities_json, m.time_horizon_json
            FROM memory_chunks c
            JOIN memories m ON m.id = c.memory_id
            WHERE c.embedding IS NOT NULL AND length(c.embedding) > 0 {status_clause}
            "#
        );
        let mut rows = conn.query(&sql, ()).await?;
        let mut best_by_mem: HashMap<String, (Memory, f64, String, String)> = HashMap::new();
        while let Some(row) = rows.next().await? {
            let block_id: String = row.get(0)?;
            let snippet: String = row.get(1)?;
            let blob: Vec<u8> = row.get(2)?;
            let mem = row_to_memory_offset(&row, 3)?;
            if passes_filters(&mem).is_none() {
                continue;
            }
            if let Some(vec) = decode_f32_le(&blob) {
                let sim = cosine_similarity(q_vec, &vec);
                if sim > 0.15 {
                    let replace = best_by_mem
                        .get(&mem.id)
                        .is_none_or(|prev| sim > prev.1);
                    if replace {
                        best_by_mem.insert(mem.id.clone(), (mem, sim, block_id, snippet));
                    }
                }
            }
        }
        let mut scored: Vec<_> = best_by_mem.into_values().collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (idx, (mem, sim, block_id, snippet)) in scored.into_iter().take(100).enumerate() {
            vec_ranks.insert(mem.id.clone(), (idx + 1, sim));
            best_snippets.entry(mem.id.clone()).or_insert((block_id, snippet));
            candidates.entry(mem.id.clone()).or_insert(mem);
        }
    }

    // 4. Weighted RRF + Temporal Horizon Decay + Local Lexical Coverage
    const K: f64 = 60.0;
    let mut results: Vec<SearchResultItem> = candidates
        .into_iter()
        .filter_map(|(id, memory)| {
            let (t_weight, t_status) = passes_filters(&memory)?;
            let fts = fts_ranks.get(&id).copied();
            let vec = vec_ranks.get(&id).copied();
            let (matched_block_id, matched_snippet) = match best_snippets.remove(&id) {
                Some((bid, snip)) => (Some(bid), Some(snip)),
                None => (
                    memory.blocks.first().map(|b| b.id.clone()),
                    Some(memory.content.chars().take(280).collect()),
                ),
            };
            let snip_ref = matched_snippet.as_deref().unwrap_or(&memory.content);
            let cov = lexical_coverage_score(trimmed, &memory.title, snip_ref);

            let lexical_score = fts.map(|r| 1.0 / (K + r as f64)).unwrap_or(0.0) + cov * 0.008;
            let semantic_score = vec
                .map(|(r, sim)| (1.0 / (K + r as f64)) + sim * 0.012)
                .unwrap_or(0.0);
            // Blend relevance with temporal freshness multiplier
            let base_relevance = lexical_score + semantic_score;
            let score = base_relevance * (0.35 + 0.65 * t_weight);

            let match_type = match (fts.is_some(), vec.is_some()) {
                (true, true) => "hybrid",
                (true, false) => "fts",
                (false, true) => "semantic",
                (false, false) => "recent",
            }
            .to_string();
            Some(SearchResultItem {
                memory,
                score,
                match_type,
                breakdown: ScoreBreakdown {
                    lexical: lexical_score,
                    semantic: semantic_score,
                    temporal: t_weight,
                    rerank: None,
                    temporal_status: t_status,
                    matched_block_id,
                    matched_snippet,
                },
                linked_memories: vec![],
            })
        })
        .collect();

    results.sort_by(|a, b| b.score.total_cmp(&a.score));
    results.truncate(limit);
    Ok(results)
}

fn row_to_memory_offset(row: &libsql::Row, o: i32) -> AppResult<Memory> {
    let scope_s: String = row.get(o + 1)?;
    let kind_s: String = row.get(o + 4)?;
    let tags_json: String = row.get(o + 5)?;
    let status_s: String = row.get(o + 6)?;
    let perms_json: String = row.get(o + 7)?;
    let prov_json: String = row.get(o + 8)?;
    let has_embedding: i64 = row.get(o + 9)?;
    let blocks_json: String = row.get(o + 10).unwrap_or_else(|_| "[]".into());
    let modalities_json: String = row.get(o + 11).unwrap_or_else(|_| "[\"text\"]".into());
    let th_json: String = row.get(o + 12).unwrap_or_else(|_| "{}".into());

    let provenance = serde_json::from_str::<Provenance>(&prov_json)
        .map_err(|e| AppError::Database(format!("corrupt provenance json: {e}")))?;
    let mut time_horizon = serde_json::from_str::<TimeHorizon>(&th_json).unwrap_or_else(|_| TimeHorizon {
        horizon: HorizonClass::default_for_kind(MemoryKind::parse(&kind_s)),
        valid_from: None,
        valid_until: None,
        observed_at: provenance.created_at,
        review_by: None,
    });
    if th_json.trim() == "{}" {
        time_horizon.observed_at = provenance.created_at;
    }

    Ok(Memory {
        id: row.get(o)?,
        scope: BrainScope::parse(&scope_s).unwrap_or(BrainScope::Personal),
        title: row.get(o + 2)?,
        content: row.get(o + 3)?,
        blocks: serde_json::from_str::<Vec<MediaBlock>>(&blocks_json).unwrap_or_default(),
        modalities: serde_json::from_str::<Vec<Modality>>(&modalities_json)
            .unwrap_or_else(|_| vec![Modality::Text]),
        time_horizon,
        kind: MemoryKind::parse(&kind_s),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        status: MemoryStatus::parse(&status_s),
        permissions: serde_json::from_str::<SourcePermissions>(&perms_json).unwrap_or_default(),
        provenance,
        has_embedding: has_embedding != 0,
    })
}
