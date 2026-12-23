use std::path::{Path, PathBuf};

use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    error::{AppError, AppResult},
    models::{
        CreateMemoryInput, HorizonClass, MediaBlockInput, MemoryKind, Modality, PromotionStatus,
        Sensitivity, TimeHorizonInput, User,
    },
    service::{KernaService, ProposePromotionInput},
};

#[derive(Debug, Clone)]
pub struct IngestOptions {
    pub default_kind: MemoryKind,
    pub default_sensitivity: Sensitivity,
    pub default_teams: Vec<String>,
    pub default_tags: Vec<String>,
    pub default_horizon: Option<HorizonClass>,
    pub valid_from: Option<DateTime<Utc>>,
    pub valid_until: Option<DateTime<Utc>>,
    pub source_label: String,
    /// Submit each ingested personal memory to the Promotion Gate.
    pub propose: bool,
    /// If `propose` is true and the acting user is Admin/Gardener, also approve Pending promotions cleanly through the gate.
    pub approve: bool,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            default_kind: MemoryKind::Note,
            default_sensitivity: Sensitivity::Team,
            default_teams: vec![],
            default_tags: vec![],
            default_horizon: None,
            valid_from: None,
            valid_until: None,
            source_label: "cli:ingest".into(),
            propose: false,
            approve: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IngestReport {
    pub ingested: usize,
    pub promoted_shared: usize,
    pub pending_promotions: usize,
    pub blocked_promotions: usize,
    pub skipped: usize,
    pub memory_ids: Vec<String>,
}

/// Headlessly ingest memories from a JSON/JSONL manifest, single file, or recursive directory
/// directly into Kerna's isolated storage without starting the HTTP/MCP server.
pub async fn ingest_path(
    service: &KernaService,
    user: &User,
    path: &Path,
    opts: &IngestOptions,
) -> AppResult<IngestReport> {
    if !path.exists() {
        return Err(AppError::NotFound(format!(
            "ingest path `{}` does not exist",
            path.display()
        )));
    }

    if path.is_file() {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "jsonl" || ext == "ndjson" {
            let raw = tokio::fs::read_to_string(path).await?;
            return ingest_jsonl_str(service, user, &raw, opts).await;
        }
        if ext == "json" {
            let raw = tokio::fs::read_to_string(path).await?;
            return ingest_json_str(service, user, &raw, opts).await;
        }
        let mut report = IngestReport::default();
        ingest_single_asset_file(service, user, path, opts, &mut report).await?;
        return Ok(report);
    }

    let files = collect_files_recursive(path)?;
    let mut report = IngestReport::default();
    for file in files {
        // Skip sidecar `.caption.txt` / `.transcript.txt` files (attached automatically to parent media file)
        let fname = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname.ends_with(".transcript.txt") || fname.ends_with(".caption.txt") {
            continue;
        }
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "jsonl" || ext == "ndjson" {
            let raw = tokio::fs::read_to_string(&file).await?;
            let sub = ingest_jsonl_str(service, user, &raw, opts).await?;
            merge_report(&mut report, sub);
        } else {
            ingest_single_asset_file(service, user, &file, opts, &mut report).await?;
        }
    }
    Ok(report)
}

pub async fn ingest_jsonl_str(
    service: &KernaService,
    user: &User,
    raw: &str,
    opts: &IngestOptions,
) -> AppResult<IngestReport> {
    let mut report = IngestReport::default();
    for (line_no, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let input: CreateMemoryInput = serde_json::from_str(trimmed).map_err(|e| {
            AppError::BadRequest(format!("invalid JSONL on line {}: {e}", line_no + 1))
        })?;
        ingest_one_input(service, user, apply_defaults(input, opts), opts, &mut report).await?;
    }
    Ok(report)
}

pub async fn ingest_json_str(
    service: &KernaService,
    user: &User,
    raw: &str,
    opts: &IngestOptions,
) -> AppResult<IngestReport> {
    let trimmed = raw.trim();
    let items: Vec<CreateMemoryInput> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed)?
    } else {
        vec![serde_json::from_str(trimmed)?]
    };
    let mut report = IngestReport::default();
    for item in items {
        ingest_one_input(service, user, apply_defaults(item, opts), opts, &mut report).await?;
    }
    Ok(report)
}

fn apply_defaults(mut input: CreateMemoryInput, opts: &IngestOptions) -> CreateMemoryInput {
    for tag in &opts.default_tags {
        if !input.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            input.tags.push(tag.clone());
        }
    }
    if input.allowed_teams.is_empty() && !opts.default_teams.is_empty() {
        input.allowed_teams = opts.default_teams.clone();
    }
    if input.source.is_none() {
        input.source = Some(opts.source_label.clone());
    }
    if input.time_horizon.is_none()
        && (opts.default_horizon.is_some()
            || opts.valid_from.is_some()
            || opts.valid_until.is_some())
    {
        input.time_horizon = Some(TimeHorizonInput {
            horizon: opts.default_horizon,
            valid_from: opts.valid_from,
            valid_until: opts.valid_until,
            review_by: None,
        });
    }
    input
}

async fn ingest_one_input(
    service: &KernaService,
    user: &User,
    input: CreateMemoryInput,
    opts: &IngestOptions,
    report: &mut IngestReport,
) -> AppResult<()> {
    let mem = service.remember_personal(user, input).await?;
    report.ingested += 1;
    report.memory_ids.push(mem.id.clone());

    if opts.propose {
        let promo = service
            .propose_promotion(
                user,
                ProposePromotionInput {
                    personal_memory_id: mem.id.clone(),
                    sensitivity: None,
                    allowed_teams: None,
                    allowed_roles: None,
                    supersedes_shared_id: None,
                    change_reason: Some("Headless CLI ingest".into()),
                },
            )
            .await?;
        match promo.status {
            PromotionStatus::AutoApproved | PromotionStatus::Approved => {
                report.promoted_shared += 1;
            }
            PromotionStatus::Blocked => {
                report.blocked_promotions += 1;
            }
            PromotionStatus::Pending => {
                if opts.approve && user.role.can_review_promotions() {
                    service
                        .review_promotion(
                            user,
                            &promo.id,
                            true,
                            Some("Approved via headless CLI ingest".into()),
                        )
                        .await?;
                    report.promoted_shared += 1;
                } else {
                    report.pending_promotions += 1;
                }
            }
            PromotionStatus::Rejected => {}
        }
    }
    Ok(())
}

async fn ingest_single_asset_file(
    service: &KernaService,
    user: &User,
    path: &Path,
    opts: &IngestOptions,
    report: &mut IngestReport,
) -> AppResult<()> {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unnamed")
        .to_string();
    let title = path
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or(&filename)
        .replace(['_', '-'], " ");
    let (modality, mime) = detect_modality_and_mime(path);

    let sidecar_text = load_sidecar_text(path).await;

    let (content, blocks) = if modality == Modality::Text {
        let text = tokio::fs::read_to_string(path).await.unwrap_or_default();
        if text.trim().is_empty() {
            report.skipped += 1;
            return Ok(());
        }
        let block = MediaBlockInput {
            modality: Modality::Text,
            mime_type: mime.to_string(),
            text: Some(text.clone()),
            caption: None,
            filename: Some(filename.clone()),
            data_base64: None,
            uri: None,
            width: None,
            height: None,
            duration_ms: None,
            timestamp_ms: None,
        };
        (text, vec![block])
    } else {
        let meta = tokio::fs::metadata(path).await?;
        let (data_base64, uri) = if meta.len() <= 25 * 1024 * 1024 {
            let bytes = tokio::fs::read(path).await?;
            (
                Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
                None,
            )
        } else {
            (None, Some(format!("file://{}", path.display())))
        };
        let block = MediaBlockInput {
            modality,
            mime_type: mime.to_string(),
            text: sidecar_text.clone(),
            caption: sidecar_text.clone().or_else(|| Some(filename.clone())),
            filename: Some(filename.clone()),
            data_base64,
            uri,
            width: None,
            height: None,
            duration_ms: None,
            timestamp_ms: None,
        };
        // Leave top-level `content` empty so `ingest_blocks` derives it from the single unified media block
        // instead of creating a duplicate `text` block.
        (String::new(), vec![block])
    };

    let input = CreateMemoryInput {
        title,
        content,
        blocks,
        time_horizon: (opts.default_horizon.is_some()
            || opts.valid_from.is_some()
            || opts.valid_until.is_some())
        .then_some(TimeHorizonInput {
            horizon: opts.default_horizon,
            valid_from: opts.valid_from,
            valid_until: opts.valid_until,
            review_by: None,
        }),
        kind: opts.default_kind,
        tags: opts.default_tags.clone(),
        sensitivity: opts.default_sensitivity,
        allowed_teams: opts.default_teams.clone(),
        allowed_roles: vec![],
        source: Some(format!("{}:{}", opts.source_label, path.display())),
        supersedes_id: None,
        change_reason: None,
    };
    ingest_one_input(service, user, input, opts, report).await
}

async fn load_sidecar_text(path: &Path) -> Option<String> {
    for suffix in [".transcript.txt", ".caption.txt"] {
        let candidate = PathBuf::from(format!("{}{}", path.display(), suffix));
        if candidate.exists()
            && let Ok(txt) = tokio::fs::read_to_string(&candidate).await
            && !txt.trim().is_empty()
        {
            return Some(txt.trim().to_string());
        }
    }
    None
}

fn detect_modality_and_mime(path: &Path) -> (Modality, &'static str) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" => (Modality::Text, "text/markdown"),
        "txt" | "log" | "rst" => (Modality::Text, "text/plain"),
        "csv" => (Modality::Text, "text/csv"),
        "html" | "htm" => (Modality::Text, "text/html"),
        "yaml" | "yml" | "toml" => (Modality::Text, "text/plain"),
        "png" => (Modality::Image, "image/png"),
        "jpg" | "jpeg" => (Modality::Image, "image/jpeg"),
        "webp" => (Modality::Image, "image/webp"),
        "gif" => (Modality::Image, "image/gif"),
        "svg" => (Modality::Image, "image/svg+xml"),
        "mp4" => (Modality::Video, "video/mp4"),
        "mov" => (Modality::Video, "video/quicktime"),
        "webm" => (Modality::Video, "video/webm"),
        "mkv" => (Modality::Video, "video/x-matroska"),
        "mp3" => (Modality::Audio, "audio/mpeg"),
        "wav" => (Modality::Audio, "audio/wav"),
        "m4a" => (Modality::Audio, "audio/mp4"),
        "ogg" => (Modality::Audio, "audio/ogg"),
        "pdf" => (Modality::Document, "application/pdf"),
        _ => (Modality::Document, "application/octet-stream"),
    }
}

fn collect_files_recursive(dir: &Path) -> AppResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let entries = std::fs::read_dir(&cur)?;
        let mut sorted: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        sorted.sort();
        for p in sorted {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                out.push(p);
            }
        }
    }
    Ok(out)
}

fn merge_report(dst: &mut IngestReport, src: IngestReport) {
    dst.ingested += src.ingested;
    dst.promoted_shared += src.promoted_shared;
    dst.pending_promotions += src.pending_promotions;
    dst.blocked_promotions += src.blocked_promotions;
    dst.skipped += src.skipped;
    dst.memory_ids.extend(src.memory_ids);
}
