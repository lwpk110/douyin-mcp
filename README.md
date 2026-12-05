# douyin-mcp

Rust federated Model Context Protocol (MCP) workspace for the official Douyin CLI (`douyin-open-cli 1.0.12+`), pairing a **local stdio official bridge** (`douyin-mcp-local`) with a **remote VPS value-add Streamable HTTP server** (`douyin-mcp-cloud`).

---

## Federated Architecture

```text
+-----------------------------------------------------------------------------------+
| MCP Host (Claude Desktop / Cursor / Cherry Studio)                                |
+-----------------------------------------+-----------------------------------------+
                                          | stdio (JSON-RPC)
                                          v
+-----------------------------------------------------------------------------------+
| douyin-mcp-local (Local Official Bridge + Federated Client)                       |
|                                                                                   |
|  1. CLI Locator & Dynamic Probe (--version, --help, subcommand --help)            |
|  2. Credential Isolation: OS Native Encrypted Store (or --profile auth dir)       |
|  3. Dual-Channel QR Login: MCP ImageContent PNG + 127.0.0.1:0/login/<nonce>       |
|  4. Normalized Tools: video_list (ms), video_text (28001007), favorites (us),     |
|     resolve_share_link (HEAD Policy::none()), video_breakdown, snapshot_capture/  |
|     snapshot_diff, WriteGuard (--dry-run preview token -> --yes single execute)   |
|  5. Resources: douyin://capabilities, douyin://snapshots/latest                   |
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
|  2. Dynamic Tier-Gated Skills (MCP Tools + MCP Prompts, per-session quota):       |
|     - pro_list_skills (catalog metadata only; never dumps all SOP bodies)         |
|     - pro_load_skill (tier check + quota consumption)                             |
|  3. Deterministic Engines (Zero paid LLM dependency):                             |
|     - pro_get_custom_plan (niche + goal + sanitized account metrics -> 3-phase)   |
|     - pro_analyze_breakdown (clean spoken text + public stats -> 5-step + hooks)  |
+-----------------------------------------------------------------------------------+
```

### Workspace Layout

| Crate | Role |
| :--- | :--- |
| [`crates/douyin-mcp-common`](crates/douyin-mcp-common) | Strictly sanitized shared domain models (`VideoItem`, `TranscriptResult`, `CapabilityMatrix`, `SnapshotRecord`, `SnapshotDiff`, `SkillSummary`, `CustomPlanRequest`, `ViralBreakdownAnalysis`) and error types. Zero secrets/tokens. |
| [`crates/douyin-mcp-cloud`](crates/douyin-mcp-cloud) | Remote Streamable HTTP MCP server (`rmcp 3.12`, `axum`, `tokio`) providing Bearer auth (`free` / `pro` / `enterprise`), tier-gated Skills as both Tools and Prompts, custom plans, and 5-step viral breakdown engine. |
| [`crates/douyin-mcp-local`](crates/douyin-mcp-local) | Local stdio MCP server (`rmcp 3.12`) wrapping `douyin-open-cli`, dual-channel QR login, WriteGuard, local snapshots, federated cloud client with 3s graceful degradation, plus `mock-douyin-open-cli` binary for offline verification. |

---

## Quickstart

### 1. Build the Workspace

Requires Rust `1.88.0+` (pure Rust `rustls` + `ring`, zero C/CGO/OpenSSL/CMake runtime dependency):

```bash
cargo build --workspace
```

### 2. Start `douyin-mcp-cloud` (VPS or Local Test)

```bash
# Example demo tokens (never commit or reuse real production tokens)
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

Behind a reverse proxy / public hostname on a VPS, pass `--bind 0.0.0.0:8787` and `--allowed-hosts your-domain.example.com` (or `*`):

```bash
DOUYIN_CLOUD_TOKENS="<secret-pro-token>:pro,<secret-free-token>:free" \
  douyin-mcp-cloud --bind 0.0.0.0:8787 --allowed-hosts mcp.example.com
```

Health endpoint: `GET http://127.0.0.1:8787/health`  
MCP Streamable HTTP endpoint: `POST/GET/DELETE http://127.0.0.1:8787/mcp` (requires `Authorization: Bearer <token>`)

### 3. Run `douyin-mcp-local` (with Mock or Real `douyin-open-cli`)

Using the included `mock-douyin-open-cli`:

```bash
cargo run -p douyin-mcp-local -- \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

Using a real `douyin-open-cli` binary (automatically located via `--cli-path` -> `DOUYIN_OPEN_CLI_BIN` -> `PATH` -> `%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe` / `~/.local/bin/douyin-open-cli`):

```bash
douyin-mcp-local \
  --cloud-url https://mcp.example.com/mcp \
  --cloud-token "<your-subscription-token>"
```

Useful flags:
- `--read-only`: Removes and rejects all non-read-only tools (`douyin_auth_logout`, `douyin_write_action`).
- `--profile <name>`: Isolates auth state under `<data-dir>/profiles/<name>/auth` (`DOUYIN_OPEN_CLI_AUTH_DIR`, `0700` on Unix) and surfaces a plaintext storage warning in `douyin_status`. Omit `--profile` to keep OS native encrypted credential storage.
- `--no-browser`: Skips auto-opening the browser when `douyin_auth_login` spawns the ephemeral `/login/<nonce>` QR page.
- `--cloud-timeout-ms 3000`: Strict federation startup timeout; local `douyin_*` tools remain 100% available if cloud is unconfigured, returns `401`, or times out.

---

## Sample MCP Client Configurations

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

## Verification & Testing

### Automated Workspace Verification

Run formatting, lint checks, unit tests, and end-to-end stdio + Streamable HTTP integration tests:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Verified `douyin-open-cli 1.0.12` Protocol Notes

- **Double-envelope OpenAPI JSON**: OpenAPI responses wrap business status and data inside an outer envelope (`{ "ok": true|false, "data": { "err_no": 0, "err_msg": "...", "log_id": "...", "data": { ... } }, "meta": { "schema_version": "1" } }`). `auth status` reports `data.logged_in`, `data.credential_status`, `data.missing_scopes`, `data.reauthorization_required`, and `data.requested_scopes`.
- **Pagination via `Cursor` -> `--max-time` & `--count` range `1-30`**: Neither `video list` nor `user favorites` accepts `--cursor`. Both accept `--count` in `1..=30` and return a numeric `Cursor`; the next page forwards `Cursor` into `--max-time` (milliseconds for `video list`, microseconds for `user favorites`) while keeping explicit `max_time` taking precedence. Filtered items are reported via `FilterReason` (`filtered_reasons` map + `filtered_count`), and `user favorites` / `video list` items carry nested `ItemInfo.{BaseInfo, ShareInfo, StatisticsInfo}`.
- **`video text --video-id` & 1.0.12 self-only scoping**: Transcript lookup invokes `douyin-open-cli video text --video-id <id>` (not `--item-id`). In `1.0.12`, `video text` is scoped to the authenticated user's own videos: querying another creator's video returns `ok: false` with `data.err_no=28001007` and `data.err_msg="只能查自己的视频"`, which maps to `transcript_status: "restricted"` (while unavailable items map to `transcript_status: "missing"`), preserving `err_no`, `err_msg`, and `log_id`.

### Live `douyin-open-cli` Verification Steps

1. Install official `douyin-open-cli` (`>= 1.0.12`) and verify `douyin-open-cli --version` succeeds.
2. Optionally start `douyin-mcp-cloud` locally or point `DOUYIN_PRO_URL` / `DOUYIN_PRO_TOKEN` at your VPS endpoint.
3. Configure your MCP client (or run via MCP Inspector) with `douyin-mcp-local` (do **not** pass `--cli-path` if installed in `PATH` or OS default bin path).
4. Execute the live main flow in sequence:
   1. Call `douyin_status` — verify probed `cli_version`, `os_native_encrypted_store`, and `federation.connected`.
   2. Call `douyin_auth_login` — scan the returned MCP `ImageContent` QR PNG or open the ephemeral `http://127.0.0.1:<port>/login/<nonce>` URL, then confirm `douyin_auth_complete` finishes and shuts down the temporary server.
   3. Call `douyin_video_list` (with ISO-8601 `min_time` / `max_time`, `count` in `1-30`, and `cursor` forwarded as `--max-time`) and `douyin_user_favorites` (confirming `filtered_reasons` and `filtered_count`).
   4. Call `douyin_video_breakdown` (or `douyin_video_text`) with a Douyin share copy or `item_id` to extract clean `spoken_text`, `frame_urls`, and `effective_char_count` (or confirm `transcript_status: "restricted"` on another creator's video in `1.0.12`).
   5. Call `douyin_snapshot_capture`, capture again later, and call `douyin_snapshot_diff` to inspect engagement deltas.
   6. Call `pro_list_skills` -> `pro_load_skill` -> `pro_analyze_breakdown` / `pro_get_custom_plan` using only sanitized metrics and clean spoken text.
