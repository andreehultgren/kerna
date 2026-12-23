# Kerna

> **Shared brain, personal brain for company AI agents.** Single-binary Rust MCP server & headless CLI with isolated databases, unified multimodal storage, time-horizon retrieval, automatic document linking, and an explicit promotion gate.

*License: **Source-Available** (not OSI open source). Free to run personally or internally; commercial hosting, deployment, installation, and consulting are reserved to Kerna. See [`LICENSE`](LICENSE).*

## Install Latest Versioned Binary

```bash
# Installs latest tested release (macOS Apple Silicon, Linux x86_64, Linux arm64)
curl -fsSL https://raw.githubusercontent.com/andreehultgren/kerna/main/install.sh | sh

# Or pin a specific release tag:
KERNA_VERSION=v0.1.0 curl -fsSL https://raw.githubusercontent.com/andreehultgren/kerna/main/install.sh | sh
```

Prebuilt archives (`kerna-darwin-arm64`, `kerna-linux-x86_64`, `kerna-linux-arm64`) and `SHA256SUMS.txt` are published automatically on every push to `main` and every `v*` tag under [GitHub Releases](https://github.com/andreehultgren/kerna/releases).

## Headless CLI Quickstart (No Frontend, No Daemon)

```bash
# 1. Initialize isolated local storage & admin user
kerna init

# 2. Dump raw unstructured text (auto-extracts title, kind, tags, expiry, and links docs)
kerna dump "# Onboarding SLA\nKickoff call within 48h. Policy expires 2027-06-30. #onboarding"

# 3. Bulk-ingest files, folders (text, images, videos + .caption.txt/.transcript.txt), or JSONL
kerna ingest --from ./docs --sensitivity public --horizon evergreen --propose --approve

# 4. SOTA hybrid + time-horizon + modality search
kerna search "onboarding kickoff" --scope all --limit 5
kerna search "partner rebate" --as-of 2026-03-01T12:00:00Z

# 5. Run the Promotion Gate from CLI
kerna promote <personal_memory_id> --sensitivity team --teams sales
kerna review --approve <promotion_id>

# 6. Inspect provenance history + connected documents, or GDPR export/erase
kerna get <memory_id>
kerna export --scope personal --user admin@kerna.local
kerna delete-personal --user employee@company.se
```

## Web UI & Headless Server

```bash
# Full server (Light/Dark Web UI + REST API + Stateless Streamable HTTP MCP at /mcp)
kerna serve --bind 127.0.0.1:8080

# Headless server (API + /mcp only, Web UI disabled)
kerna serve --no-ui --bind 127.0.0.1:8080
```

## Connect Any AI Agent (MCP)

**Local `stdio` (zero daemon):**

```json
{
  "mcpServers": {
    "kerna": {
      "command": "kerna",
      "args": ["mcp", "--user", "admin@kerna.local", "--data-dir", "./kerna-data"]
    }
  }
}
```

**Remote Streamable HTTP (Claude Code / Codex / Cursor):**

Click **Connect Agent** in the Web UI for pre-filled 1-click commands, or run:

```bash
claude mcp add --transport http kerna "https://kerna.fly.dev/mcp" \
  --header "Authorization: Bearer <your_token>"
```

MCP tools: `dump_knowledge`, `remember_personal`, `search_memory`, `get_memory`, `list_memories`, `propose_promotion`, `review_promotion`, `supersede_memory`, `brain_status`.

## Core Capabilities

- **Database-per-tenant isolation** — separate SQLite/libSQL (or Turso Cloud) database per personal brain and per shared company brain.
- **Unified multimodal format** — `text`, `image`, `video`, `audio`, and `document` blocks share one schema with content-addressed `memory_blobs`.
- **Bi-temporal time horizons** — `ephemeral`, `tactical`, `strategic`, `evergreen` decay curves plus `valid_from`/`valid_until` and `as_of` point-in-time queries.
- **Auto-connect & contextual retrieval** — contextual chunking, FTS5 BM25 + optional BYOK embeddings & cross-encoder reranking, MMR diversity, and automatic `memory_links`.
- **Promotion gate** — everything starts private; shared promotion requires human approval or explicit rules, with default hard-blocks on sensitive tags (`salary`, `payroll`, `secret`, `private`).

## Storage Modes

- **Local (default):** Isolated SQLite/libSQL files under `KERNA_DATA_DIR/tenants/` (`personal_<user>.db`, `shared_<org>.db`).
- **Turso Cloud:** Set `KERNA_TURSO_META_URL`, `KERNA_TURSO_META_TOKEN`, and optionally `KERNA_TURSO_API_TOKEN`, `KERNA_TURSO_ORG`, `KERNA_TURSO_GROUP` for automatic database-per-tenant provisioning.

## Hosting & CI/CD

- **Fly.io:** Auto-deploys on every push to `main` via `.github/workflows/fly-deploy.yml` (`fra`, persistent volume, scale-to-zero).
- **Versioned Binary Releases:** Auto-builds and publishes `darwin-arm64`, `linux-x86_64`, and `linux-arm64` binaries on every push to `main` and every `v*` tag via `.github/workflows/release.yml`.
- **AWS Lambda (`provided.al2023`):** Auto-detected via `AWS_LAMBDA_RUNTIME_API`; build with `deploy/lambda-deploy.sh`.

## Build From Source

```bash
cargo test
cargo build --release
```
