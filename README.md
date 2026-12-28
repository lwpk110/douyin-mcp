# content-mcp (`douyin-mcp`)

English | [简体中文](README.zh-CN.md)

Multi-platform **Content Platform MCP + Web-to-MCP** Rust workspace (ADR-0002) with a **control-plane MCP server** (`content-mcp-server`), **outbound reverse-WebSocket execution node** (`content-mcp-node`), **5 built-in platform plugins**, **declarative YAML/JSON hot-reload engine**, **Web-to-MCP recorder/refiner**, **external MCP plugin mounting**, and the backwards-compatible **`douyin-mcp-local`** bridge.

> **User & Scenario Guide**: For full client integration steps and 6 real-world Douyin scenario playbooks, see [`docs/USAGE_GUIDE.md`](docs/USAGE_GUIDE.md) ([简体中文](docs/USAGE_GUIDE.zh-CN.md)).

---

## Content Platform MCP + Web-to-MCP Architecture (Phase 1–3)

```text
+---------------------------------------------------------------------------------+
| MCP Hosts (Claude Desktop / Cursor / Cherry Studio / Custom Agents)             |
+----------------------------------------+----------------------------------------+
                                         | Streamable HTTP / SSE (Bearer API Key)
                                         | or stdio (--stdio)
                                         v
+---------------------------------------------------------------------------------+
| content-mcp-server (Control Plane + Node Hub + SQLite Storage)                  |
|  - Unified Tools: platform_list, plugin_list, node_list, account_auth_{start,   |
|    status}, content_publish{,_status,_resume,_cancel}, legacy douyin_* aliases  |
|  - Web-to-MCP Tools: recorder_session_{start,stop}, recorder_export_template,   |
|    plugin_declarative_{validate,register,reload}                                |
|  - Account-to-Node Affinity, Idempotency Key Deduplication, Serial Account Lock |
+----------------------------------------+----------------------------------------+
                                         ^ Outbound Reverse WebSocket (/ws/node)
                                         |
+---------------------------------------------------------------------------------+
| content-mcp-node (Execution Node — Isolated 0700 Profiles & AES-256-GCM Creds)  |
|  - Built-in Plugins: douyin, xiaohongshu (xhs), baijiahao (bjh),                |
|    wechat_mp (mp), wechat_channels (channels/sph)                               |
|  - Three-Tier Executor: L1 Official API -> L2 Network Protocol -> L3 CDP DOM    |
|  - Hard Compliance Rule: Captcha / SMS / Risk Control => NeedsIntervention      |
|    (never bypass, never auto-fallback on InterventionRequired)                  |
|  - Extensions: Declarative YAML/JSON Hot-Reload + External MCP (stdio / HTTP)   |
+---------------------------------------------------------------------------------+
```

### Built-in Platform Matrix

| Platform | ID (Aliases) | Video | ImageText | Article | Modes | Tiers |
| :--- | :--- | :---: | :---: | :---: | :--- | :--- |
| **Douyin (抖音)** | `douyin` (`dy`) | ✅ | ✅ (decl) | — | `publish_now` | L1 (read-only) → L3 CDP DOM |
| **Xiaohongshu (小红书)** | `xiaohongshu` (`xhs`) | ✅ | ✅ | — | `publish_now`, `draft`, `scheduled` | L2 Protocol → L3 CDP DOM |
| **Baijiahao (百家号)** | `baijiahao` (`bjh`) | ✅ | ✅ | ✅ (MD/HTML) | `publish_now`, `draft`, `scheduled` | L2 Protocol → L3 CDP DOM |
| **WeChat Official Account (微信公众号)** | `wechat_mp` (`mp`) | — | ✅ | ✅ (WeChat HTML) | `publish_now`, `draft`, `scheduled` | L1 OpenAPI → L2 Protocol → L3 CDP DOM |
| **WeChat Channels (微信视频号)** | `wechat_channels` (`channels`, `sph`) | ✅ | ✅ | — | `publish_now`, `draft`, `scheduled` | L2 Protocol → L3 CDP DOM |

### Workspace Crates (Phase 1–3)

| Crate | Role |
| :--- | :--- |
| `content-mcp-core` | Domain models (`ContentKind`, `PublishMode`, `ExecutionTier`), `PlatformPlugin` trait, `TierExecutor`, `PluginRegistry`, `MediaCache`, `SecretCipher` (AES-256-GCM), `resolve_platform_alias`. |
| `content-mcp-storage` | SQLite persistence (`tenants`, `api_keys`, `nodes`, `accounts`, `auth_sessions`, `publish_tasks`). |
| `content-mcp-server` | Control-plane MCP server (Streamable HTTP/SSE + stdio) and reverse-WS `NodeHub`. |
| `content-mcp-node` | Execution node registering all 5 built-in plugins, declarative packs, and external MCP plugins. |
| `content-mcp-plugin-douyin` | Douyin plugin wrapping `douyin-mcp-browser`. |
| `content-mcp-plugin-xiaohongshu` | Xiaohongshu (`xhs`) plugin with L2 protocol, L3 DOM fallback, `0700` profiles, and intervention pause/resume. |
| `content-mcp-plugin-baijiahao` | Baijiahao (`bjh`) plugin with `Article` Markdown/HTML normalization, embedded media, L2/L3 fallback. |
| `content-mcp-plugin-wechat` | `WechatMpPlugin` (`mp`, L1 official OpenAPI + L2/L3 fallback) and `WechatChannelsPlugin` (`channels`/`sph`). |
| `content-mcp-declarative` | Hot-reloadable YAML/JSON declarative plugin engine (L2 protocol + L3 DOM fallback). |
| `content-mcp-recorder` | Web-to-MCP recording, HAR/CDP ingestion, refinement, and static/dry-run verification. |
| `content-mcp-external-plugin` | Out-of-process external MCP plugin mounting over `stdio` and Streamable HTTP. |
| `douyin-mcp-common` / `browser` / `cloud` / `local` | Existing Douyin official CLI bridge, browser publish engine, and cloud value-add server (100% backwards-compatible). |

### Build & Run (Multi-Platform Control Plane + Node)

> Note: Requires Rust `1.88+` (e.g. `cargo +1.93.0` if an older default toolchain is installed).

```bash
# Build entire workspace
cargo build --workspace

# 1. Start control plane (Streamable HTTP /mcp + reverse WS /ws/node)
cargo run -p content-mcp-server -- \
  --bind 127.0.0.1:8080 \
  --db-path ./content-mcp.db \
  --node-token dev-node-token \
  --bootstrap-tenant default \
  --bootstrap-api-key sk-demo-key \
  --declarative-dir ./examples/plugins

# 2. Start execution node (connects outbound to /ws/node with all 5 built-in plugins)
cargo run -p content-mcp-node -- \
  --server-url ws://127.0.0.1:8080/ws/node \
  --node-id local-node-1 \
  --token dev-node-token

# Optional: configure WeChat Official Account L1 OpenAPI on the node
WECHAT_MP_APP_ID=wx_xxx WECHAT_MP_APP_SECRET=sec_xxx \
  cargo run -p content-mcp-node -- --server-url ws://127.0.0.1:8080/ws/node --token dev-node-token

# 3. Legacy standalone Douyin bridge (still fully supported)
cargo run -p douyin-mcp-local -- --profile default
```

### Web-to-MCP Quickstart (Record → Refine → Hot-Reload)

```text
1. recorder_session_start({ "target_url": "https://cms.example.com" })
2. recorder_session_stop({ "session_id": "...", "har_json": "..." })
3. recorder_export_template({ "session_id": "...", "plugin_id": "my_cms", "display_name": "My CMS", "format": "yaml" })
4. plugin_declarative_validate({ "manifest": "<yaml>", "sample_input": { "title": "Hello" } })
5. plugin_declarative_register({ "manifest": "<yaml>", "persist": true })
```

See [`examples/plugins/generic-cms.yaml`](examples/plugins/generic-cms.yaml) for a complete declarative plugin manifest example. External MCP plugins can be mounted via `--external-plugins-config <file.yaml>` on either `content-mcp-server` or `content-mcp-node`.

---

## Legacy Federated Architecture (`douyin-mcp-local` + `douyin-mcp-cloud`)

```text
+-----------------------------------------------------------------------------------+
| MCP Host (Claude Desktop / Cursor / Cherry Studio / MCP Inspector)                |
+-----------------------------------------+-----------------------------------------+
                                          | stdio (JSON-RPC)
                                          v
+-----------------------------------------------------------------------------------+
| douyin-mcp-local (Local Official Bridge + Federated Client)                       |
|                                                                                   |
|  1. CLI Locator & Dynamic Probe (--version, --help, subcommand --help)            |
|  2. Credential Isolation: OS Native Encrypted Store (or --profile auth dir)       |
|  3. Dual-Channel QR Login: MCP ImageContent PNG + 127.0.0.1:0/login/<nonce>       |
|  4. 16 Local Tools: status, auth_{login,complete,logout}, video_{list,text,       |
|     breakdown}, user_favorites, resolve_share_link, snapshot_{capture,diff},      |
|     write_action (allowlists publish create: preview -> confirm_token -> execute),|
|     and publish_{video,status,resume,cancel} (self-hosted browser publish bot)    |
|  5. 2 Resources: douyin://capabilities, douyin://snapshots/latest                 |
|                                                                                   |
|  [Privacy Boundary: NEVER transmits local Douyin tokens, auth paths, or env vars] |
+-----------------------------------------+-----------------------------------------+
                                          | Streamable HTTP + Bearer Token (3s timeout,
                                          | graceful degradation on 401/offline)
                                          v
+-----------------------------------------------------------------------------------+
| douyin-mcp-cloud (Remote VPS Value-Add MCP Server)                                |
|                                                                                   |
|  1. Axum Bearer Auth Middleware (401 on missing/invalid, SubscriberContext tier)  |
|  2. 4 Tier-Gated Tools + 4 MCP Prompts (per-session/per-token quota):             |
|     - pro_list_skills (catalog metadata only; never dumps all SOP bodies)         |
|     - pro_load_skill (tier check + quota consumption)                             |
|     - pro_get_custom_plan (niche + goal + sanitized account metrics -> 3 phases)  |
|     - pro_analyze_breakdown (clean spoken transcript_text + stats -> 5-step)     |
|  3. Endpoints: GET /health, POST/GET/DELETE /mcp                                  |
+-----------------------------------------------------------------------------------+
```

### Workspace Layout

| Crate | Role |
| :--- | :--- |
| [`crates/douyin-mcp-common`](crates/douyin-mcp-common) | Strictly sanitized shared domain models (`VideoItem`, `TranscriptResult`, `CapabilityMatrix`, `SnapshotRecord`, `SnapshotDiff`, `SkillSummary`, `CustomPlanRequest`, `ViralBreakdownAnalysis`) and error types. Zero secrets/tokens. |
| [`crates/douyin-mcp-cloud`](crates/douyin-mcp-cloud) | Remote Streamable HTTP MCP server (`rmcp 3.12.1`, `axum`, `tokio`) providing Bearer auth (`free` / `pro` / `enterprise`), 4 tier-gated Skills exposed as both Tools (`pro_*`) and MCP Prompts, custom growth plans, and 5-step viral breakdown engine. |
| [`crates/douyin-mcp-browser`](crates/douyin-mcp-browser) | Self-hosted Rust CDP browser publish engine (`chromiumoxide`), headed-only Creator Center QR login sniffer, human-like interaction primitives, layered selector ruleset, isolated per-account profiles/locks, and crash-safe 10-state persisted publish job manager ([ADR-0001](docs/adr/0001-self-hosted-browser-publish-bot.md)). |
| [`crates/douyin-mcp-local`](crates/douyin-mcp-local) | Local stdio MCP server (`rmcp 3.12.1`) exposing 16 `douyin_*` tools (including 4 async browser publish tools) and 2 `douyin://` resources wrapping `douyin-open-cli`, dual-channel QR login, WriteGuard, local snapshots, `publish` CLI subcommands, federated cloud client with 3s graceful degradation, plus `mock-douyin-open-cli` binary for offline verification. |

---

## Quickstart

### Prerequisites

- **Rust `1.88.0+`** (pure Rust `rustls` + `ring`, zero C/CGO/OpenSSL/CMake runtime dependency)
- **Optional — `douyin-open-cli >= 1.0.12`**: only required for live Douyin account calls (not needed for offline Mock testing)
- **Optional — Node.js (`npx`)**: for interactive tool testing with MCP Inspector

### Clone & Build

```bash
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

### Minimal 2-Step Run

> All `demo-*` tokens below are non-production placeholders. Because `douyin-mcp-local` communicates via **stdio MCP JSON-RPC**, launch it from an MCP host (Claude Desktop, Cursor, Cherry Studio) or [MCP Inspector](#interactive-debugging-with-mcp-inspector) rather than typing raw commands into stdin.

#### Option A: Offline Mock + Local Cloud (Zero Douyin Login Needed)

1. **Terminal 1 — Start `douyin-mcp-cloud`:**

**Windows (PowerShell):**
```powershell
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

**macOS / Linux (Bash):**
```bash
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

2. **Terminal 2 — Start `douyin-mcp-local` with `mock-douyin-open-cli` (via MCP Inspector):**

**Windows (PowerShell):**
```powershell
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe `
  --cli-path .\target\debug\mock-douyin-open-cli.exe `
  --profile offline-demo `
  --no-browser
```

**macOS / Linux (Bash):**
```bash
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --profile offline-demo \
  --no-browser
```

#### Option B: Live `douyin-open-cli` Local-Only (No Cloud Needed)

1. Verify the official CLI is available:

```bash
douyin-open-cli --version
# Expected: douyin-open-cli 1.0.12 (or newer)
```

2. Start `douyin-mcp-local` in read-only local-only mode (omit `--cloud-url` / `--cloud-token`):

**Windows (PowerShell):**
```powershell
.\target\debug\douyin-mcp-local.exe --read-only
# Or inspect interactively:
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash):**
```bash
./target/debug/douyin-mcp-local --read-only
# Or inspect interactively:
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only
```

---

## Local Development Startup

For day-to-day Rust development without manually re-invoking prebuilt binaries, use a **two-terminal `cargo run` workflow**.

> **Logging note**: Both `douyin-mcp-cloud` and `douyin-mcp-local` route `tracing` logs (`RUST_LOG=debug`) to **`stderr`**. On `douyin-mcp-local`, **`stdout` stays strictly reserved for stdio MCP JSON-RPC** frames so debug logging never corrupts the protocol stream.

### Terminal 1: Start `douyin-mcp-cloud` with Debug Logs & Verify `/health`

**Windows (PowerShell):**
```powershell
$env:RUST_LOG = "debug"
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787

# In another shell, verify health:
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
```

**macOS / Linux (Bash):**
```bash
RUST_LOG=debug \
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787

# In another shell, verify health:
curl -fsS http://127.0.0.1:8787/health
```

### Terminal 2: Start `douyin-mcp-local` via `cargo run`

Choose one of the three dev modes below:

1. **Mock CLI dev mode** (build `mock-douyin-open-cli` first if you haven't run `cargo build --workspace`):

**Windows (PowerShell):**
```powershell
cargo build -p douyin-mcp-local --bin mock-douyin-open-cli
$env:RUST_LOG = "debug"
cargo run -p douyin-mcp-local -- `
  --cli-path .\target\debug\mock-douyin-open-cli.exe `
  --profile dev-mock `
  --no-browser `
  --cloud-url http://127.0.0.1:8787/mcp `
  --cloud-token demo-pro-key
```

**macOS / Linux (Bash):**
```bash
cargo build -p douyin-mcp-local --bin mock-douyin-open-cli
RUST_LOG=debug cargo run -p douyin-mcp-local -- \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --profile dev-mock \
  --no-browser \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

2. **Live `douyin-open-cli` dev mode** (federated with Terminal 1 cloud):

**Windows (PowerShell):**
```powershell
$env:RUST_LOG = "debug"
cargo run -p douyin-mcp-local -- `
  --no-browser `
  --cloud-url http://127.0.0.1:8787/mcp `
  --cloud-token demo-pro-key
```

**macOS / Linux (Bash):**
```bash
RUST_LOG=debug cargo run -p douyin-mcp-local -- \
  --no-browser \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

3. **Local-only dev mode (no cloud)**:

**Windows (PowerShell):**
```powershell
$env:RUST_LOG = "debug"
cargo run -p douyin-mcp-local -- --read-only
```

**macOS / Linux (Bash):**
```bash
RUST_LOG=debug cargo run -p douyin-mcp-local -- --read-only
```

### Interactive Debugging with MCP Inspector

Requires Node.js (`npx`). You can inspect either the built binary or `cargo run -q` directly:

**Windows (PowerShell):**
```powershell
$env:RUST_LOG = "debug"
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --no-browser
# Or run via Cargo during active iteration:
npx @modelcontextprotocol/inspector cargo run -q -p douyin-mcp-local -- --no-browser
```

**macOS / Linux (Bash):**
```bash
RUST_LOG=debug \
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --no-browser
# Or run via Cargo during active iteration:
RUST_LOG=debug DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" DOUYIN_PRO_TOKEN="demo-pro-key" \
  npx @modelcontextprotocol/inspector cargo run -q -p douyin-mcp-local -- --no-browser
```

### Dev Verification Loop

Run formatting, lint checks, full workspace tests, and targeted federation end-to-end tests before pushing:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p douyin-mcp-local --test e2e_federation
```

---

## CLI Configuration

### `douyin-mcp-cloud` Flags & Environment Variables

| Flag | Env Var | Default | Description |
| :--- | :--- | :--- | :--- |
| `--bind` | `DOUYIN_CLOUD_BIND` | `127.0.0.1:8787` | Listen address (supports `:0` ephemeral port; use `0.0.0.0:8787` behind a reverse proxy). |
| `--tokens` | `DOUYIN_CLOUD_TOKENS` | *(required)* | Comma-separated `<token>:<tier>` pairs (`free`, `pro`, `enterprise`). |
| `--allowed-hosts` | `DOUYIN_CLOUD_ALLOWED_HOSTS` | loopback + bind host | Comma-separated allowed `Host` headers (or `*` behind reverse proxy). |
| `--quota-free` | — | `3` | Per-session/per-token skill load limit for `free` tier. |
| `--quota-pro` | — | `50` | Per-session/per-token skill load limit for `pro` tier. |
| `--quota-enterprise` | — | `500` | Per-session/per-token skill load limit for `enterprise` tier. |

Endpoints:
- Health check: `GET http://127.0.0.1:8787/health`
- Streamable HTTP MCP: `POST/GET/DELETE http://127.0.0.1:8787/mcp` (requires `Authorization: Bearer <token>`)

### `douyin-mcp-local` Flags & Environment Variables

| Flag | Env Var | Default | Description |
| :--- | :--- | :--- | :--- |
| `--cli-path` | `DOUYIN_OPEN_CLI_BIN` | auto-located | Path to `douyin-open-cli` (falls back to `PATH`, then `%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe` on Windows or `~/.local/bin/douyin-open-cli` on macOS/Linux). |
| `--profile` | `DOUYIN_PROFILE` | *(unset)* | Isolates auth under `<data-dir>/profiles/<name>/auth` (`DOUYIN_OPEN_CLI_AUTH_DIR`, `0700` on Unix) and sets a plaintext warning in `douyin_status`. Omit to keep OS native encrypted credential storage. |
| `--data-dir` | `DOUYIN_MCP_DATA_DIR` | OS local data dir | Overrides storage root for snapshots and profile directories. |
| `--cloud-url` | `DOUYIN_PRO_URL` | *(unset)* | Remote `douyin-mcp-cloud` `/mcp` URL. |
| `--cloud-token` | `DOUYIN_PRO_TOKEN` | *(unset)* | Bearer subscription token for `douyin-mcp-cloud`. |
| `--read-only` | — | `false` | Disables and rejects write tools (`douyin_auth_logout`, `douyin_write_action`, `douyin_publish_video`, `douyin_publish_resume`, `douyin_publish_cancel`) and write `publish` CLI subcommands (`douyin_publish_status` / `publish status` remain available). |
| `--no-browser` | — | `false` | Skips auto-opening the system browser on `douyin_auth_login`. |
| `--cloud-timeout-ms` | — | `3000` | Federation connect timeout in ms (min `100`). Local tools stay 100% available if cloud is unset, returns `401`, or times out. |
| `--cli-timeout-ms` | — | `15000` | Subprocess timeout in ms for `douyin-open-cli` (min `500`). |
| — | `DOUYIN_CHROME_PATH` / `DOUYIN_CHROME_BIN` | auto-discovered | Optional override path to a local Google Chrome / Chromium executable for self-hosted browser publishing (falls back to `CHROME_PATH`, standard OS install paths, and `PATH`). |

### Self-Hosted Browser Publish CLI Subcommands (`douyin-mcp-local publish`)

When invoked with the `publish` subcommand instead of stdio MCP mode, `douyin-mcp-local` runs the self-hosted headed Chrome publish workflow directly against Douyin Creator Center (see [ADR-0001](docs/adr/0001-self-hosted-browser-publish-bot.md) and [`docs/USAGE_GUIDE.md`](docs/USAGE_GUIDE.md#self-hosted-browser-video-publishing)):

```bash
# Submit a publish job (launches headed Chrome with isolated profile for --account-id)
douyin-mcp-local publish start \
  --account-id creator_main \
  --video /path/to/demo.mp4 \
  --title "Rust MCP Self-Hosted Publish Demo" \
  --caption "Automated Creator Center upload with human-like pacing" \
  --hashtag Rust --hashtag Douyin \
  --visibility public

# Optional: attach to an existing Chrome instance or return immediately without waiting
douyin-mcp-local publish start \
  --account-id creator_main \
  --video /path/to/demo.mp4 \
  --title "Demo" \
  --cdp-endpoint http://127.0.0.1:9222 \
  --no-wait

# Query persisted status, stage history, guidance, and diagnostic bundle paths
douyin-mcp-local publish status --job-id <job_id>

# Resume a job paused in needs_intervention (e.g. after QR login or CAPTCHA)
douyin-mcp-local publish resume --job-id <job_id>

# Cancel a job in a cancellable state (refuses cancelling publishing/published jobs)
douyin-mcp-local publish cancel --job-id <job_id>
```

> Passing `--read-only` rejects `publish start`, `publish resume`, and `publish cancel` while still allowing `publish status`.

---

## Local Testing Guide

For a full step-by-step walkthrough (including `mock-douyin-open-cli` helper flags and the end-to-end tool checklist), see [`docs/LOCAL_TESTING.md`](docs/LOCAL_TESTING.md).

> All `demo-*` tokens below are non-production placeholders.

### Mode 1: Offline Testing (`mock-douyin-open-cli` + Local `douyin-mcp-cloud`)

Start `douyin-mcp-cloud` with demo tokens and verify `/health`:

**Windows (PowerShell):**
```powershell
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
# In another terminal:
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
```

**macOS / Linux (Bash):**
```bash
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
# In another terminal:
curl -fsS http://127.0.0.1:8787/health
```

Run `douyin-mcp-local` against `mock-douyin-open-cli` (with `--cli-path`, `--profile`, `--no-browser`):

**Windows (PowerShell):**
```powershell
cargo build --workspace
.\target\debug\douyin-mcp-local.exe `
  --cli-path .\target\debug\mock-douyin-open-cli.exe `
  --profile offline-demo `
  --no-browser `
  --cloud-url http://127.0.0.1:8787/mcp `
  --cloud-token demo-pro-key
```

**macOS / Linux (Bash):**
```bash
cargo build --workspace
./target/debug/douyin-mcp-local \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --profile offline-demo \
  --no-browser \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

### Mode 2: Local-Only Testing (Real `douyin-open-cli >= 1.0.12`, No Cloud)

Omit `DOUYIN_PRO_URL` / `--cloud-url` and `DOUYIN_PRO_TOKEN` / `--cloud-token`:

**Windows (PowerShell):**
```powershell
douyin-open-cli --version
.\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash):**
```bash
douyin-open-cli --version
./target/debug/douyin-mcp-local --read-only
```

- **Credential storage**: Omit `--profile` to keep the OS native encrypted store (`credential_storage: "os_native_encrypted_store"`). Passing `--profile <name>` switches to `DOUYIN_OPEN_CLI_AUTH_DIR` (`credential_storage: "profile_auth_dir"`) and surfaces a plaintext storage warning in `douyin_status`.
- **Read-only mode**: `--read-only` disables `douyin_auth_logout` and `douyin_write_action`.
- **`1.0.12` self-only `video text`**: Querying another creator's video via `douyin_video_text` / `douyin_video_breakdown` returns `err_no = 28001007` (`只能查自己的视频`), mapped to `transcript_status: "restricted"`.

### Mode 3: Full Federated Testing (Real `douyin-open-cli 1.0.12` + `douyin-mcp-cloud`)

Start `douyin-mcp-cloud` (locally or on a VPS with `--bind 0.0.0.0:8787 --allowed-hosts mcp.example.com`) and launch `douyin-mcp-local` from an MCP client or MCP Inspector:

**Windows (PowerShell — MCP Inspector):**
```powershell
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --no-browser
```

**macOS / Linux (Bash — MCP Inspector):**
```bash
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --no-browser
```

---

## Sample MCP Client Configurations

> For step-by-step client integration instructions, Windows path escaping tips, MCP Inspector verification, and 6 real-world scenario playbooks, see [`docs/USAGE_GUIDE.md`](docs/USAGE_GUIDE.md) ([简体中文](docs/USAGE_GUIDE.zh-CN.md)).

### Claude Desktop (`claude_desktop_config.json`)

```json
{
  "mcpServers": {
    "douyin-mcp": {
      "command": "/absolute/path/to/douyin-mcp-local",
      "args": ["--no-browser"],
      "env": {
        "DOUYIN_PRO_URL": "http://127.0.0.1:8787/mcp",
        "DOUYIN_PRO_TOKEN": "demo-pro-key"
      }
    }
  }
}
```

### Cursor (`.cursor/mcp.json`)

```json
{
  "mcpServers": {
    "douyin-mcp": {
      "command": "C:\\path\\to\\douyin-mcp-local.exe",
      "args": ["--read-only"],
      "env": {
        "DOUYIN_OPEN_CLI_BIN": "C:\\Users\\<you>\\AppData\\Local\\douyin-open-cli\\bin\\douyin-open-cli.exe",
        "DOUYIN_PRO_URL": "https://mcp.example.com/mcp",
        "DOUYIN_PRO_TOKEN": "<your-subscription-token>"
      }
    }
  }
}
```

### Cherry Studio (MCP JSON)

```json
{
  "mcpServers": {
    "douyin-mcp": {
      "type": "stdio",
      "command": "/usr/local/bin/douyin-mcp-local",
      "args": [],
      "env": {
        "DOUYIN_PRO_URL": "https://mcp.example.com/mcp",
        "DOUYIN_PRO_TOKEN": "<your-subscription-token>"
      }
    }
  }
}
```

---

## MCP Tools, Resources & Prompts Reference

### Local Tools (`douyin-mcp-local` — 16 tools)

| Tool | Key Input Parameters | Behavior & Notes |
| :--- | :--- | :--- |
| `douyin_status` | *(none)* | Returns `cli_version`, `cli_path`, `cli_source`, `read_only`, `profile`, `credential_storage` (`os_native_encrypted_store` \| `profile_auth_dir`), `profile_warning`, `capabilities`, `auth`, and `federation`. |
| `douyin_auth_login` | *(none)* | Starts dual-channel QR login: MCP `ImageContent` PNG + ephemeral `http://127.0.0.1:<port>/login/<nonce>` URL + official CLI guide link. |
| `douyin_auth_complete` | *(none)* | Polls pending login once under the shared auth mutex and shuts down the ephemeral QR HTTP server when completed. |
| `douyin_auth_logout` | *(none)* | Logs out local session. Disabled/rejected under `--read-only`. |
| `douyin_video_list` | `min_time?`, `max_time?`, `cursor?`, `count?` (`1-30`) | Converts ISO-8601 / Unix seconds to milliseconds; forwards `cursor` to `--max-time` when `max_time` is omitted. |
| `douyin_video_text` | `item_id` *(required)* | Runs `video text --video-id <item_id>`. Maps `err_no=28001007` to `transcript_status: "restricted"` or `"missing"` while preserving `err_no`, `err_msg`, `log_id`. |
| `douyin_user_favorites` | `min_time?`, `max_time?`, `cursor?`, `count?` (`1-30`) | Converts ISO-8601 / Unix seconds to microseconds; forwards `cursor` to `--max-time`; reports `filtered_count` and `filtered_reasons`. |
| `douyin_resolve_share_link` | `input` *(required)* | Extracts URL from share copy / short link (`v.douyin.com/...`) / canonical URL / `item_id` via non-redirecting HTTP HEAD (`Policy::none()`). |
| `douyin_video_breakdown` | `input` *(required)* | Resolves `input`, runs `video text --video-id`, splits clean `spoken_text` from `frame_urls`, and computes `effective_char_count`. |
| `douyin_snapshot_capture` | `cursor?`, `count?` (`1-30`) | Persists sanitized video engagement metrics under `<data-dir>/snapshots/`. |
| `douyin_snapshot_diff` | `baseline_snapshot_id?`, `current_snapshot_id?` | Compares two snapshots (defaults to previous vs latest) and reports per-video deltas, `new_video_count`, and `surging_video_count`. |
| `douyin_write_action` | `command` (`["publish", "create"]`), `payload`, `mode?` (`"preview"` \| `"execute"`), `confirm_token?` | Two-phase WriteGuard: `mode="preview"` runs `--dry-run` and mints a 5-minute single-use `wct_*` `confirm_token` bound by SHA-256 to `(profile, command, payload)`; `mode="execute"` consumes the token and runs `--yes` once (never auto-retries on timeout/uncertain outcome). Hidden when `--read-only` or when `supports_write_commands` is `false`. |
| `douyin_publish_video` | `video_path` *(required)*, `title` *(required)*, `caption?`, `hashtags?`, `visibility?` (`"public"` \| `"friends"` \| `"private"`), `account_id?` (`"default"`), `idempotency_key?`, `cdp_endpoint?` | Submits an async self-hosted browser video publish job to Douyin Creator Center (ADR-0001). Returns `job_id`, `idempotency_key`, and initial state immediately; deduplicates identical submissions. Hidden/rejected under `--read-only`. |
| `douyin_publish_status` | `job_id` *(required)* | Read-only query returning persisted job state, transition history, `intervention_guidance`, sanitized diagnostic bundle paths, and optional non-blocking `douyin-open-cli` readback. Available even under `--read-only`. |
| `douyin_publish_resume` | `job_id` *(required)* | Resumes a job paused in `needs_intervention` after human login/CAPTCHA resolution. For uncertain post-publish states (`publishing` / `verifying`), checks `/creator-micro/content/manage` first and never blindly double-clicks Publish. Hidden/rejected under `--read-only`. |
| `douyin_publish_cancel` | `job_id` *(required)* | Cancels a publish job in a cancellable state (`pending`..`checking`, `needs_intervention`). Strictly refuses cancelling `publishing`, `published`, `failed`, or `cancelled` jobs. Hidden/rejected under `--read-only`. |

### Cloud Federated Tools (`douyin-mcp-cloud` — 4 tools)

| Tool | Key Input Parameters | Behavior & Notes |
| :--- | :--- | :--- |
| `pro_list_skills` | `tier_filter?` (`"free"` \| `"pro"` \| `"enterprise"`) | Lists skill metadata (`accessible`, `tier`) and quota status without dumping full SOP bodies. |
| `pro_load_skill` | `skill_id` *(required)* | Returns full SOP markdown and checklist; enforces tier access and consumes per-session/per-token quota. |
| `pro_get_custom_plan` | `niche` *(required)*, `goal` *(required)*, `account_summary?`, `horizon_days?` | Generates a structured multi-phase execution plan (`horizon_days` defaults to `14`) from sanitized metrics. |
| `pro_analyze_breakdown` | `transcript_text` *(required)*, `title?`, `stats?`, `niche?` | Produces a deterministic 5-step viral breakdown, `hook_score`, `reusable_opening_hooks`, and `cta_templates`. |

### MCP Prompts (`douyin-mcp-cloud` — 4 prompts, federated by `douyin-mcp-local`)

All 4 cloud skills are also exposed via `prompts/list` and `prompts/get` (accepting an optional `topic` argument and enforcing tier + quota):

| Prompt Name | Required Tier | Description |
| :--- | :--- | :--- |
| `viral_breakdown_sop` | `free` | 5-step viral video breakdown SOP (hooks, retention, value density, CTA). |
| `account_review_sop` | `pro` | Periodic account review and follower-growth diagnosis using snapshots. |
| `favorites_curation_sop` | `pro` | High-engagement inspiration mining from public favorites (`filtered_count` aware). |
| `enterprise_matrix_sop` | `enterprise` | Multi-account matrix coordination, AB hook testing, and WriteGuard compliance. |

### MCP Resources (`douyin-mcp-local` — 2 resources)

| URI | MIME Type | Contents |
| :--- | :--- | :--- |
| `douyin://capabilities` | `application/json` | Probed `douyin-open-cli` `CapabilityMatrix`, `cli_source`, `profile`, `profile_warning`, `read_only`, and `federation` status. |
| `douyin://snapshots/latest` | `application/json` | Latest locally captured `SnapshotMeta` summary (`available`, `latest`). |

---

## Verification & Protocol Notes

### Automated Workspace Verification

Run formatting, lint checks, unit tests, and end-to-end stdio + Streamable HTTP integration tests:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Verified `douyin-open-cli 1.0.12` Protocol Notes

- **Double-envelope OpenAPI JSON**: OpenAPI responses wrap business status and data inside an outer envelope (`{ "ok": true|false, "data": { "err_no": 0, "err_msg": "...", "log_id": "...", "data": { ... } }, "meta": { "schema_version": "1" } }`). `auth status` reports `data.logged_in`, `data.credential_status`, `data.missing_scopes`, `data.reauthorization_required`, and `data.requested_scopes`.
- **Pagination via `Cursor` -> `--max-time` & `--count` range `1-30`**: Neither `video list` nor `user favorites` accepts `--cursor`. Both accept `--count` in `1..=30` and return a numeric `Cursor`; the next page forwards `Cursor` into `--max-time` (milliseconds for `video list`, microseconds for `user favorites`) while explicit `max_time` takes precedence. Filtered items are reported via `FilterReason` (`filtered_reasons` map + `filtered_count`), and `user favorites` / `video list` items carry nested `ItemInfo.{BaseInfo, ShareInfo, StatisticsInfo}`.
- **`video text --video-id` & `1.0.12` self-only scoping**: Transcript lookup invokes `douyin-open-cli video text --video-id <id>` (not `--item-id`). In `1.0.12`, `video text` is scoped to the authenticated user's own videos: querying another creator's video returns `ok: false` with `data.err_no=28001007` and `data.err_msg="只能查自己的视频"`, which maps to `transcript_status: "restricted"` (while unavailable items map to `transcript_status: "missing"`), preserving `err_no`, `err_msg`, and `log_id`.

### Live `douyin-open-cli` Verification Steps

1. Install official `douyin-open-cli` (`>= 1.0.12`) and verify `douyin-open-cli --version` succeeds.
2. Optionally start `douyin-mcp-cloud` locally or point `DOUYIN_PRO_URL` / `DOUYIN_PRO_TOKEN` at your VPS endpoint.
3. Configure your MCP client (or run via MCP Inspector) with `douyin-mcp-local` (omit `--cli-path` if installed in `PATH` or the OS default bin path).
4. Execute the live main flow in sequence:
   1. Call `douyin_status` — verify probed `cli_version`, `credential_storage` (`"os_native_encrypted_store"` unless `--profile` is set), and `federation.connected`.
   2. Call `douyin_auth_login` — scan the returned MCP `ImageContent` QR PNG or open the ephemeral `http://127.0.0.1:<port>/login/<nonce>` URL, then confirm `douyin_auth_complete` finishes and shuts down the temporary server.
   3. Call `douyin_video_list` (with ISO-8601 or Unix second `min_time` / `max_time`, `count` in `1-30`, and `cursor` forwarded as `--max-time`) and `douyin_user_favorites` (confirming `filtered_reasons` and `filtered_count`).
   4. Call `douyin_video_breakdown` (`input`) or `douyin_video_text` (`item_id`) with a Douyin share copy or `item_id` to extract clean `spoken_text`, `frame_urls`, and `effective_char_count` (or confirm `transcript_status: "restricted"` on another creator's video in `1.0.12`).
   5. Call `douyin_snapshot_capture`, capture again later, and call `douyin_snapshot_diff` to inspect engagement deltas.
   6. Call `pro_list_skills` -> `pro_load_skill` -> `pro_analyze_breakdown` (`transcript_text`) / `pro_get_custom_plan` (`niche`, `goal`) using only sanitized metrics and clean spoken text.
