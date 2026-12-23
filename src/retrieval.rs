use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    error::{AppError, AppResult},
    models::{
        EmbeddingConfig, MediaBlock, Memory, SearchResultItem, TemporalStatus, TimeHorizon,
    },
};

/// A single contextualized retrieval chunk derived from a memory's unified multimodal blocks.
#[derive(Debug, Clone)]
pub struct ChunkDraft {
    pub block_id: String,
    pub chunk_index: usize,
    /// Clean passage snippet shown to users/agents.
    pub snippet: String,
    /// Contextualized text (title + kind + tags + modality + passage) used for FTS5 and dense embeddings.
    pub indexed_text: String,
}

/// Build contextualized, overlapping chunks across all modalities in a memory (Anthropic Contextual Retrieval style).
/// Text blocks, image captions/OCR, video/audio transcripts, and document extracts all enter the exact same index.
pub fn build_memory_chunks(memory: &Memory) -> Vec<ChunkDraft> {
    let tags_str = if memory.tags.is_empty() {
        String::new()
    } else {
        format!(" [tags: {}]", memory.tags.join(", "))
    };
    let header = format!(
        "[{} | {}]{} {}",
        memory.kind.as_str(),
        memory.time_horizon.horizon.as_str(),
        tags_str,
        memory.title
    );

    let mut chunks = Vec::new();
    if memory.blocks.is_empty() {
        for (idx, part) in split_with_overlap(&memory.content, 650, 120)
            .into_iter()
            .enumerate()
        {
            chunks.push(ChunkDraft {
                block_id: "blk_text".into(),
                chunk_index: idx,
                indexed_text: format!("{header}\n{part}"),
                snippet: part,
            });
        }
        return chunks;
    }

    for block in &memory.blocks {
        let mut pieces = Vec::new();
        if let Some(name) = block.filename.as_deref().filter(|s| !s.trim().is_empty()) {
            pieces.push(format!("file: {}", name.trim()));
        }
        if let Some(cap) = block.caption.as_deref().filter(|s| !s.trim().is_empty()) {
            pieces.push(cap.trim().to_string());
        }
        if let Some(txt) = block.text.as_deref().filter(|s| !s.trim().is_empty()) {
            pieces.push(txt.trim().to_string());
        }
        let combined = pieces.join("\n");
        let modality_prefix = match block.timestamp_ms {
            Some(ms) => format!("[modality:{} @{:.1}s]", block.modality.as_str(), ms as f64 / 1000.0),
            None => format!("[modality:{}]", block.modality.as_str()),
        };

        if combined.trim().is_empty() {
            // Still index media metadata so modality/title queries find captionless images/videos.
            chunks.push(ChunkDraft {
                block_id: block.id.clone(),
                chunk_index: 0,
                snippet: format!("{modality_prefix} {}", block.mime_type),
                indexed_text: format!("{header} {modality_prefix} {}", block.mime_type),
            });
            continue;
        }

        for (idx, part) in split_with_overlap(&combined, 650, 120)
            .into_iter()
            .enumerate()
        {
            chunks.push(ChunkDraft {
                block_id: block.id.clone(),
                chunk_index: idx,
                indexed_text: format!("{header} {modality_prefix}\n{part}"),
                snippet: part,
            });
        }
    }

    if chunks.is_empty() {
        chunks.push(ChunkDraft {
            block_id: "blk_title".into(),
            chunk_index: 0,
            snippet: memory.title.clone(),
            indexed_text: header,
        });
    }
    chunks
}

/// Sentence/paragraph-aware character chunker with sliding overlap.
pub fn split_with_overlap(text: &str, max_chars: usize, overlap_chars: usize) -> Vec<String> {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() <= max_chars {
        return vec![cleaned.to_string()];
    }

    let mut out = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let hard_end = (start + max_chars).min(chars.len());
        let mut end = hard_end;
        if hard_end < chars.len() {
            // Prefer breaking on paragraph, sentence, or word boundary near the end of the window.
            let min_break = start + (max_chars / 2);
            if let Some(pos) = (min_break..hard_end)
                .rev()
                .find(|&i| chars[i] == '\n' || chars[i] == '.' || chars[i] == '!' || chars[i] == '?')
            {
                end = pos + 1;
            } else if let Some(pos) = (min_break..hard_end).rev().find(|&i| chars[i].is_whitespace()) {
                end = pos;
            }
        }
        let slice: String = chars[start..end].iter().collect();
        let trimmed = slice.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
        if end >= chars.len() {
            break;
        }
        start = end.saturating_sub(overlap_chars);
    }
    out
}

/// Derive a readable plain-text summary projection across all multimodal blocks.
pub fn summarize_blocks_text(blocks: &[MediaBlock]) -> String {
    let mut out = Vec::new();
    for b in blocks {
        if let Some(t) = b.text.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push(t.trim().to_string());
        } else if let Some(c) = b.caption.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push(format!("[{}] {}", b.modality.as_str(), c.trim()));
        } else if let Some(f) = b.filename.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push(format!("[{}: {}]", b.modality.as_str(), f.trim()));
        }
    }
    out.join("\n\n")
}

/// Evaluate bi-temporal validity status at a specific point in time (`as_of`).
pub fn evaluate_temporal_status(th: &TimeHorizon, as_of: DateTime<Utc>) -> TemporalStatus {
    if let Some(valid_from) = th.valid_from
        && as_of < valid_from
    {
        return TemporalStatus::Future;
    }
    if let Some(valid_until) = th.valid_until
        && as_of > valid_until
    {
        return TemporalStatus::Expired;
    }
    if let Some(review_by) = th.review_by
        && as_of > review_by
    {
        return TemporalStatus::NeedsReview;
    }
    TemporalStatus::Active
}

/// Compute continuous temporal freshness multiplier in `(0.15, 1.15]` based on `HorizonClass` half-life
/// and bi-temporal validity at `as_of`.
/// - `Evergreen`: stays 1.0 regardless of age.
/// - `Strategic` / `Tactical` / `Ephemeral`: smooth exponential decay toward a floor so older context still surfaces when uniquely relevant.
/// - Explicit validity window bracketing `as_of` receives a small precision boost (+0.10).
/// - `NeedsReview` receives a mild staleness penalty (0.85x); `Expired` / `Future` (when explicitly requested) get 0.45x.
pub fn temporal_weight(th: &TimeHorizon, as_of: DateTime<Utc>) -> (f64, TemporalStatus) {
    let status = evaluate_temporal_status(th, as_of);
    let age_days = (as_of - th.observed_at).num_seconds().max(0) as f64 / 86_400.0;

    let decay = match th.horizon.half_life_days() {
        None => 1.0, // Evergreen: timeless truth
        Some(half_life) => {
            let raw = 0.5_f64.powf(age_days / half_life);
            // Floor at 0.25 so uniquely matching older facts still remain discoverable
            0.25 + 0.75 * raw
        }
    };

    let status_factor = match status {
        TemporalStatus::Active => {
            // Precision boost when an explicit validity window brackets `as_of`
            if th.valid_from.is_some() || th.valid_until.is_some() {
                1.10
            } else {
                1.0
            }
        }
        TemporalStatus::NeedsReview => 0.85,
        TemporalStatus::Expired | TemporalStatus::Future => 0.45,
    };

    (decay * status_factor, status)
}

/// Query token overlap boost (local lightweight reranking signal when no external cross-encoder is configured).
pub fn lexical_coverage_score(query: &str, title: &str, snippet: &str) -> f64 {
    let q_tokens: HashSet<String> = tokenize(query);
    if q_tokens.is_empty() {
        return 0.0;
    }
    let title_tokens = tokenize(title);
    let body_tokens = tokenize(snippet);
    let title_hits = q_tokens.intersection(&title_tokens).count() as f64;
    let body_hits = q_tokens.intersection(&body_tokens).count() as f64;
    let denom = q_tokens.len() as f64;
    let exact_phrase_bonus = if snippet
        .to_ascii_lowercase()
        .contains(&query.trim().to_ascii_lowercase())
        || title
            .to_ascii_lowercase()
            .contains(&query.trim().to_ascii_lowercase())
    {
        0.25
    } else {
        0.0
    };
    ((title_hits * 1.4 + body_hits) / (denom * 2.4)).min(1.0) + exact_phrase_bonus
}

fn tokenize(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 2)
        .collect()
}

/// Apply Maximal Marginal Relevance (MMR) diversity re-ordering over lexical token sets
/// so top-K results avoid returning near-duplicate passages while keeping the #1 hit intact.
pub fn apply_mmr_diversity(
    mut items: Vec<SearchResultItem>,
    limit: usize,
    lambda: f64,
) -> Vec<SearchResultItem> {
    if items.len() <= 2 || limit <= 1 {
        items.truncate(limit);
        return items;
    }
    let token_sets: Vec<HashSet<String>> = items
        .iter()
        .map(|it| {
            let snippet = it
                .breakdown
                .matched_snippet
                .as_deref()
                .unwrap_or(&it.memory.content);
            tokenize(&format!("{} {}", it.memory.title, snippet))
        })
        .collect();

    let max_score = items
        .iter()
        .map(|i| i.score)
        .fold(0.0f64, f64::max)
        .max(1e-9);

    let mut selected_idx: Vec<usize> = Vec::with_capacity(limit.min(items.len()));
    let mut remaining: Vec<usize> = (0..items.len()).collect();

    while selected_idx.len() < limit && !remaining.is_empty() {
        let mut best_pos = 0usize;
        let mut best_mmr = f64::NEG_INFINITY;
        for (pos, &cand) in remaining.iter().enumerate() {
            let rel = items[cand].score / max_score;
            let max_sim = selected_idx
                .iter()
                .map(|&sel| jaccard(&token_sets[cand], &token_sets[sel]))
                .fold(0.0f64, f64::max);
            let mmr = lambda * rel - (1.0 - lambda) * max_sim;
            if mmr > best_mmr {
                best_mmr = mmr;
                best_pos = pos;
            }
        }
        selected_idx.push(remaining.remove(best_pos));
    }

    let mut indexed: HashMap<usize, SearchResultItem> = items.into_iter().enumerate().collect();
    selected_idx
        .into_iter()
        .filter_map(|i| indexed.remove(&i))
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 { 0.0 } else { inter / union }
}

/// Optional BYOK Cross-Encoder Reranker client (supports Cohere v2, Jina, Voyage, or compatible `/rerank` APIs).
#[derive(Clone)]
pub struct RerankClient {
    http: reqwest::Client,
}

#[derive(Serialize)]
struct RerankRequest<'a> {
    model: &'a str,
    query: &'a str,
    documents: &'a [String],
    top_n: usize,
}

#[derive(Deserialize)]
struct RerankResponse {
    results: Vec<RerankItem>,
}

#[derive(Deserialize)]
struct RerankItem {
    index: usize,
    relevance_score: f64,
}

impl Default for RerankClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RerankClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(12))
            .build()
            .expect("reqwest rerank client");
        Self { http }
    }

    pub async fn rerank(
        &self,
        cfg: &EmbeddingConfig,
        query: &str,
        documents: &[String],
    ) -> AppResult<Option<HashMap<usize, f64>>> {
        if !cfg.rerank_enabled || documents.is_empty() || query.trim().is_empty() {
            return Ok(None);
        }
        let url = if cfg.rerank_url.trim().is_empty() {
            "https://api.cohere.com/v2/rerank"
        } else {
            cfg.rerank_url.trim()
        };
        let model = if cfg.rerank_model.trim().is_empty() {
            "rerank-v3.5"
        } else {
            cfg.rerank_model.trim()
        };

        let mut req = self.http.post(url).json(&RerankRequest {
            model,
            query,
            documents,
            top_n: documents.len(),
        });
        if let Some(key) = cfg.rerank_api_key.as_ref().filter(|k| !k.trim().is_empty()) {
            req = req.bearer_auth(key.trim());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| AppError::External(format!("rerank request failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::External(format!(
                "rerank provider returned {status}: {body}"
            )));
        }
        let parsed: RerankResponse = resp
            .json()
            .await
            .map_err(|e| AppError::External(format!("invalid rerank response: {e}")))?;
        Ok(Some(
            parsed
                .results
                .into_iter()
                .map(|r| (r.index, r.relevance_score))
                .collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::HorizonClass;
    use chrono::Duration;

    #[test]
    fn evergreen_never_decays_while_ephemeral_decays_fast() {
        let now = Utc::now();
        let past = now - Duration::days(60);

        let evergreen = TimeHorizon {
            horizon: HorizonClass::Evergreen,
            observed_at: past,
            ..Default::default()
        };
        let ephemeral = TimeHorizon {
            horizon: HorizonClass::Ephemeral,
            observed_at: past,
            ..Default::default()
        };

        let (w_ever, s_ever) = temporal_weight(&evergreen, now);
        let (w_eph, s_eph) = temporal_weight(&ephemeral, now);
        assert_eq!(s_ever, TemporalStatus::Active);
        assert_eq!(s_eph, TemporalStatus::Active);
        assert!((w_ever - 1.0).abs() < 1e-6);
        assert!(w_eph < 0.40, "60-day-old ephemeral note should decay strongly, got {w_eph}");
    }

    #[test]
    fn bitemporal_validity_detects_future_and_expired() {
        let now = Utc::now();
        let th = TimeHorizon {
            horizon: HorizonClass::Tactical,
            valid_from: Some(now - Duration::days(10)),
            valid_until: Some(now + Duration::days(10)),
            observed_at: now - Duration::days(10),
            review_by: None,
        };
        assert_eq!(evaluate_temporal_status(&th, now), TemporalStatus::Active);
        assert_eq!(
            evaluate_temporal_status(&th, now - Duration::days(20)),
            TemporalStatus::Future
        );
        assert_eq!(
            evaluate_temporal_status(&th, now + Duration::days(20)),
            TemporalStatus::Expired
        );
    }

    #[test]
    fn overlap_chunker_splits_long_documents() {
        let doc = "Paragraph one about onboarding SLA. ".repeat(40);
        let chunks = split_with_overlap(&doc, 300, 60);
        assert!(chunks.len() >= 4);
    }
}
