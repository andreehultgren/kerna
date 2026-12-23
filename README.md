# Kerna

> **Shared brain, personal brain for company AI agents.** Single-binary Rust MCP server with database-per-tenant isolation and an explicit promotion gate.

*License: **Source-Available** (not OSI open source). Free to run personally or internally; commercial hosting, deployment, installation, and consulting are reserved to Kerna. See [`LICENSE`](LICENSE).*

## Quickstart (Local Single Binary)

```bash
cargo build --release

# 1. Initialize workspace (prints bootstrap admin API token)
./target/release/kerna init

# 2. Run HTTP server (Web UI + REST API + Stateless Streamable HTTP MCP at /mcp)
./target/release/kerna serve --bind 127.0.0.1:8080
```

Open `http://127.0.0.1:8080` and sign in with your token.

## Local MCP (`stdio`)

```json
{
  "mcpServers": {
    "kerna": {
      "command": "/path/to/kerna",
      "args": ["mcp", "--user", "admin@kerna.local", "--data-dir", "./kerna-data"]
    }
  }
}
```

## Remote MCP (Streamable HTTP — Stateless)

```json
{
  "mcpServers": {
    "kerna": {
      "type": "streamable-http",
      "url": "https://your-kerna-host/mcp",
      "headers": {
        "Authorization": "Bearer krn_..."
      }
    }
  }
}
```

## Storage Modes

- **Local (default):** Isolated SQLite/libSQL files under `KERNA_DATA_DIR/tenants/` (`personal_<user>.db`, `shared_<org>.db`).
- **Turso Cloud:** Set `KERNA_TURSO_META_URL`, `KERNA_TURSO_META_TOKEN`, and optionally `KERNA_TURSO_API_TOKEN`, `KERNA_TURSO_ORG`, `KERNA_TURSO_GROUP` for automatic database-per-tenant provisioning.

## Hosting

- **Fly.io:** `fly.toml` and `Dockerfile` are preconfigured (`arn` Stockholm region, `auto_stop_machines = "suspend"`, `min_machines_running = 0`, 256 MB RAM).
- **AWS Lambda (`provided.al2023`):** Auto-detected via `AWS_LAMBDA_RUNTIME_API`; build with `deploy/lambda-deploy.sh`.
