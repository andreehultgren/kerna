use serde::{Deserialize, Serialize};

use crate::{
    error::{AppError, AppResult},
    models::EmbeddingConfig,
};

#[derive(Clone)]
pub struct EmbeddingClient {
    http: reqwest::Client,
}

#[derive(Serialize)]
struct OpenAiEmbeddingRequest<'a> {
    model: &'a str,
    input: &'a str,
}

#[derive(Deserialize)]
struct OpenAiEmbeddingResponse {
    data: Vec<OpenAiEmbeddingItem>,
}

#[derive(Deserialize)]
struct OpenAiEmbeddingItem {
    embedding: Vec<f32>,
}

impl Default for EmbeddingClient {
    fn default() -> Self {
        Self::new()
    }
}

impl EmbeddingClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("reqwest client");
        Self { http }
    }

    /// Compute a BYOK embedding if enabled & configured. Returns `Ok(None)` when disabled.
    pub async fn embed(
        &self,
        config: &EmbeddingConfig,
        text: &str,
    ) -> AppResult<Option<Vec<f32>>> {
        if !config.enabled || text.trim().is_empty() {
            return Ok(None);
        }

        let base_url = if !config.base_url.trim().is_empty() {
            config.base_url.trim_end_matches('/').to_string()
        } else {
            match config.provider.to_ascii_lowercase().as_str() {
                "mistral" => "https://api.mistral.ai/v1/embeddings".to_string(),
                "ollama" => "http://127.0.0.1:11434/v1/embeddings".to_string(),
                _ => "https://api.openai.com/v1/embeddings".to_string(),
            }
        };

        let model = if !config.model.trim().is_empty() {
            config.model.trim()
        } else {
            match config.provider.to_ascii_lowercase().as_str() {
                "mistral" => "mistral-embed",
                "ollama" => "nomic-embed-text",
                _ => "text-embedding-3-small",
            }
        };

        let mut req = self.http.post(&base_url).json(&OpenAiEmbeddingRequest {
            model,
            input: text,
        });

        if let Some(key) = config.api_key.as_ref().filter(|k| !k.trim().is_empty()) {
            req = req.bearer_auth(key.trim());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| AppError::External(format!("embedding request failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::External(format!(
                "embedding provider returned {status}: {body}"
            )));
        }

        let parsed: OpenAiEmbeddingResponse = resp
            .json()
            .await
            .map_err(|e| AppError::External(format!("invalid embedding response: {e}")))?;

        Ok(parsed.data.into_iter().next().map(|d| d.embedding))
    }
}

pub fn encode_f32_le(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn decode_f32_le(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 { 0.0 } else { dot / denom }
}
