# Local Testing Guide

English | [简体中文](LOCAL_TESTING.zh-CN.md)

This guide covers all three ways to run and verify `douyin-mcp` locally on **Windows (PowerShell)** and **macOS / Linux (Bash)**:

1. **Mode 1 — Offline testing** with `mock-douyin-open-cli` + local `douyin-mcp-cloud`
2. **Mode 2 — Local-only testing** with real `douyin-open-cli >= 1.0.12` (no cloud URL or token required)
3. **Mode 3 — Full federated testing** (real `douyin-open-cli >= 1.0.12` + `douyin-mcp-cloud`) and connecting via MCP clients / MCP Inspector

> **Security note**: All tokens shown below (such as `demo-pro-key` and `demo-free-key`) are strictly non-production demo placeholders. Never commit real Bearer tokens or Douyin credentials.

---

## Quickstart

### Prerequisites

- **Rust `1.88.0+`** (pure Rust `rustls` + `ring`, zero C/CGO/OpenSSL/CMake runtime dependency)
- **Optional — `douyin-open-cli >= 1.0.12`**: only required for live testing (Mode 2 & Mode 3); not needed for offline Mock testing (Mode 1)
- **Optional — Node.js (`npx`)**: required to launch MCP Inspector

### Clone & Build

**Windows (PowerShell):**
```powershell
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

**macOS / Linux (Bash):**
```bash
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

This compiles all three workspace binaries into `target/debug/`: `douyin-mcp-cloud`, `douyin-mcp-local`, and `mock-douyin-open-cli`.

### Minimal 2-Step Run

> Remember that `douyin-mcp-local` communicates over **stdio MCP JSON-RPC** (`stdin`/`stdout`), while logs go to `stderr`. Launch it via MCP Inspector or an MCP client rather than typing directly in a terminal.

#### Option A: Offline Mock + Local Cloud (2 Steps)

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

2. **Terminal 2 — Start `douyin-mcp-local` against `mock-douyin-open-cli`:**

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

#### Option B: Live `douyin-open-cli` Local-Only (2 Steps, No Cloud)

1. Verify `douyin-open-cli >= 1.0.12`:

```bash
douyin-open-cli --version
```

2. Start `douyin-mcp-local` in read-only local-only mode:

**Windows (PowerShell):**
```powershell
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash):**
```bash
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only
```

---

## Local Development Startup

Use the **two-terminal `cargo run` workflow** below when editing code and iterating locally.

> **Why `RUST_LOG=debug` is safe with stdio MCP**: Both `douyin-mcp-cloud` and `douyin-mcp-local` initialize `tracing_subscriber` with `.with_writer(std::io::stderr)`. Diagnostic logs always go to `stderr`, keeping `stdout` clean for MCP JSON-RPC frames.

### Terminal 1: `douyin-mcp-cloud` with Debug Logs + `/health` Check

**Windows (PowerShell):**
```powershell
$env:RUST_LOG = "debug"
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

**macOS / Linux (Bash):**
```bash
RUST_LOG=debug \
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

Verify `GET /health` in another shell:

**Windows (PowerShell):**
```powershell
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
# Expected: @{ status = "ok"; service = "douyin-mcp-cloud" }
```

**macOS / Linux (Bash):**
```bash
curl -fsS http://127.0.0.1:8787/health
# Expected: {"service":"douyin-mcp-cloud","status":"ok"}
```

### Terminal 2: `douyin-mcp-local` via `cargo run`

- **Mock CLI dev mode** (ensure `mock-douyin-open-cli` is built first):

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

- **Live `douyin-open-cli` dev mode** (federated with Terminal 1 cloud):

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

- **Local-only dev mode (without cloud)**:

**Windows (PowerShell):**
```powershell
$env:RUST_LOG = "debug"
cargo run -p douyin-mcp-local -- --read-only
```

**macOS / Linux (Bash):**
```bash
RUST_LOG=debug cargo run -p douyin-mcp-local -- --read-only
```

### Dev Verification Loop

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p douyin-mcp-local --test e2e_federation
```

---

## Mode 1: Offline Testing (`mock-douyin-open-cli` + Local `douyin-mcp-cloud`)

Use Mode 1 to test the full federated protocol, QR login flow, pagination, `28001007` transcript mapping, snapshots, WriteGuard, and cloud tier/quota enforcement with zero Douyin network calls.

### 1. Start `douyin-mcp-cloud` locally

**Windows (PowerShell):**
```powershell
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

**macOS / Linux (Bash):**
```bash
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

### 2. Verify `/health` in a second terminal

**Windows (PowerShell):**
```powershell
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
# Expected: @{ status = "ok"; service = "douyin-mcp-cloud" }
```

**macOS / Linux (Bash):**
```bash
curl -fsS http://127.0.0.1:8787/health
# Expected: {"service":"douyin-mcp-cloud","status":"ok"}
```

### 3. Run `douyin-mcp-local` against `mock-douyin-open-cli`

Pass `--cli-path`, `--profile` (for isolated mock state), and `--no-browser` (optional, skips launching a browser window on `douyin_auth_login`).

Optional `mock-douyin-open-cli` test helper env vars:
- `MOCK_CLI_AUTO_COMPLETE_AFTER=1` — marks `douyin_auth_complete` as `"success"` on the first poll
- `MOCK_CLI_AUTO_STEP_SNAPSHOT=1` — increments video metrics on each `video list` call so `douyin_snapshot_diff` shows deltas and a new video
- `MOCK_CLI_ENABLE_WRITE=1` — exposes `publish create` so `douyin_write_action` is registered in capabilities

**Windows (PowerShell):**
```powershell
$env:MOCK_CLI_AUTO_COMPLETE_AFTER = "1"
$env:MOCK_CLI_AUTO_STEP_SNAPSHOT = "1"
$env:MOCK_CLI_ENABLE_WRITE = "1"
.\target\debug\douyin-mcp-local.exe `
  --cli-path .\target\debug\mock-douyin-open-cli.exe `
  --profile offline-demo `
  --no-browser `
  --cloud-url http://127.0.0.1:8787/mcp `
  --cloud-token demo-pro-key
```

**macOS / Linux (Bash):**
```bash
MOCK_CLI_AUTO_COMPLETE_AFTER=1 \
MOCK_CLI_AUTO_STEP_SNAPSHOT=1 \
MOCK_CLI_ENABLE_WRITE=1 \
./target/debug/douyin-mcp-local \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --profile offline-demo \
  --no-browser \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

> Note: `douyin-mcp-local` speaks MCP JSON-RPC over `stdin`/`stdout` (with logs on `stderr`). Launch it from an MCP client or MCP Inspector (see below) rather than typing interactively in a raw terminal.

#### Offline `mock-douyin-open-cli` Test IDs

When calling `douyin_video_text` or `douyin_video_breakdown` against `mock-douyin-open-cli`:
- `7400000000000001001` -> returns `transcript_status: "available"` with clean `spoken_text` + extracted `frame_urls`
- `7400000000000008888` -> simulates `err_no: 28001007` (`只能查自己的视频`) -> `transcript_status: "restricted"`
- `7400000000000009999` -> simulates `err_no: 28001007` (`item_id not available`) -> `transcript_status: "missing"`

---

## Mode 2: Local-Only Testing (Real `douyin-open-cli >= 1.0.12`, No Cloud)

Use Mode 2 when you only want the 12 local `douyin_*` tools and 2 local resources with no `douyin-mcp-cloud` server (`DOUYIN_PRO_URL` / `DOUYIN_PRO_TOKEN` omitted). Federation gracefully degrades (`federation.connected = false`) while all local tools stay available.

### 1. Confirm `douyin-open-cli` is installed

**Windows (PowerShell):**
```powershell
douyin-open-cli --version
# Expected: douyin-open-cli 1.0.12 (or newer)
```

**macOS / Linux (Bash):**
```bash
douyin-open-cli --version
# Expected: douyin-open-cli 1.0.12 (or newer)
```

`douyin-mcp-local` locates `douyin-open-cli` in this order:
1. `--cli-path`
2. `DOUYIN_OPEN_CLI_BIN`
3. `PATH`
4. OS default location: `%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe` (Windows) or `~/.local/bin/douyin-open-cli` (macOS/Linux)

### 2. Run local-only (OS native encrypted store vs `--profile`, and `--read-only`)

- **Default (recommended)**: Omit `--profile`. `douyin-open-cli` uses the **OS native encrypted credential store** (`credential_storage: "os_native_encrypted_store"` in `douyin_status`).
- **Isolated `--profile <name>`**: Sets `DOUYIN_OPEN_CLI_AUTH_DIR=<data-dir>/profiles/<name>/auth` (`0700` on Unix) so multiple accounts do not collide. `douyin_status` reports `credential_storage: "profile_auth_dir"` and surfaces a `profile_warning` noting that credentials in an auth dir may be stored in plaintext on disk instead of the OS native encrypted store.
- **Read-only guard (`--read-only`)**: Removes and rejects `douyin_auth_logout` and `douyin_write_action`.

**Windows (PowerShell — default OS encrypted store + read-only):**
```powershell
.\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash — default OS encrypted store + read-only):**
```bash
./target/debug/douyin-mcp-local --read-only
```

### 3. Expected `douyin-open-cli 1.0.12` Behavior

- `douyin_video_text` / `douyin_video_breakdown` runs `douyin-open-cli video text --video-id <id>`.
- In `douyin-open-cli 1.0.12`, `video text` is scoped to the authenticated account's own videos: querying another creator's video returns `ok: false` with `err_no = 28001007` and `err_msg = "只能查自己的视频"`, which `douyin-mcp-local` maps cleanly to `transcript_status: "restricted"` while preserving `err_no`, `err_msg`, and `log_id`.

---

## Mode 3: Full Federated Testing (Real `douyin-open-cli >= 1.0.12` + `douyin-mcp-cloud`)

1. Start `douyin-mcp-cloud` (see Mode 1, step 1) and verify `/health` returns `{"service":"douyin-mcp-cloud","status":"ok"}`.
2. Connect an MCP client or MCP Inspector to `douyin-mcp-local` without `--cli-path` (unless your `douyin-open-cli` binary is outside `PATH` / OS default path), providing `DOUYIN_PRO_URL` and `DOUYIN_PRO_TOKEN`.

### Inspect with MCP Inspector

Requires Node.js (`npx`).

**Windows (PowerShell):**
```powershell
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --no-browser
```

**macOS / Linux (Bash):**
```bash
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --no-browser
```

*(For an offline Inspector run, append `--cli-path ./target/debug/mock-douyin-open-cli` and `--profile inspector-demo`.)*

### End-to-End Verification Checklist

1. **`douyin_status`** — check `cli_version`, `credential_storage` (`"os_native_encrypted_store"` or `"profile_auth_dir"`), `capabilities`, and `federation.connected: true` (with `remote_tool_count: 4`, `remote_prompt_count: 4`).
2. **Read resources** — read `douyin://capabilities` and `douyin://snapshots/latest`.
3. **`douyin_auth_login` -> `douyin_auth_complete`** — scan the MCP `ImageContent` QR PNG or open the ephemeral `http://127.0.0.1:<port>/login/<nonce>` URL, then call `douyin_auth_complete` to confirm login and stop the ephemeral QR HTTP server.
4. **`douyin_video_list` & `douyin_user_favorites`** — pass `count` (`1-30`), optional ISO-8601/Unix `min_time`/`max_time`, and follow `cursor` on the next page (`filtered_count` / `filtered_reasons` are reported when items are filtered).
5. **`douyin_video_breakdown` & `douyin_video_text`** — test with a share link/copy or `item_id`; inspect `spoken_text`, `frame_urls`, `effective_char_count`, or `transcript_status: "restricted"` (`28001007`) on third-party videos in `1.0.12`.
6. **`douyin_snapshot_capture` -> `douyin_snapshot_diff`** — capture two snapshots (with `MOCK_CLI_AUTO_STEP_SNAPSHOT=1` in Mode 1, or over time in Mode 3) and inspect `deltas`, `new_video_count`, and `surging_video_count`.
7. **Cloud tools & prompts** — call `pro_list_skills` -> `pro_load_skill` (or MCP `prompts/get`) -> `pro_analyze_breakdown` (with sanitized `transcript_text`) -> `pro_get_custom_plan` (with `niche`, `goal`, and optional `account_summary`).
8. **Optional WriteGuard (`douyin_write_action`)** — omit `--read-only`, verify `publish create` is present in `capabilities.discovered_commands`, call `mode: "preview"` to obtain `confirm_token`, then call `mode: "execute"` with the identical `command`, `payload`, and `confirm_token`.
