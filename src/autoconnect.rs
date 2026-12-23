use std::collections::{HashMap, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::json;

use crate::models::{
    EmbeddingConfig, HorizonClass, LinkRelation, MediaBlockInput, Memory, MemoryKind, Sensitivity,
    TimeHorizonInput,
};

#[derive(Debug, Clone)]
pub struct EnrichedMetadata {
    pub title: String,
    pub kind: MemoryKind,
    pub tags: Vec<String>,
    pub sensitivity: Sensitivity,
    pub time_horizon: TimeHorizonInput,
    pub mode: String, // "byok_llm" | "heuristic"
}

#[derive(Debug, Clone)]
pub struct DetectedLink {
    pub target: Memory,
    pub relation: LinkRelation,
    pub confidence: f64,
    pub reason: String,
}

#[derive(Clone)]
pub struct AutoConnectEngine {
    http: reqwest::Client,
}

impl Default for AutoConnectEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoConnectEngine {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(18))
            .build()
            .expect("autoconnect http client");
        Self { http }
    }

    /// Automatically infer title, kind, tags, sensitivity, and bi-temporal time horizon from a raw dump.
    /// Uses the org's BYOK chat LLM when enabled, falling back cleanly to fast local heuristics.
    pub async fn enrich(
        &self,
        cfg: &EmbeddingConfig,
        raw_text: &str,
        blocks: &[MediaBlockInput],
    ) -> EnrichedMetadata {
        let combined = combine_raw_text(raw_text, blocks);
        if cfg.llm_enabled
            && !combined.trim().is_empty()
            && let Ok(llm_meta) = self.enrich_with_byok_llm(cfg, &combined).await
        {
            return llm_meta;
        }
        heuristic_enrich(&combined, blocks)
    }

    async fn enrich_with_byok_llm(
        &self,
        cfg: &EmbeddingConfig,
        text: &str,
    ) -> Result<EnrichedMetadata, String> {
        let url = if cfg.llm_url.trim().is_empty() {
            "https://api.openai.com/v1/chat/completions"
        } else {
            cfg.llm_url.trim()
        };
        let model = if cfg.llm_model.trim().is_empty() {
            "gpt-4o-mini"
        } else {
            cfg.llm_model.trim()
        };

        let excerpt: String = text.chars().take(4000).collect();
        let prompt = format!(
            r#"Extract structured knowledge metadata from the following raw company dump.
Return ONLY valid JSON with keys:
- "title": short clear title (max 80 chars)
- "kind": one of "note"|"decision"|"policy"|"sop"|"context"|"preference"|"meeting"
- "tags": array of 2-6 short lowercase tags
- "sensitivity": one of "public"|"team"|"restricted" (use "restricted" for HR, salaries, legal, board, credentials)
- "horizon": one of "ephemeral"|"tactical"|"strategic"|"evergreen"
- "valid_from": optional RFC3339 date or null
- "valid_until": optional RFC3339 date or null

Content:
{excerpt}"#
        );

        let mut req = self.http.post(url).json(&json!({
            "model": model,
            "temperature": 0.0,
            "response_format": { "type": "json_object" },
            "messages": [
                { "role": "system", "content": "You classify company knowledge strictly as JSON." },
                { "role": "user", "content": prompt }
            ]
        }));
        if let Some(key) = cfg.llm_api_key.as_ref().filter(|k| !k.trim().is_empty()) {
            req = req.bearer_auth(key.trim());
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("llm status {}", resp.status()));
        }
        let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let content = body["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| "missing choices[0].message.content".to_string())?;

        #[derive(Deserialize)]
        struct LlmOut {
            title: Option<String>,
            kind: Option<String>,
            tags: Option<Vec<String>>,
            sensitivity: Option<String>,
            horizon: Option<String>,
            valid_from: Option<String>,
            valid_until: Option<String>,
        }
        let parsed: LlmOut = serde_json::from_str(content).map_err(|e| e.to_string())?;
        let fallback = heuristic_enrich(text, &[]);
        let kind = parsed
            .kind
            .as_deref()
            .map(MemoryKind::parse)
            .unwrap_or(fallback.kind);
        let sensitivity = parsed
            .sensitivity
            .as_deref()
            .map(Sensitivity::parse)
            .unwrap_or(fallback.sensitivity);
        let horizon = parsed
            .horizon
            .as_deref()
            .and_then(HorizonClass::parse)
            .or(fallback.time_horizon.horizon);
        let parse_dt = |opt: Option<String>| -> Option<DateTime<Utc>> {
            opt.and_then(|s| {
                DateTime::parse_from_rfc3339(&s)
                    .map(|d| d.with_timezone(&Utc))
                    .ok()
                    .or_else(|| parse_ymd_date(&s))
            })
        };

        Ok(EnrichedMetadata {
            title: parsed
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(fallback.title),
            kind,
            tags: parsed
                .tags
                .map(|ts| {
                    ts.into_iter()
                        .map(|t| t.trim().to_ascii_lowercase())
                        .filter(|t| !t.is_empty())
                        .take(8)
                        .collect()
                })
                .filter(|ts: &Vec<String>| !ts.is_empty())
                .unwrap_or(fallback.tags),
            sensitivity,
            time_horizon: TimeHorizonInput {
                horizon,
                valid_from: parse_dt(parsed.valid_from).or(fallback.time_horizon.valid_from),
                valid_until: parse_dt(parsed.valid_until).or(fallback.time_horizon.valid_until),
                review_by: None,
            },
            mode: "byok_llm".into(),
        })
    }
}

fn combine_raw_text(raw_text: &str, blocks: &[MediaBlockInput]) -> String {
    let mut parts = Vec::new();
    if !raw_text.trim().is_empty() {
        parts.push(raw_text.trim().to_string());
    }
    for b in blocks {
        if let Some(c) = b.caption.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(c.trim().to_string());
        }
        if let Some(t) = b.text.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(t.trim().to_string());
        }
        if let Some(f) = b.filename.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(f.trim().to_string());
        }
    }
    parts.join("\n")
}

/// Fast, deterministic zero-key enrichment that infers title, kind, tags, sensitivity, and time horizon.
pub fn heuristic_enrich(text: &str, blocks: &[MediaBlockInput]) -> EnrichedMetadata {
    let lower = text.to_ascii_lowercase();

    // 1. Title from markdown heading, first line/sentence, or media filename
    let title = extract_title(text, blocks);

    // 2. Kind classification
    let kind = if contains_any(&lower, &["checklist", "step 1", "steps:", "procedure", "runbook", "walkthrough", "sop", "sla"]) {
        MemoryKind::Sop
    } else if contains_any(&lower, &["policy", "must not", "prohibited", "compliance", "gdpr", "mandatory", "rule:"]) {
        MemoryKind::Policy
    } else if contains_any(&lower, &["decided", "decision", "agreed", "approved", "pricing floor", "we will use", "switched from"]) {
        MemoryKind::Decision
    } else if contains_any(&lower, &["meeting", "attendees", "sync notes", "standup", "action items", "call with", "discussed"]) {
        MemoryKind::Meeting
    } else if contains_any(&lower, &["i prefer", "my preference", "always format", "writing style"]) {
        MemoryKind::Preference
    } else {
        MemoryKind::Note
    };

    // 3. Sensitivity guardrail
    let restricted_hits = contains_any(
        &lower,
        &[
            "salary", "payroll", "compensation", "severance", "termination",
            "hr note", "board minutes", "confidential", "password", "secret",
        ],
    );
    let public_hits = contains_any(
        &lower,
        &["company-wide", "all employees", "handbook", "public sop", "onboarding"],
    );
    let sensitivity = if restricted_hits {
        Sensitivity::Restricted
    } else if public_hits {
        Sensitivity::Public
    } else {
        Sensitivity::Team
    };

    // 4. Tags (explicit #hashtags + top domain keywords + automatic guardrail tags)
    let mut tags = extract_tags(text);
    if lower.contains("salary") && !tags.contains(&"salary".to_string()) {
        tags.push("salary".into());
    }
    if lower.contains("payroll") && !tags.contains(&"payroll".to_string()) {
        tags.push("payroll".into());
    }

    // 5. Bi-temporal date extraction & horizon class
    let (valid_from, valid_until) = extract_validity_dates(&lower);
    let horizon = if valid_until.is_some()
        || contains_any(&lower, &["q1", "q2", "q3", "q4", "campaign", "sprint", "this quarter", "temporary"])
    {
        HorizonClass::Tactical
    } else if contains_any(&lower, &["today", "standup", "draft", "wip", "tomorrow", "this week"]) {
        HorizonClass::Ephemeral
    } else {
        HorizonClass::default_for_kind(kind)
    };

    EnrichedMetadata {
        title,
        kind,
        tags,
        sensitivity,
        time_horizon: TimeHorizonInput {
            horizon: Some(horizon),
            valid_from,
            valid_until,
            review_by: None,
        },
        mode: "heuristic".into(),
    }
}

/// Analyze candidate neighbor memories retrieved for a newly dumped memory and classify
/// automatic relationships (`duplicate_of`, `supersedes`, `contradicts`, `elaborates`, `relates_to`).
pub fn classify_candidate_links(
    new_title: &str,
    new_content: &str,
    new_tags: &[String],
    candidates: &[(Memory, f64)],
) -> Vec<DetectedLink> {
    let new_tokens = significant_tokens(&format!("{new_title} {new_content}"));
    let new_title_tokens = significant_tokens(new_title);
    let new_lc = format!("{new_title} {new_content}").to_ascii_lowercase();
    let has_update_cue = contains_any(
        &new_lc,
        &[
            "updated", "replaces", "supersedes", "new ", "changed from", "instead of",
            "no longer", "now ", "v2", "v3", "revised", "effective ",
        ],
    );
    let new_numbers = extract_numbers(&new_lc);

    let mut links = Vec::new();
    for (cand, retrieval_score) in candidates.iter().take(8) {
        let cand_tokens = significant_tokens(&format!("{} {}", cand.title, cand.content));
        let cand_title_tokens = significant_tokens(&cand.title);
        let jaccard_all = jaccard(&new_tokens, &cand_tokens);
        let jaccard_title = jaccard(&new_title_tokens, &cand_title_tokens);
        let shared_tags: Vec<String> = new_tags
            .iter()
            .filter(|t| cand.tags.iter().any(|ct| ct.eq_ignore_ascii_case(t)))
            .cloned()
            .collect();
        let shared_terms: Vec<String> = new_tokens
            .intersection(&cand_tokens)
            .take(5)
            .cloned()
            .collect();

        // Combine lexical overlap + retrieval score into calibrated confidence
        let overlap = (jaccard_all * 0.65 + jaccard_title * 0.35).min(1.0);
        let tag_bonus = (shared_tags.len() as f64 * 0.08).min(0.24);
        let score_bonus = if *retrieval_score > 0.015 { 0.18 } else { 0.08 };
        let confidence = (overlap + tag_bonus + score_bonus).min(0.99);

        if overlap < 0.12 && shared_tags.is_empty() && shared_terms.len() < 2 {
            continue;
        }

        let cand_numbers = extract_numbers(&cand.content.to_ascii_lowercase());
        let numbers_changed = !new_numbers.is_empty()
            && !cand_numbers.is_empty()
            && new_numbers != cand_numbers;

        let (relation, reason) = if jaccard_all >= 0.80 {
            (
                LinkRelation::DuplicateOf,
                format!("Near-duplicate content ({:.0}% token overlap)", jaccard_all * 100.0),
            )
        } else if (jaccard_title >= 0.45 || overlap >= 0.32) && (has_update_cue || numbers_changed) {
            (
                LinkRelation::Supersedes,
                if numbers_changed {
                    format!(
                        "Updates same topic (`{}`) with revised values/terms",
                        cand.title
                    )
                } else {
                    format!(
                        "Explicitly updates prior knowledge on `{}`",
                        cand.title
                    )
                },
            )
        } else if (jaccard_title >= 0.35 || overlap >= 0.28) && contains_any(&new_lc, &["do not", "never", "deprecated", "stopped", "cancel"]) {
            (
                LinkRelation::Contradicts,
                format!("Potential contradiction with `{}`", cand.title),
            )
        } else if new_content.len() > cand.content.len() + 120 && overlap >= 0.22 {
            (
                LinkRelation::Elaborates,
                format!(
                    "Expands on `{}` (shared terms: {})",
                    cand.title,
                    shared_terms.join(", ")
                ),
            )
        } else {
            (
                LinkRelation::RelatesTo,
                format!(
                    "Connected via shared concepts: {}",
                    if !shared_terms.is_empty() {
                        shared_terms.join(", ")
                    } else {
                        shared_tags.join(", ")
                    }
                ),
            )
        };

        links.push(DetectedLink {
            target: cand.clone(),
            relation,
            confidence,
            reason,
        });
    }

    links.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    links.truncate(5);
    links
}

fn extract_title(text: &str, blocks: &[MediaBlockInput]) -> String {
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches('#').trim();
        if !trimmed.is_empty() {
            let first_sent = trimmed
                .split(['.', '!', '?'])
                .next()
                .unwrap_or(trimmed)
                .trim();
            let candidate = if first_sent.len() >= 6 {
                first_sent
            } else {
                trimmed
            };
            return candidate.chars().take(80).collect();
        }
    }
    for b in blocks {
        if let Some(c) = b.caption.as_deref().filter(|s| !s.trim().is_empty()) {
            return c.chars().take(80).collect();
        }
        if let Some(f) = b.filename.as_deref().filter(|s| !s.trim().is_empty()) {
            return f.chars().take(80).collect();
        }
    }
    "Untitled Memory".to_string()
}

fn extract_tags(text: &str) -> Vec<String> {
    let mut tags = Vec::new();
    // Explicit #hashtags first
    for word in text.split_whitespace() {
        if let Some(rest) = word.strip_prefix('#') {
            let clean: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase();
            if clean.len() >= 2 && !tags.contains(&clean) {
                tags.push(clean);
            }
        }
    }
    // Top frequency domain terms
    let mut freq: HashMap<String, usize> = HashMap::new();
    for tok in significant_tokens(text) {
        if tok.len() >= 4 && !tok.chars().all(|c| c.is_ascii_digit()) {
            *freq.entry(tok).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (word, _) in ranked.into_iter().take(5) {
        if !tags.contains(&word) {
            tags.push(word);
        }
        if tags.len() >= 5 {
            break;
        }
    }
    tags
}

/// Parse explicit `YYYY-MM-DD` dates paired with cues like "expires", "until", "valid through", "effective", "starts".
fn extract_validity_dates(lower: &str) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    let mut valid_from = None;
    let mut valid_until = None;
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        let clean = tok.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
        if clean.len() == 10
            && let Some(dt) = parse_ymd_date(clean)
        {
            let prev_window = tokens[i.saturating_sub(3)..i].join(" ");
            if contains_any(&prev_window, &["expire", "until", "through", "ends", "before", "by"]) {
                valid_until = Some(dt);
            } else if contains_any(&prev_window, &["effective", "from", "starts", "beginning", "after"]) {
                valid_from = Some(dt);
            }
        }
    }
    (valid_from, valid_until)
}

fn parse_ymd_date(s: &str) -> Option<DateTime<Utc>> {
    let d = NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()?;
    let ndt = d.and_hms_opt(23, 59, 59)?;
    Some(DateTime::from_naive_utc_and_offset(ndt, Utc))
}

fn extract_numbers(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_ascii_digit() && c != '%' && c != '.')
        .filter(|t| t.chars().any(|c| c.is_ascii_digit()))
        .map(|t| t.to_string())
        .collect()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn significant_tokens(s: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "that", "with", "this", "from", "have", "will", "your",
        "about", "into", "when", "what", "where", "which", "their", "there", "been",
        "were", "they", "them", "then", "than", "also", "only", "must", "should",
        "could", "would", "every", "each", "more", "most", "some", "such", "very",
        "within", "after", "before", "during", "note", "notes", "info", "update",
    ];
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 3 && !STOP.contains(&w.as_str()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heuristic_extracts_title_kind_sensitivity_and_expiry_date() {
        let raw = "# Q4 Partner Discount Policy\nAll partner referrals receive 15% commission. Campaign expires 2027-06-30. #sales #partners";
        let meta = heuristic_enrich(raw, &[]);
        assert_eq!(meta.title, "Q4 Partner Discount Policy");
        assert_eq!(meta.kind, MemoryKind::Policy);
        assert!(meta.tags.contains(&"sales".to_string()));
        assert!(meta.time_horizon.valid_until.is_some());
        assert_eq!(meta.time_horizon.horizon, Some(HorizonClass::Tactical));
    }

    #[test]
    fn heuristic_flags_salary_dump_as_restricted() {
        let raw = "Executive salary bands for 2027 engineering hires.";
        let meta = heuristic_enrich(raw, &[]);
        assert_eq!(meta.sensitivity, Sensitivity::Restricted);
        assert!(meta.tags.contains(&"salary".to_string()));
    }
}
