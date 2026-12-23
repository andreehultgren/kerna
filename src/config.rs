use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum StorageMode {
    /// Isolated SQLite/libSQL database files per tenant under `data_dir`.
    Local { data_dir: PathBuf },
    /// Remote Turso Cloud databases: meta DB + database-per-tenant (auto-provisioned via Turso Platform API when configured).
    Turso {
        meta_url: String,
        meta_auth_token: String,
        /// Optional Turso Platform API credentials for automatic database-per-tenant provisioning.
        platform_api_token: Option<String>,
        platform_org: Option<String>,
        platform_group: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct Config {
    pub storage: StorageMode,
    pub bind_addr: String,
    /// Allowed Host headers for MCP Streamable HTTP (empty = allow any host, e.g. behind API Gateway).
    pub allowed_hosts: Vec<String>,
    /// Default org name used during first-run bootstrap.
    pub default_org_name: String,
    /// Optional bootstrap admin email (auto-creates org + admin + prints token on first run if DB is empty).
    pub bootstrap_admin_email: String,
    pub bootstrap_admin_name: String,
    /// Optional fixed bootstrap token (useful for local dev or deterministic deployments).
    pub bootstrap_token: Option<String>,
}

impl Config {
    pub fn from_env(data_dir: Option<PathBuf>, bind_addr: Option<String>) -> Self {
        let storage = if let (Ok(meta_url), Ok(meta_auth_token)) = (
            std::env::var("KERNA_TURSO_META_URL"),
            std::env::var("KERNA_TURSO_META_TOKEN"),
        ) {
            StorageMode::Turso {
                meta_url,
                meta_auth_token,
                platform_api_token: std::env::var("KERNA_TURSO_API_TOKEN").ok(),
                platform_org: std::env::var("KERNA_TURSO_ORG").ok(),
                platform_group: std::env::var("KERNA_TURSO_GROUP").ok(),
            }
        } else {
            let dir = data_dir
                .or_else(|| std::env::var("KERNA_DATA_DIR").ok().map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("./kerna-data"));
            StorageMode::Local { data_dir: dir }
        };

        let bind_addr = bind_addr
            .or_else(|| std::env::var("KERNA_BIND").ok())
            .unwrap_or_else(|| "127.0.0.1:8080".to_string());

        let allowed_hosts = match std::env::var("KERNA_ALLOWED_HOSTS") {
            Ok(raw) if raw.trim() == "*" => Vec::new(),
            Ok(raw) => raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            Err(_) => {
                // In AWS Lambda behind API Gateway/ALB, Host is the gateway domain.
                if std::env::var("AWS_LAMBDA_RUNTIME_API").is_ok() {
                    Vec::new()
                } else {
                    vec![
                        "localhost".into(),
                        "127.0.0.1".into(),
                        "::1".into(),
                        "0.0.0.0".into(),
                    ]
                }
            }
        };

        Self {
            storage,
            bind_addr,
            allowed_hosts,
            default_org_name: std::env::var("KERNA_ORG_NAME")
                .unwrap_or_else(|_| "Acme".to_string()),
            bootstrap_admin_email: std::env::var("KERNA_ADMIN_EMAIL")
                .unwrap_or_else(|_| "admin@kerna.local".to_string()),
            bootstrap_admin_name: std::env::var("KERNA_ADMIN_NAME")
                .unwrap_or_else(|_| "Admin".to_string()),
            bootstrap_token: std::env::var("KERNA_BOOTSTRAP_TOKEN").ok(),
        }
    }
}
