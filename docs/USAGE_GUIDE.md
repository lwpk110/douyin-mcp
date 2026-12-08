# douyin-mcp Usage Guide & Playbook

English | [简体中文](USAGE_GUIDE.zh-CN.md)

This guide is a practical manual for creators, operators, and MCP users getting started with `douyin-mcp`. It covers **Quickstart**, **Client Integration** (Claude Desktop, Cursor, Cherry Studio, MCP Inspector), **6 End-to-End Douyin Scenarios**, and **Best Practices & Privacy Boundaries**.

> **Security note**: All tokens shown in examples (such as `demo-pro-key` and `demo-free-key`) are non-production placeholders. Never commit or paste real Bearer tokens or personal credentials.

---

## Table of Contents

1. [Quickstart](#quickstart)
2. [Client Integration Guide](#client-integration-guide)
3. [6 Real-World Douyin Scenario Playbooks](#6-real-world-douyin-scenario-playbooks)
4. [Self-Hosted Browser Video Publishing](#self-hosted-browser-video-publishing)
5. [Best Practices & Privacy Boundary](#best-practices--privacy-boundary)

---

## Quickstart

### 1. Prerequisites

- **`douyin-open-cli >= 1.0.12`** (required for live Douyin account calls; optional if you only run offline Mock mode)
  - Verify installation: `douyin-open-cli --version`
  - Auto-discovery order: `--cli-path` -> `DOUYIN_OPEN_CLI_BIN` -> `PATH` -> OS default path (`%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe` on Windows, `~/.local/bin/douyin-open-cli` on macOS/Linux).
- **Rust `1.88.0+`** (optional, only needed when building from source; pure Rust `rustls` + `ring` with zero C/CGO/OpenSSL/CMake runtime dependencies)
- **Node.js (`npx`)** (optional, only needed for interactive debugging via MCP Inspector)

To build all binaries from source (outputs into `target/debug/`):

```bash
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

This compiles `douyin-mcp-local`, `douyin-mcp-cloud`, and `mock-douyin-open-cli`.

### 2. Minimal 2-Step Run

> **Important**: `douyin-mcp-local` speaks **stdio MCP JSON-RPC** over `stdin`/`stdout`, while diagnostic logs go to `stderr`. Launch it from an MCP host or MCP Inspector rather than typing raw commands into a terminal.

#### Option A: Local-Only with Real `douyin-open-cli` (No Cloud Required)

Ideal when you only need local account inspection, snapshot tracking, and transcript extraction. When `--cloud-url` / `--cloud-token` are omitted, federation gracefully degrades (`federation.connected: false`) while all 12 local tools and 2 local resources remain 100% functional.

1. Confirm the official CLI is installed:
   ```bash
   douyin-open-cli --version
   ```
2. Connect via your MCP host or test interactively with MCP Inspector in read-only mode:
   - **Windows (PowerShell)**:
     ```powershell
     npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only --no-browser
     ```
   - **macOS / Linux (Bash)**:
     ```bash
     npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only --no-browser
     ```

#### Option B: Federated Local + Cloud Mode (Real `douyin-open-cli` + `douyin-mcp-cloud`)

Ideal when you also want cloud-hosted `pro_*` analysis tools, 14-day growth plans, and the 4 SOP MCP Prompts.

1. **Terminal 1 — Start `douyin-mcp-cloud` (or use your remote HTTPS `/mcp` endpoint):**
   - **Windows (PowerShell)**:
     ```powershell
     $env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
     cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
   - **macOS / Linux (Bash)**:
     ```bash
     DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
       cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
2. **Terminal 2 — Start `douyin-mcp-local` with `DOUYIN_PRO_URL` and `DOUYIN_PRO_TOKEN`:**
   - **Windows (PowerShell)**:
     ```powershell
     $env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
     $env:DOUYIN_PRO_TOKEN = "demo-pro-key"
     npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only --no-browser
     ```
   - **macOS / Linux (Bash)**:
     ```bash
     DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
     DOUYIN_PRO_TOKEN="demo-pro-key" \
     npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only --no-browser
     ```

#### Option C: Offline Mock Mode (No `douyin-open-cli` or Live Account Required)

Ideal for trying the full toolset, validating client setups, or offline testing.

1. **Terminal 1 — Start local `douyin-mcp-cloud`:**
   - **Windows (PowerShell)**:
     ```powershell
     $env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise"
     cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
   - **macOS / Linux (Bash)**:
     ```bash
     DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise" \
       cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
2. **Terminal 2 — Start `douyin-mcp-local` against `mock-douyin-open-cli`:**
   - **Windows (PowerShell)**:
     ```powershell
     $env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
     $env:DOUYIN_PRO_TOKEN = "demo-pro-key"
     $env:MOCK_CLI_AUTO_COMPLETE_AFTER = "1"
     $env:MOCK_CLI_AUTO_STEP_SNAPSHOT = "1"
     npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe `
       --cli-path .\target\debug\mock-douyin-open-cli.exe `
       --profile offline-demo `
       --no-browser
     ```
   - **macOS / Linux (Bash)**:
     ```bash
     DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
     DOUYIN_PRO_TOKEN="demo-pro-key" \
     MOCK_CLI_AUTO_COMPLETE_AFTER=1 \
     MOCK_CLI_AUTO_STEP_SNAPSHOT=1 \
     npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local \
       --cli-path ./target/debug/mock-douyin-open-cli \
       --profile offline-demo \
       --no-browser
     ```

> For advanced dev loops and `mock-douyin-open-cli` helper flags, see [`docs/LOCAL_TESTING.md`](LOCAL_TESTING.md).

---

## Client Integration Guide

### Recommended Flags & Environment Variables

| Flag / Env Var | Recommendation | Purpose |
| :--- | :--- | :--- |
| `--read-only` | **Recommended for daily analytics** | Hides and rejects write tools (`douyin_auth_logout`, `douyin_write_action`, `douyin_publish_video`, `douyin_publish_resume`, `douyin_publish_cancel`), preventing accidental logout or publish calls. `douyin_publish_status` remains available. Omit only when publishing or logging out. |
| `--no-browser` | **Recommended** | Prevents `douyin_auth_login` from auto-launching your OS browser; instead scan the returned MCP `ImageContent` QR code or open the ephemeral `http://127.0.0.1:<port>/login/<nonce>` URL manually. |
| Omit `--profile` (`DOUYIN_PROFILE`) | **Recommended for single-account use** | Keeps the **OS native encrypted credential store** (`os_native_encrypted_store`). Pass `--profile <name>` only when isolating multiple accounts or running offline mock demos (switches to `profile_auth_dir` with a plaintext warning). |
| `DOUYIN_OPEN_CLI_BIN` (or `--cli-path`) | Set if CLI is outside default path | Explicit path to `douyin-open-cli`. Desktop GUI apps often do not inherit your interactive shell `PATH`, so setting an absolute path is safest. |
| `DOUYIN_PRO_URL` (or `--cloud-url`) | Set for federated cloud tools | Streamable HTTP `/mcp` URL of `douyin-mcp-cloud` (e.g. `http://127.0.0.1:8787/mcp` or `https://mcp.example.com/mcp`). Omit for local-only mode. |
| `DOUYIN_PRO_TOKEN` (or `--cloud-token`) | Paired with `DOUYIN_PRO_URL` | Bearer subscription token for `douyin-mcp-cloud` (e.g. `demo-pro-key` for local testing). |

> **Windows JSON Path Escaping**: Inside JSON configs, escape every backslash as `\\`, e.g. `"C:\\Users\\<you>\\douyin-mcp\\target\\debug\\douyin-mcp-local.exe"`. Unescaped single backslashes (`C:\Users\...`) will cause JSON parse errors.

---

### 1. Claude Desktop

Config file location:
- **Windows**: `%APPDATA%\Claude\claude_desktop_config.json`
- **macOS**: `~/Library/Application Support/Claude/claude_desktop_config.json`

**Steps:**
1. Open or create `claude_desktop_config.json`.
2. Add the `douyin-mcp` entry (Windows federated + safe read-only example below; on macOS/Linux use POSIX paths without `.exe`):

```json
{
  "mcpServers": {
    "douyin-mcp": {
      "command": "C:\\path\\to\\douyin-mcp-local.exe",
      "args": ["--read-only", "--no-browser"],
      "env": {
        "DOUYIN_OPEN_CLI_BIN": "C:\\Users\\<you>\\AppData\\Local\\douyin-open-cli\\bin\\douyin-open-cli.exe",
        "DOUYIN_PRO_URL": "http://127.0.0.1:8787/mcp",
        "DOUYIN_PRO_TOKEN": "demo-pro-key"
      }
    }
  }
}
```

*(For local-only mode, remove `DOUYIN_PRO_URL` and `DOUYIN_PRO_TOKEN` from `env`.)*

3. **Fully quit and restart Claude Desktop**.
4. **Verify**: Check the tool indicator in the chat box or ask Claude to *"call `douyin_status` and summarize the environment"*. Confirm `cli_version` is detected and `credential_storage` is `"os_native_encrypted_store"`.

---

### 2. Cursor

Config file location:
- **Project-level**: `.cursor/mcp.json` in your repository root
- **Global**: `~/.cursor/mcp.json` (`%USERPROFILE%\.cursor\mcp.json` on Windows)

**Steps:**
1. Create or edit `.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "douyin-mcp": {
      "command": "C:\\path\\to\\douyin-mcp-local.exe",
      "args": ["--read-only", "--no-browser"],
      "env": {
        "DOUYIN_OPEN_CLI_BIN": "C:\\Users\\<you>\\AppData\\Local\\douyin-open-cli\\bin\\douyin-open-cli.exe",
        "DOUYIN_PRO_URL": "http://127.0.0.1:8787/mcp",
        "DOUYIN_PRO_TOKEN": "demo-pro-key"
      }
    }
  }
}
```

2. Open **Cursor Settings -> Tools & MCP** and confirm `douyin-mcp` shows a green status indicator (click Reload if needed).
3. **Verify**: In Agent chat, ask: *"Read the `douyin://capabilities` resource and run `douyin_status`"* and check `capabilities` and `federation.connected`.

---

### 3. Cherry Studio

Cherry Studio accepts standard MCP JSON with `"type": "stdio"`.

**Steps:**
1. Open **Cherry Studio -> Settings -> MCP Servers -> Add Server -> Edit JSON**.
2. Paste the configuration below (macOS / Linux example shown; on Windows use `\\` and `.exe` paths):

```json
{
  "mcpServers": {
    "douyin-mcp": {
      "type": "stdio",
      "command": "/absolute/path/to/douyin-mcp-local",
      "args": ["--read-only", "--no-browser"],
      "env": {
        "DOUYIN_OPEN_CLI_BIN": "/Users/<you>/.local/bin/douyin-open-cli",
        "DOUYIN_PRO_URL": "http://127.0.0.1:8787/mcp",
        "DOUYIN_PRO_TOKEN": "demo-pro-key"
      }
    }
  }
}
```

3. Save and toggle the server ON.
4. **Verify**: Inspect the registered tools list in Cherry Studio and enable `douyin-mcp` in a conversation to call `douyin_status`. When logging in, Cherry Studio can display the `ImageContent` QR PNG returned by `douyin_auth_login` or you can open the returned `qr_url` locally.

---

### 4. MCP Inspector (Best for Debugging & Verification)

Use MCP Inspector whenever you want to inspect raw JSON schemas, tool responses, resources, and prompts:

**Windows (PowerShell):**
```powershell
$env:DOUYIN_OPEN_CLI_BIN = "C:\Users\<you>\AppData\Local\douyin-open-cli\bin\douyin-open-cli.exe"
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only --no-browser
```

**macOS / Linux (Bash):**
```bash
DOUYIN_OPEN_CLI_BIN="$HOME/.local/bin/douyin-open-cli" \
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only --no-browser
```

**Verification Checklist:**
1. Click **Connect**. The **Tools** tab should list 11 local tools under `--read-only` (or 16 without it), plus 4 `pro_*` tools when cloud federation is connected.
2. The **Resources** tab should expose `douyin://capabilities` and `douyin://snapshots/latest`.
3. The **Prompts** tab (when federated) should list `viral_breakdown_sop`, `account_review_sop`, `favorites_curation_sop`, and `enterprise_matrix_sop`.
4. Run `douyin_status` (no arguments) and verify `federation.connected`, `credential_storage`, and `capabilities`.

---

## 6 Real-World Douyin Scenario Playbooks

Each scenario below includes a copy-pasteable **natural-language prompt**, the exact **MCP tool chain**, and **expected outputs**.

---

### Scenario 1: First-Time Setup & Dual-Channel QR Login

**When to use**: Initial setup, verifying environment health, or re-authenticating after token expiry.

**Natural-Language Prompt Example:**
> "Check my Douyin MCP environment, credential storage mode, and cloud federation status first. If I'm not logged in yet, start QR login and verify completion once I finish scanning."

**Tool Chain:**
1. `douyin_status` (and/or read resource `douyin://capabilities`)
2. `douyin_auth_login`
3. After scanning with the Douyin app, call `douyin_auth_complete`
4. *(Optional, when `--read-only` is omitted)* `douyin_auth_logout` to end the local session

**Expected Outputs & Behavior:**
- `douyin_status` returns:
  - `cli_version` (e.g. `"1.0.12"`), `cli_source` (`"PATH"`, `"env:DOUYIN_OPEN_CLI_BIN"`, `"os-default"`, or `"flag:--cli-path"`)
  - `credential_storage`: `"os_native_encrypted_store"` when `--profile` is omitted, or `"profile_auth_dir"` (with `profile_warning`) when `--profile` is set
  - `read_only`, `capabilities`, `auth` (`authenticated`, `status`, `credential_status`, `missing_scopes`, `reauthorization_required`), and `federation` (`enabled`, `connected`, `remote_tool_count`, `remote_prompt_count`)
- `douyin_auth_login` starts **dual-channel QR login**:
  - Returns an MCP `ImageContent` block (`image/png`) directly renderable by capable hosts
  - Also returns JSON metadata containing `qr_url` (ephemeral `http://127.0.0.1:<port>/login/<nonce>`), `qr_image_path`, `expires_at`, and `official_guide_url`
- `douyin_auth_complete` polls pending status once under the shared `poll_lock` mutex and automatically shuts down the ephemeral QR HTTP server once `authenticated: true`.

---

### Scenario 2: Reviewing Your Own Videos & 5-Step Viral Breakdown

**When to use**: Auditing recent posts, stripping embedded frame URLs to isolate clean spoken script, and running a 5-step viral analysis with reusable opening hooks.

**Natural-Language Prompt Example:**
> "Fetch my latest 10 Douyin videos, pick the top-performing one by likes and saves, extract its clean spoken transcript, load the viral breakdown SOP, and run a 5-step breakdown with 3 reusable opening hooks."

**Tool Chain:**
1. `douyin_video_list` (`count: 10`, optional `min_time`, `max_time`, `cursor`)
2. `douyin_video_breakdown` (`input: "<aweme_id or share link>"`)
3. `pro_load_skill` (`skill_id: "viral_breakdown_sop"`, or MCP Prompt `viral_breakdown_sop`)
4. `pro_analyze_breakdown` (`transcript_text: "<spoken_text>"`, optional `title`, `stats`, `niche`)

**Expected Outputs & Behavior:**
- `douyin_video_list` returns `items` (`aweme_id`, `desc`, `create_time`, `share_url`, `stats`), `cursor`, `has_more`, and `filtered_count`.
- `douyin_video_breakdown` resolves `input`, runs `video text --video-id`, and splits spoken lines from frame links:
  - `transcript_status`: `"available"`
  - `spoken_text`: clean spoken transcript with frame/screenshot URLs removed
  - `frame_urls`: extracted frame image URLs
  - `effective_char_count`: character count of clean spoken text
- `pro_analyze_breakdown` receives only sanitized `transcript_text`, optional title/niche, and public counters, returning:
  - `effective_char_count`, `estimated_duration_seconds`, `hook_score`, `engagement_signals`
  - `five_step_breakdown` (5 steps with `step_number`, `stage`, `observation`, `why_it_works`, `replication_tip`)
  - `reusable_opening_hooks` and `cta_templates`

---

### Scenario 3: Snapshot Capture & Engagement Delta Tracking

**When to use**: Tracking how newly published or existing videos grow between checkpoints without storing any secrets.

**Natural-Language Prompt Example:**
> "Capture a snapshot of my current videos, then compare it against the previous snapshot to highlight new videos, surging videos, and exact deltas for likes, comments, shares, and favorites."

**Tool Chain:**
1. `douyin_snapshot_capture` (`count: 20`, optional `cursor`)
2. *(Optional)* Read resource `douyin://snapshots/latest` for latest summary metadata
3. Capture again later via `douyin_snapshot_capture`
4. `douyin_snapshot_diff` (optional `baseline_snapshot_id`, `current_snapshot_id`; defaults to previous vs latest)
5. *(Optional, `pro` tier)* Load `pro_load_skill(skill_id: "account_review_sop")` for growth diagnosis

**Expected Outputs & Behavior:**
- `douyin_snapshot_capture` writes sanitized engagement records under `<data-dir>/snapshots/` and returns `snapshot_id`, `captured_at`, `video_count`, and `videos`.
- `douyin://snapshots/latest` returns `{ "available": true, "latest": { snapshot_id, captured_at, video_count, total_digg, total_comment, total_share, total_collect } }`.
- `douyin_snapshot_diff` returns:
  - Totals: `new_video_count`, `surging_video_count`, `total_digg_delta`, `total_comment_delta`, `total_share_delta`, `total_collect_delta`
  - Per-video `deltas`: `aweme_id`, `desc`, `is_new`, `is_surging`, `digg_delta`, `comment_delta`, `share_delta`, `collect_delta`, and `current_stats`

---

### Scenario 4: Favorites Curation & `1.0.12` Self-Only Boundary

**When to use**: Mining high-engagement inspiration from your public favorites, resolving share copy links, and gracefully handling the `douyin-open-cli 1.0.12` self-only transcript scope.

**Natural-Language Prompt Example:**
> "Fetch my latest 15 public favorites and check how many were filtered out. Resolve this shared reference link to check its transcript; if the CLI restricts third-party transcripts, switch to the favorites curation SOP and turn the top saved topics into a custom plan for my account."

**Tool Chain:**
1. `douyin_user_favorites` (`count: 15`, optional `min_time`, `max_time`, `cursor`)
2. `douyin_resolve_share_link` (`input: "<Douyin share text or v.douyin.com link>"`)
3. `douyin_video_breakdown` (`input`) or `douyin_video_text` (`item_id`)
4. When a third-party video returns `transcript_status: "restricted"` (`err_no = 28001007`), pivot to:
   - MCP Prompt `favorites_curation_sop` (or `pro_load_skill(skill_id: "favorites_curation_sop")`, `pro` tier)
   - `pro_get_custom_plan` (turning high-collect / high-share favorite metadata into tailored original topics)

**Expected Outputs & Behavior:**
- `douyin_user_favorites` converts timestamps to microseconds for the CLI and reports `filtered_count` plus `filtered_reasons`.
- `douyin_resolve_share_link` extracts the URL and resolves redirects using non-redirecting HTTP HEAD (`Policy::none()`), returning `item_id` and `resolution_method`.
- **`douyin-open-cli 1.0.12` self-only `video text` boundary**:
  - Calling `douyin_video_text` or `douyin_video_breakdown` on another creator's video returns `err_no: 28001007` (`"只能查自己的视频"`), which `douyin-mcp-local` maps to `transcript_status: "restricted"` (or `"missing"` if unavailable), preserving `err_no`, `err_msg`, and `log_id`.
  - Instead of retrying transcript calls, follow `favorites_curation_sop`: filter out unavailable items (`filtered_count`), prioritize high-collect and high-share entries by their `desc` and `stats`, and feed sanitized takeaways into `pro_get_custom_plan`.

---

### Scenario 5: Generating a 14-Day Account Growth Plan

**When to use**: Building a concrete, phased publishing roadmap tailored to your niche, goal, and recent sanitized account averages.

**Natural-Language Prompt Example:**
> "My niche is 'AI productivity tools' and my goal for the next 14 days is 'increase completion rate and favorites conversion'. Based on my recent 12 videos (avg 420 likes, 38 comments, 65 shares, 190 favorites; top themes: workflow breakdowns and tool reviews), generate a 14-day custom growth plan."

**Tool Chain:**
1. *(Optional)* Summarize recent metrics locally via `douyin_video_list` / `douyin_snapshot_capture`
2. `pro_get_custom_plan`:
   - `niche`: `"AI productivity tools"`
   - `goal`: `"increase completion rate and favorites conversion"`
   - `horizon_days`: `14` (defaults to `14` if omitted)
   - `account_summary` (optional `SanitizedAccountSummary`): `{ video_count, avg_digg_count, avg_comment_count, avg_share_count, avg_collect_count, top_themes }`

**Expected Outputs & Behavior:**
- Returns `CustomPlanResponse`:
  - `subscriber_tier`, `niche`, `goal`, `horizon_days`
  - `positioning_angle`
  - `baseline_diagnosis`
  - `phases` (each with `phase_name`, `day_range`, `focus`, `cadence`, `deliverables`, `target_kpis`)
  - `hook_formulas` and `next_actions`

---

### Scenario 6: Guarded Write Actions (`preview` -> `confirm_token` -> `execute`)

**When to use**: Only when you intentionally want to trigger a CLI write action (`publish create`).

**Prerequisites:**
1. Start `douyin-mcp-local` **without** `--read-only`.
2. Verify `capabilities.supports_write_commands == true` and `"publish create"` is listed in `capabilities.discovered_commands` (otherwise `douyin_write_action` stays hidden).

**Natural-Language Prompt Example:**
> "Run a dry-run preview first to publish this draft payload (do NOT execute yet) and show me the preview result and confirm token. Only execute once after I reply to confirm."

**Tool Chain (Two-Phase WriteGuard):**
1. **Phase 1 — Preview**:
   - Call `douyin_write_action` with `command: ["publish", "create"]`, `payload: { ... }` (written locally as BOM-free UTF-8 `--data @FILE`), and `mode: "preview"` (runs `--dry-run`).
   - Returns `status: "preview"`, `executed: false`, a single-use `confirm_token` (`wct_*`, valid for 300 seconds / 5 minutes), and `arg_hash` (SHA-256 bound to `(profile, command, payload)`).
2. **Phase 2 — Execute after human approval**:
   - Call `douyin_write_action` with the **identical** `command`, `payload`, `confirm_token`, and `mode: "execute"` (consumes the token and runs `--yes` once).
   - Returns `status`, `executed`, `result`, `log_id`, and `read_back_suggestion` when applicable.

> **Safety Guarantees**:
> - `confirm_token` is single-use and expires in 5 minutes; any mismatch in `profile`, `command`, or `payload` fails with `ArgumentMismatch` and invalidates the token.
> - Only `["publish", "create"]` is allowlisted; whitespace or `-` flag injection in `command` is rejected with `invalid_command`.
> - On timeout or uncertain outcomes (`REQUEST_TIMEOUT`, `WRITE_OUTCOME_UNKNOWN`), WriteGuard **never auto-retries** to prevent duplicate writes.

---

## Self-Hosted Browser Video Publishing

In addition to `douyin-open-cli` analytics, `douyin-mcp-local` includes a **self-hosted Rust CDP browser publish engine** (`crates/douyin-mcp-browser`, see [ADR-0001](adr/0001-self-hosted-browser-publish-bot.md)) that automates video uploads directly through Douyin Creator Center (`creator.douyin.com`) via **MCP tools** (`douyin_publish_video`, `douyin_publish_status`, `douyin_publish_resume`, `douyin_publish_cancel`) or **CLI subcommands** (`douyin-mcp-local publish start|status|resume|cancel`).

### 1. Prerequisites & Headed-Only Chrome Policy

- **Local Google Chrome or Chromium**: Auto-discovered across Linux (`/usr/bin/google-chrome`, `google-chrome-stable`, `chromium`, `chromium-browser`), macOS (`/Applications/Google Chrome.app`), and Windows (`Program Files` / `LocalAppData`), plus `PATH`.
  - Override explicitly with `DOUYIN_CHROME_PATH` (or `DOUYIN_CHROME_BIN` / `CHROME_PATH`).
- **Headed (visible window) mode is mandatory**: Per ADR-0001, `--headless` is strictly rejected. Keep an active desktop session so you can scan the Creator Center QR code on first run and resolve any risk-control CAPTCHA if prompted.
- **Disable `--read-only` when publishing**: `--read-only` hides/rejects `douyin_publish_video`, `douyin_publish_resume`, `douyin_publish_cancel`, and write CLI subcommands (`publish start|resume|cancel`), while keeping `douyin_publish_status` / `publish status` available.

### 2. First-Time QR Login Sniffing & Multi-Account Isolation

- Each `--account-id` (or MCP `account_id`, defaults to `"default"`, `[a-zA-Z0-9_-]{1,64}`) gets an isolated Chrome `user-data-dir` under `<data-dir>/profiles/<account_id>` (`0700` on Unix) and a per-account serial execution lock.
  - Different accounts (`account_a`, `account_b`) can publish concurrently; multiple jobs for the same `account_id` serialize automatically without corrupting the Chrome profile.
- **First run**: When the profile is not yet logged in, the job transitions to `awaiting_auth` and opens Douyin Creator Center in the visible Chrome window. Scan the QR code with the Douyin app—the auth sniffer detects authentication automatically and continues uploading without restarting. Subsequent runs reuse the persistent Chrome profile.

### 3. Optional `--cdp-endpoint` (Attach to an Existing Chrome)

Instead of letting `douyin-mcp-local` launch Chrome, you can start Chrome yourself with remote debugging enabled and pass `--cdp-endpoint` (or MCP `cdp_endpoint`):

```bash
# Example: launch your own Chrome with remote debugging on localhost
google-chrome --remote-debugging-port=9222 --user-data-dir="$HOME/.douyin-chrome-profile"

# Attach via CLI
douyin-mcp-local publish start \
  --account-id creator_main \
  --video /path/to/demo.mp4 \
  --title "Self-Hosted Browser Publish Demo" \
  --caption "Uploaded via local CDP endpoint" \
  --hashtag Rust --hashtag Douyin \
  --visibility public \
  --cdp-endpoint http://127.0.0.1:9222
```

### 4. Idempotency, Crash Recovery & Troubleshooting Diagnostics

- **Idempotency deduplication**: Every submission computes a deterministic `idempotency_key` (or uses caller-supplied `--idempotency-key`) over `account_id + video SHA-256 + normalized title/caption/hashtags/visibility`. Re-submitting an identical active or `published` job returns the existing `job_id` (`deduplicated: true`) instead of double-publishing.
- **Human intervention & safe resume**: If Douyin presents a slider/SMS risk-control check—or if the process restarts while a job is in flight—the job transitions safely to `needs_intervention` with actionable `intervention_guidance`. Resolve the prompt in the visible browser window, then run:
  ```bash
  douyin-mcp-local publish status --job-id <job_id>
  douyin-mcp-local publish resume --job-id <job_id>
  ```
  For jobs paused or interrupted during `publishing` / `verifying`, `resume` checks `/creator-micro/content/manage` first and **never blindly double-clicks Publish**.
- **Sanitized diagnostic bundles**: On `needs_intervention` or `failed`, a sanitized bundle (`screenshot.png`, `accessibility_summary.txt`, `step_trace.json`, `metadata.json`) is saved under `<data-dir>/diagnostics/<run_id>/` (`0700`/`0600` on Unix) with cookies, tokens, URL credentials, phone numbers, and verification codes stripped.

---

## Best Practices & Privacy Boundary

### 1. Respect the `count` `1-30` Limit & Pagination Mapping
- `douyin_video_list`, `douyin_user_favorites`, and `douyin_snapshot_capture` accept `count` in **`1-30`** (matching `douyin-open-cli`).
- The official CLI does not accept `--cursor`; `douyin-mcp-local` automatically forwards the returned `cursor` to `--max-time` (milliseconds for `video list`, microseconds for `user favorites`), while an explicit `max_time` always takes precedence.

### 2. Default to `--read-only` for Daily Operations
- All analytics, QR login, transcript breakdown, snapshot tracking, publish job status queries, and cloud SOP/plan tools work completely with `--read-only` enabled.
- Keeping `--read-only` in your desktop client configs hides `douyin_auth_logout`, `douyin_write_action`, `douyin_publish_video`, `douyin_publish_resume`, and `douyin_publish_cancel` so the model cannot accidentally log out or publish.

### 3. Local Token & Auth Storage Isolation
- **Omit `--profile` for single-account use**: `douyin-open-cli` stores credentials in the **OS native encrypted store** (`credential_storage: "os_native_encrypted_store"` in `douyin_status`).
- **Use `--profile <name>` only for multi-account isolation or mock runs**: Sets `DOUYIN_OPEN_CLI_AUTH_DIR=<data-dir>/profiles/<name>/auth` (`0700` on Unix) and surfaces `credential_storage: "profile_auth_dir"` along with a `profile_warning` noting that auth-dir credentials may be stored in plaintext on disk.

### 4. Strict Privacy Boundary & 3-Second Graceful Degradation
- **Zero local secrets leave your machine**: `CloudFederation` structurally holds no `CliRunner`, no auth paths, and no Douyin tokens. Only sanitized engagement stats, niche/goal inputs, and clean `transcript_text` are sent to `douyin-mcp-cloud`.
- **Resilient offline fallback**: Cloud connection uses a strict 3-second default timeout (`--cloud-timeout-ms 3000`). If `DOUYIN_PRO_URL` / `DOUYIN_PRO_TOKEN` are unset, invalid (`401`), or unreachable, `douyin-mcp-local` degrades gracefully (`federation.connected: false`) and keeps all 12 local tools and 2 local resources 100% available.
