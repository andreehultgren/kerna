pub mod brain;
pub mod meta;

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use chrono::Utc;
use libsql::{Builder, Connection, Database};
use serde::Deserialize;
use tokio::sync::RwLock;

use crate::{
    config::StorageMode,
    error::{AppError, AppResult},
    models::TenantDbRecord,
};

/// Manages the control-plane metadata DB and physically isolated per-tenant brain DBs
/// (one database per employee personal brain, one database per company shared brain).
#[derive(Clone)]
pub struct TenantDbManager {
    storage: StorageMode,
    meta_db: Arc<Database>,
    tenant_cache: Arc<RwLock<HashMap<String, Arc<Database>>>>,
    http: reqwest::Client,
}

impl TenantDbManager {
    pub async fn connect(storage: StorageMode) -> AppResult<Self> {
        let meta_db = match &storage {
            StorageMode::Local { data_dir } => {
                tokio::fs::create_dir_all(data_dir).await?;
                tokio::fs::create_dir_all(data_dir.join("tenants")).await?;
                let meta_path = data_dir.join("kerna_meta.db");
                Builder::new_local(meta_path).build().await?
            }
            StorageMode::Turso {
                meta_url,
                meta_auth_token,
                ..
            } => {
                Builder::new_remote(meta_url.clone(), meta_auth_token.clone())
                    .build()
                    .await?
            }
        };

        let meta_db = Arc::new(meta_db);
        let conn = meta_db.connect()?;
        let _ = conn.busy_timeout(Duration::from_secs(5));
        if matches!(storage, StorageMode::Local { .. }) {
            let _ = conn
                .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
                .await;
        }
        meta::init_schema(&conn).await?;

        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("reqwest client");

        Ok(Self {
            storage,
            meta_db,
            tenant_cache: Arc::new(RwLock::new(HashMap::new())),
            http,
        })
    }

    pub fn meta_conn(&self) -> AppResult<Connection> {
        let conn = self.meta_db.connect()?;
        let _ = conn.busy_timeout(Duration::from_secs(5));
        Ok(conn)
    }

    pub async fn personal_conn(&self, user_id: &str) -> AppResult<Connection> {
        let key = format!("personal:{user_id}");
        self.tenant_conn(&key, "personal", user_id).await
    }

    pub async fn shared_conn(&self, org_id: &str) -> AppResult<Connection> {
        let key = format!("shared:{org_id}");
        self.tenant_conn(&key, "shared", org_id).await
    }

    async fn tenant_conn(
        &self,
        tenant_key: &str,
        kind: &str,
        owner_id: &str,
    ) -> AppResult<Connection> {
        if let Some(db) = self.tenant_cache.read().await.get(tenant_key).cloned() {
            let conn = db.connect()?;
            let _ = conn.busy_timeout(Duration::from_secs(5));
            return Ok(conn);
        }

        let db = self.open_or_provision_tenant(tenant_key, kind, owner_id).await?;
        let conn = db.connect()?;
        let _ = conn.busy_timeout(Duration::from_secs(5));
        if matches!(self.storage, StorageMode::Local { .. }) {
            let _ = conn
                .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
                .await;
        }
        brain::init_schema(&conn).await?;

        let mut cache = self.tenant_cache.write().await;
        cache.entry(tenant_key.to_string()).or_insert_with(|| db);
        Ok(conn)
    }

    fn local_tenant_path(&self, data_dir: &std::path::Path, kind: &str, owner_id: &str) -> PathBuf {
        let safe_id: String = owner_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        data_dir
            .join("tenants")
            .join(format!("{kind}_{safe_id}.db"))
    }

    async fn open_or_provision_tenant(
        &self,
        tenant_key: &str,
        kind: &str,
        owner_id: &str,
    ) -> AppResult<Arc<Database>> {
        match &self.storage {
            StorageMode::Local { data_dir } => {
                let path = self.local_tenant_path(data_dir, kind, owner_id);
                let meta_conn = self.meta_conn()?;
                if meta::get_tenant_db(&meta_conn, tenant_key).await?.is_none() {
                    meta::upsert_tenant_db(
                        &meta_conn,
                        &TenantDbRecord {
                            tenant_key: tenant_key.to_string(),
                            kind: kind.to_string(),
                            owner_id: owner_id.to_string(),
                            db_url: format!("file:{}", path.display()),
                            db_token: None,
                            created_at: Utc::now(),
                        },
                    )
                    .await?;
                }
                let db = Builder::new_local(path).build().await?;
                Ok(Arc::new(db))
            }
            StorageMode::Turso {
                platform_api_token,
                platform_org,
                platform_group,
                ..
            } => {
                let meta_conn = self.meta_conn()?;
                if let Some(record) = meta::get_tenant_db(&meta_conn, tenant_key).await? {
                    let db = Builder::new_remote(
                        record.db_url,
                        record.db_token.unwrap_or_default(),
                    )
                    .build()
                    .await?;
                    return Ok(Arc::new(db));
                }

                let (Some(api_token), Some(org)) = (platform_api_token, platform_org) else {
                    return Err(AppError::Internal(format!(
                        "tenant database `{tenant_key}` is not provisioned and KERNA_TURSO_API_TOKEN/KERNA_TURSO_ORG are not configured"
                    )));
                };
                let group = platform_group.as_deref().unwrap_or("default");
                let record = self
                    .provision_turso_db(api_token, org, group, tenant_key, kind, owner_id)
                    .await?;
                meta::upsert_tenant_db(&meta_conn, &record).await?;

                let db = Builder::new_remote(record.db_url, record.db_token.unwrap_or_default())
                    .build()
                    .await?;
                Ok(Arc::new(db))
            }
        }
    }

    async fn provision_turso_db(
        &self,
        api_token: &str,
        org: &str,
        group: &str,
        tenant_key: &str,
        kind: &str,
        owner_id: &str,
    ) -> AppResult<TenantDbRecord> {
        let suffix: String = owner_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(18)
            .collect::<String>()
            .to_ascii_lowercase();
        let db_name = format!("kerna-{kind}-{suffix}");

        #[derive(Deserialize)]
        struct CreateDbResp {
            database: CreatedDb,
        }
        #[derive(Deserialize)]
        struct CreatedDb {
            #[serde(rename = "Hostname")]
            hostname: String,
        }
        #[derive(Deserialize)]
        struct TokenResp {
            jwt: String,
        }

        let create_url = format!("https://api.turso.tech/v1/organizations/{org}/databases");
        let create_resp = self
            .http
            .post(&create_url)
            .bearer_auth(api_token)
            .json(&serde_json::json!({
                "name": db_name,
                "group": group,
            }))
            .send()
            .await
            .map_err(|e| AppError::External(format!("turso create db failed: {e}")))?;

        if !create_resp.status().is_success() {
            let status = create_resp.status();
            let body = create_resp.text().await.unwrap_or_default();
            return Err(AppError::External(format!(
                "turso create db returned {status}: {body}"
            )));
        }
        let created: CreateDbResp = create_resp
            .json()
            .await
            .map_err(|e| AppError::External(format!("invalid turso create db response: {e}")))?;

        let token_url = format!(
            "https://api.turso.tech/v1/organizations/{org}/databases/{db_name}/auth/tokens"
        );
        let token_resp = self
            .http
            .post(&token_url)
            .bearer_auth(api_token)
            .send()
            .await
            .map_err(|e| AppError::External(format!("turso create token failed: {e}")))?;
        if !token_resp.status().is_success() {
            let status = token_resp.status();
            let body = token_resp.text().await.unwrap_or_default();
            return Err(AppError::External(format!(
                "turso create token returned {status}: {body}"
            )));
        }
        let tok: TokenResp = token_resp
            .json()
            .await
            .map_err(|e| AppError::External(format!("invalid turso token response: {e}")))?;

        Ok(TenantDbRecord {
            tenant_key: tenant_key.to_string(),
            kind: kind.to_string(),
            owner_id: owner_id.to_string(),
            db_url: format!("libsql://{}", created.database.hostname),
            db_token: Some(tok.jwt),
            created_at: Utc::now(),
        })
    }

    /// GDPR-clean tenant database deletion: evicts cache, removes physical SQLite file (or Turso DB),
    /// and deletes registry entry.
    pub async fn delete_tenant_db(&self, kind: &str, owner_id: &str) -> AppResult<()> {
        let tenant_key = format!("{kind}:{owner_id}");
        self.tenant_cache.write().await.remove(&tenant_key);

        match &self.storage {
            StorageMode::Local { data_dir } => {
                let path = self.local_tenant_path(data_dir, kind, owner_id);
                for ext in ["", "-wal", "-shm"] {
                    let candidate = PathBuf::from(format!("{}{}", path.display(), ext));
                    if candidate.exists() {
                        let _ = tokio::fs::remove_file(candidate).await;
                    }
                }
            }
            StorageMode::Turso {
                platform_api_token,
                platform_org,
                ..
            } => {
                if let (Some(api_token), Some(org)) = (platform_api_token, platform_org) {
                    let suffix: String = owner_id
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .take(18)
                        .collect::<String>()
                        .to_ascii_lowercase();
                    let db_name = format!("kerna-{kind}-{suffix}");
                    let url = format!(
                        "https://api.turso.tech/v1/organizations/{org}/databases/{db_name}"
                    );
                    let _ = self.http.delete(&url).bearer_auth(api_token).send().await;
                }
            }
        }

        let meta_conn = self.meta_conn()?;
        meta::delete_tenant_db(&meta_conn, &tenant_key).await?;
        Ok(())
    }
}
