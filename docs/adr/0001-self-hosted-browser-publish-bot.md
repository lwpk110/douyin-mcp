# ADR-0001: Self-Hosted Browser Publish Bot in `douyin-mcp`

English | [简体中文](0001-self-hosted-browser-publish-bot.zh-CN.md)

---

## 1. Metadata

| Field | Value |
| :--- | :--- |
| **Status** | `Accepted` |
| **Date** | `2026-12-08` |
| **Deciders** | `douyin-mcp` Project Maintainer |
| **Scope** | `crates/douyin-mcp-browser` (new), `crates/douyin-mcp-local`, `crates/douyin-mcp-common`, local CLI subcommands, MCP Tools, and downstream publish skills |

---

## 2. Context & Problem Statement

Currently, `douyin-mcp` (`douyin-mcp-local`) wraps the official `douyin-open-cli` (`v1.0.12`). In practice, the official OpenAPI channel imposes two hard limitations:

1. **Read-only scope boundary**: `douyin-open-cli 1.0.12` only provides read-only OpenAPI scopes (`user_info`, `user.video.list.info`, `user.video.engagement.records`) and has no `publish` subcommand. It cannot upload videos, run cover/content checks, or publish through Douyin Creator Center.
2. **Incompatible authentication domains**: OpenAPI OAuth tokens cannot be reused as `creator.douyin.com` browser session cookies.

As a result, full-chain video publishing currently depends entirely on an external host bot ecosystem (Orca's bot + Orca embedded browser CLI + the `douyin-video-publish` skill). This creates several issues:

- **Host ecosystem lock-in**: MCP and CLI users on Cursor, Claude Desktop, Cherry Studio, or custom agents cannot run the Douyin publishing workflow independently of Orca.
- **Fragmented lifecycle & reliability**: Read/analytics live in `douyin-mcp-local` while publishing lives in external host scripts, making unified job state tracking, multi-account isolation, idempotency, and diagnostics difficult.
- **Inconsistent risk-control & credential hygiene**: Ad-hoc external automation lacks a single engineering baseline for session handling, human-like pacing, and compliance boundaries.

The project owner has decided to build `douyin-mcp`'s own self-hosted browser publish bot so that any MCP client or CLI user can execute the full-chain Douyin publishing workflow independently, with the user responsible only for authentication and authorization (QR login and occasional risk-control challenges).

---

## 3. Decision Drivers

1. **Zero external host lock-in & single-binary distribution**: Preserve `douyin-mcp`'s pure Rust distribution model with zero Node.js or Python runtime dependencies, usable from any MCP client or CLI.
2. **"User only does auth" ergonomics**: Automatically complete the full publishing chain whenever login is valid and Publish Assistant checks pass; seamlessly hand off to the user in a visible browser window for QR login or risk-control challenges and resume automatically once completed.
3. **Human-like pacing & anti-bot resilience**: Avoid headless automation fingerprints, rigid fixed-millisecond delays, and instant DOM dumps to minimize unnecessary risk-control triggers.
4. **Long-running observability & duplicate-publish prevention**: Uploading, transcoding, and optional auth waiting are long-running operations that require a persisted state machine, resume/cancel controls, idempotency guards, and per-account serial isolation.
5. **Strict credential hygiene & compliance boundaries**: Never leak or serialize browser cookies/tokens; never attempt to bypass or auto-solve CAPTCHAs, sliders, or SMS verification.
6. **Clean separation of concerns**: Keep the Rust bot deterministic and LLM-free; video content inspection and copywriting (title, caption, `#话题` hashtags) remain the responsibility of the upstream MCP client/LLM.

---

## 4. Considered Options

### 4.1 Architecture & Integration Form

| Option | Pros | Cons | Decision |
| :--- | :--- | :--- | :--- |
| **A. Dedicated workspace crate (`crates/douyin-mcp-browser`) integrated into `douyin-mcp-local` (MCP Tools + CLI subcommands)** | Reuses workspace types and single-binary delivery; works with any MCP client and CLI; clean modular boundary | Adds async job orchestration responsibilities to `douyin-mcp-local` | **Selected** |
| B. Continue relying on external host bot (Orca browser CLI + Skill) | Zero browser driver code inside `douyin-mcp` | Permanently coupled to Orca; unusable by standalone MCP/CLI users | Rejected |
| C. Separate standalone daemon service (separate repo / HTTP server) | Process-level isolation | Adds installation, auth, and lifecycle overhead; breaks simple local stdio UX | Rejected |

### 4.2 Browser Automation Engine

| Option | Pros | Cons | Decision |
| :--- | :--- | :--- | :--- |
| **A. `BrowserDriver` trait abstraction, default Rust-native CDP (e.g., `chromiumoxide`) driving local Chrome/Chromium + optional `--remote-debugging-port` attach** | Zero Node.js/Python runtime dependencies; preserves single-binary distribution; trait enables mocking and future drivers | Requires implementing higher-level human-like interaction primitives in Rust | **Selected** |
| B. Embedded/bridged Playwright (Node.js or Python) | Mature ecosystem and rich locator APIs | Pulls in Node.js/Python runtimes and browser downloads; breaks pure Rust single-binary distribution | Rejected |
| C. WebDriver (`chromedriver` / `fantoccini`) | W3C standard protocol | Requires managing version-matched `chromedriver` binaries; stronger automation fingerprint | Rejected |

### 4.3 Browser Mode (Headed vs. Headless)

| Option | Pros | Cons | Decision |
| :--- | :--- | :--- | :--- |
| **A. Always Headed (visible window) + persistent isolated profile** | Minimizes headless automation fingerprinting; enables seamless in-window human interaction for QR login and risk-control challenges | Requires a local graphical display (headless Linux servers must attach to an external CDP endpoint or display server) | **Selected** |
| B. Headless by default, switch to headed on auth/challenge | Runs invisibly in the background | Higher headless detection risk; relaunching in headed mode loses live upload/page state | Rejected |

### 4.4 Publish Gate

| Option | Pros | Cons | Decision |
| :--- | :--- | :--- | :--- |
| **A. Auto-click「发布」(Publish) once login is valid and Publish Assistant checks pass; pause only on risk-control or unrecoverable failures** | Fulfills "user only does auth" with true end-to-end automated publishing | Upstream client must finalize copy/media before calling; relies on strict idempotency checks | **Selected** |
| B. Mandatory second HITL confirmation gate (e.g., `confirm_token`) before every publish click | Extra manual safety checkpoint | Interrupts full-chain automation on every single publish | Rejected |

### 4.5 Execution Model (Sync vs. Async Job)

| Option | Pros | Cons | Decision |
| :--- | :--- | :--- | :--- |
| **A. Async job model (`douyin_publish_video` returns `job_id`, plus status polling / MCP progress notifications and `cancel` / `resume`)** | Prevents MCP tool timeouts during upload, transcoding, and QR login waits; supports recovery and cancellation | Clients must poll status or consume MCP progress notifications | **Selected** |
| B. Single blocking synchronous MCP tool call | Simple request/response shape | Frequently exceeds MCP client tool timeouts and leaves uncertain submission state | Rejected |

---

## 5. Architectural Decision Details

### 5.1 High-Level Architecture

```mermaid
flowchart TB
    Client["Upstream MCP Client / LLM / CLI User<br/>(Video inspection, title/caption/#hashtag authoring)"]
    Local["douyin-mcp-local<br/>(MCP Tools + CLI Subcommands + Async Job Scheduler)"]
    Store[("Local Persistent Store<br/>Job State Machine / Idempotency Keys / Diagnostics")]
    BrowserCrate["crates/douyin-mcp-browser<br/>(Deterministic, LLM-Free Publish Engine)"]
    Driver["BrowserDriver Trait<br/>Default: Rust-native CDP (chromiumoxide)<br/>Optional: Attach via --remote-debugging-port"]
    Chrome["Local Chrome / Chromium (Headed Mode)<br/>Isolated Profile: {data_dir}/profiles/{account_id}"]
    Creator["creator.douyin.com<br/>(Douyin Creator Center)"]
    OpenCLI["douyin-open-cli (Optional, Non-Blocking)<br/>Post-publish video list readback"]

    Client -->|"Structured publish params"| Local
    Local <--> Store
    Local --> BrowserCrate
    BrowserCrate --> Driver
    Driver --> Chrome
    Chrome <--> Creator
    Local -.->|"Optional readback if logged in"| OpenCLI
```

### 5.2 Decision 1 — Architecture & Integration Form

- Introduce a dedicated workspace crate (`crates/douyin-mcp-browser`) inside `douyin-mcp`, encapsulating the browser driver, interaction primitives, human-like pacing, Creator Center workflow, and diagnostic capture, integrated into `crates/douyin-mcp-local`.
- Expose browser publishing capabilities as **standard MCP Tools** for any MCP client (Cursor, Claude Desktop, Cherry Studio, Orca, custom agents, etc.) as well as **CLI subcommands** (`douyin-mcp-local`), decoupling publishing from the Orca bot/browser ecosystem.
- **Deterministic & LLM-free core**: The Rust publish bot executes a deterministic browser state machine with no embedded LLM calls. Video content inspection, copywriting (title, caption, `#话题` hashtags), and creative decisions remain the responsibility of the upstream MCP client/LLM, which passes structured publish parameters into the bot.

### 5.3 Decision 2 — Browser Automation Engine

- Define a `BrowserDriver` trait abstracting navigation, element lookup, clicking, human-paced typing, file upload, login-state sniffing, screenshots, and accessibility/DOM snapshot capture—enabling mock-driver unit testing and future backend flexibility.
- The default implementation uses **Rust-native CDP** (e.g., `chromiumoxide`) to drive a locally installed Chrome/Chromium binary, requiring zero Node.js or Python runtime dependencies and preserving single-binary distribution.
- Also support attaching to an external Chrome DevTools Protocol endpoint (`--remote-debugging-port`) for advanced debugging or custom browser environments.

### 5.4 Decision 3 — Browser Mode, Authentication & Risk-Control Handling ("User Only Does Auth")

- **Always Headed + Persistent Isolated Profile**: Launch Chrome in headed (visible window) mode to minimize headless automation fingerprinting and allow seamless human interaction whenever QR login or occasional risk-control challenges (slider captcha, SMS verification) occur.
- **Automatic Login Sniffing**: Detect login state on `creator.douyin.com`. If unauthenticated, transition to `awaiting_auth` and automatically poll/sniff for login completion—as soon as the user scans the QR code (or completes verification), the bot immediately resumes the full publishing chain without requiring an extra manual confirmation step.
- **Strict Credential Hygiene**: Browser cookies and session storage live exclusively in OS-protected local Chrome `user-data-dir` directories; never print, serialize, or return raw cookies/tokens in logs, diagnostic artifacts, or MCP tool responses.
- **Compliance Boundary**: Never attempt to bypass or auto-solve CAPTCHAs, sliders, or SMS verification. Whenever a challenge is detected, pause into `needs_intervention` and hand off to the user in the visible browser window.

### 5.5 Decision 4 — Full-Chain Automatic Publish & Human-Like Pacing

#### Full-Chain Automated Workflow

1. Open the Douyin Creator Center upload page (`creator.douyin.com`).
2. Auto-sniff login state (wait and resume automatically after QR login if unauthenticated).
3. Detect and handle/discard any stale unpublished draft prompt to avoid contaminating the current upload.
4. Upload the local video file and wait until upload/initial processing is ready.
5. Fill the title, caption, and `#话题` hashtags—properly triggering and selecting topic pills rather than dumping plain `#` text.
6. Inspect the「发文助手」(Publish Assistant) panel and auto-remediate recoverable issues—for example, setting both horizontal and vertical covers when「横/竖双封面缺失」is flagged, then clicking「重新检测」(Re-check) until both「作品未见异常」and「封面检测通过」pass.
7. Once login is valid and Publish Assistant checks pass, **automatically click「发布」(Publish)** with no mandatory second HITL confirmation gate (pause for human intervention only on risk-control challenges or unrecoverable check failures).
8. Verify submission by confirming redirect to `/creator-micro/content/manage` or an explicit publish success confirmation.

#### Human-Like Behavior (Anti-Robotic Pacing)

- **Randomized natural delays & jitter**: Insert randomized natural intervals between actions; never use rigid fixed-millisecond pacing.
- **Human-paced character-by-character typing**: Type title, caption, and `#话题` hashtags character by character with variable cadence and micro-pauses, avoiding instant programmatic DOM text dumps.
- **Natural pointer trajectories & pre-click hover**: Scroll interactive controls into view, move the cursor along natural trajectories, and briefly hover before clicking.
- **Minimize automation fingerprint leakage**: Avoid obvious automation markers (such as `navigator.webdriver`) and avoid robotic burst concurrency.

### 5.6 Decision 5 — Async Job State Machine, Idempotency & Multi-Account Isolation

#### Async MCP Tool Model

Because video upload, transcoding, human-like pacing, and optional auth waiting are long-running operations, publishing is exposed through an async job model:

- `douyin_publish_video`: Validates inputs, accepts/generates an `idempotency_key`, creates a persisted job, and immediately returns `job_id` and initial state.
- `douyin_publish_status`: Reports current state, progress summary, intervention instructions, and diagnostic artifact pointers; emits MCP progress notifications when supported by the client.
- `douyin_publish_resume`: Resumes a `needs_intervention` job after the user resolves a risk-control challenge or manual blocker in the browser window.
- `douyin_publish_cancel`: Cancels an in-flight job prior to irreversible submission and cleans up execution state.

#### Persisted State Machine

```mermaid
stateDiagram-v2
    [*] --> pending
    pending --> awaiting_auth : No active session detected
    pending --> uploading : Valid session detected
    awaiting_auth --> uploading : Login sniffed successfully
    uploading --> editing : Video upload ready
    editing --> checking : Title/caption/#hashtags/cover filled
    checking --> checking : Auto-remediate (e.g. dual covers) & re-check
    checking --> publishing : Publish Assistant & cover checks passed
    publishing --> published : Redirected to content/manage or confirmed

    awaiting_auth --> needs_intervention : Risk-control challenge / auth timeout
    uploading --> needs_intervention : Risk-control or manual blocker
    editing --> needs_intervention : Risk-control or UI blocker
    checking --> needs_intervention : Unrecoverable Publish Assistant issue
    publishing --> needs_intervention : Risk-control or uncertain submission

    needs_intervention --> uploading : Resumed after user action
    needs_intervention --> editing : Resumed after user action
    needs_intervention --> checking : Resumed after user action
    needs_intervention --> publishing : Resumed after user action
    needs_intervention --> published : Confirmed on content/manage

    pending --> cancelled : User cancelled
    awaiting_auth --> cancelled : User cancelled
    uploading --> cancelled : User cancelled
    editing --> cancelled : User cancelled
    checking --> cancelled : User cancelled
    needs_intervention --> cancelled : User cancelled

    pending --> failed : Fatal validation/environment error
    uploading --> failed : Unrecoverable upload failure
    editing --> failed : Unrecoverable edit failure
    checking --> failed : Unrecoverable check failure
    publishing --> failed : Confirmed submission failure
```

Full state set: `pending`, `awaiting_auth`, `uploading`, `editing`, `checking`, `publishing`, `published`, `needs_intervention`, `failed`, `cancelled`. All transitions are persisted locally so state remains inspectable across reconnects or restarts.

#### Idempotency & Anti-Duplicate Publish

- Require or derive an `idempotency_key` (e.g., from `account_id` + video file hash + publish intent).
- **Never blindly auto-retry「发布」**: If the submission outcome is uncertain (e.g., timeout or network hiccup after clicking Publish), the bot must first inspect `/creator-micro/content/manage` to check whether the video was already created before taking any further action, preventing duplicate posts.

#### Multi-Account Isolation & Serial Locking

- Isolate Chrome `user-data-dir` per `account_id` (e.g., `<data_dir>/profiles/<account_id>`) so cookies, storage, and caches never bleed across accounts.
- Enforce a **per-account serial execution lock** so concurrent jobs targeting the same account never collide inside the same browser profile.

### 5.7 Decision 6 — DOM Resilience, Diagnostics & Ecosystem Evolution

- **Layered Selector Strategy**:
  1. Semantic ARIA / accessibility role and visible text matching first;
  2. Structured CSS selector fallback second;
  3. Externalizable, versioned selector ruleset so Creator Center UI changes can be patched quickly without major code refactors.
- **Diagnostic Artifacts**: On `failed` or `needs_intervention`, capture a local sanitized screenshot, accessibility/DOM snapshot summary, and structured step trace to accelerate troubleshooting and selector maintenance.
- **Relationship with `douyin-open-cli` & Orca Skill**:
  - `douyin-open-cli` remains an **optional, non-blocking** post-publish readback channel (`video list` verification when already authenticated).
  - The existing Orca `douyin-video-publish` skill will evolve to invoke `douyin-mcp-local`'s native publish MCP tools instead of driving Orca's embedded browser CLI directly.

---

## 6. Security, Privacy & Compliance Boundaries

1. **Local credential isolation**: Browser profile directories (`<data_dir>/profiles/<account_id>`) remain strictly on local disk (with `0700` permissions on Unix). No cookies, session storage, tokens, or account secrets are ever returned in MCP responses or sent to `douyin-mcp-cloud`.
2. **Sanitized logs & diagnostics**: `tracing` logs continue to target `stderr` exclusively (preserving clean `stdout` stdio MCP framing), and neither logs nor diagnostic snapshots may contain raw credentials, phone numbers, or verification codes.
3. **Zero anti-bot/CAPTCHA bypass**: No CAPTCHA solving, slider spoofing, or SMS interception is permitted; all verification challenges pause into `needs_intervention` for direct human resolution in the visible browser window.
4. **Read-only mode compatibility**: When `douyin-mcp-local` is launched with `--read-only`, all browser publish write tools must remain disabled/hidden, matching existing safety defaults.

---

## 7. Consequences

### Positive

- **Ecosystem independence**: Any MCP client (Cursor, Claude Desktop, Cherry Studio, Orca, custom agents) or CLI user can run full-chain Douyin publishing without Orca-specific dependencies.
- **Unified reliability baseline**: Standardizes login sniffing, human-like pacing, persisted job state, idempotency, and per-account isolation in one place.
- **Pure Rust distribution**: Keeps the workspace free of Node.js and Python runtime dependencies.

### Negative / Trade-offs

- **UI maintenance burden**: Browser automation inherently depends on `creator.douyin.com` DOM/text conventions; even with layered externalized selectors, periodic updates will be needed as the Creator Center evolves.
- **Graphical environment requirement**: Default headed mode requires a desktop display; headless Linux servers must attach to an external visible browser via `--remote-debugging-port` or provide a display server.
- **Local browser prerequisite**: Users must have a compatible Chrome or Chromium binary installed locally.

### Risks & Mitigations

| Risk | Mitigation |
| :--- | :--- |
| Creator Center UI/DOM changes break a publish step | Layered selectors (ARIA/text first + CSS fallback) + externalized versioned ruleset + automatic diagnostic screenshots and DOM summaries on failure |
| Network hiccup after clicking「发布」causes duplicate posts | Required/derived `idempotency_key` + forbid blind publish retries + verify `/creator-micro/content/manage` before any retry |
| Automation triggers account risk-control challenges | Always-headed browser + persistent profile + human-like pacing and pointer trajectories + immediate `needs_intervention` handoff |
| Concurrent jobs on the same account corrupt browser profile | Per-`account_id` `user-data-dir` isolation + mandatory per-account serial execution lock |

---

## 8. Phased Implementation Roadmap

### Phase 1: `BrowserDriver` Abstraction, Profile Isolation & Auto-Login Sniffing
- Add `crates/douyin-mcp-browser` to the Cargo workspace.
- Define the `BrowserDriver` trait and implement Rust-native CDP (e.g., `chromiumoxide`) for local headed Chrome launch and `--remote-debugging-port` attachment.
- Implement `<data_dir>/profiles/<account_id>` isolation, per-account serial locking, and `creator.douyin.com` automatic login-state sniffing.

### Phase 2: Human-Like Interaction Primitives & Full-Chain Publish Executor
- Implement randomized natural delays/jitter, character-by-character typing with variable cadence, natural mouse trajectories, and scroll-into-view/hover primitives.
- Implement layered selector resolution with an externalized versioned ruleset.
- Wire the full publish chain: draft handling -> video upload -> title/caption/`#话题` pill registration -> 「发文助手」inspection and horizontal/vertical dual-cover auto-remediation -> 「重新检测」-> automatic「发布」-> `/creator-micro/content/manage` verification.

### Phase 3: Async Job State Machine, Idempotency & MCP/CLI Exposure
- Implement the persisted 10-state job machine, `idempotency_key` duplicate-publish protection, and failure/intervention diagnostic artifact capture.
- Expose async publish MCP tools (`douyin_publish_video`, `douyin_publish_status`, `douyin_publish_resume`, `douyin_publish_cancel`), progress notifications, and CLI subcommands in `douyin-mcp-local`, integrated with `--read-only` gating and optional `douyin-open-cli` post-publish readback.

### Phase 4: Skill Migration & Production Hardening
- Migrate the Orca `douyin-video-publish` skill to invoke `douyin-mcp-local`'s native publish MCP tools.
- Add mock-driver integration tests, end-to-end state-machine recovery tests, and cross-platform (macOS / Linux / Windows) Chrome binary discovery hardening.
