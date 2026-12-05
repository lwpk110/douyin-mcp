# 本地测试指南

[English](LOCAL_TESTING.md) | 简体中文

本指南介绍在 **Windows (PowerShell)** 与 **macOS / Linux (Bash)** 上本地运行和验证 `douyin-mcp` 的三种模式：

1. **模式 1 — 离线测试**：使用 `mock-douyin-open-cli` + 本地 `douyin-mcp-cloud`
2. **模式 2 — 纯本地测试**：使用真实 `douyin-open-cli >= 1.0.12`（无需云端 URL 或 Token）
3. **模式 3 — 完整联邦测试**：使用真实 `douyin-open-cli >= 1.0.12` + `douyin-mcp-cloud`，并通过 MCP 客户端 / MCP Inspector 进行联调

> **安全提示**：以下出现的所有 Token（例如 `demo-pro-key`、`demo-free-key`、`demo-ent-key`）均为非生产演示占位符。切勿提交或泄露真实的 Bearer Token 或抖音账号凭据。

---

## 快速开始

### 环境准备

- **Rust `1.88.0+`**（纯 Rust `rustls` + `ring`，零 C/CGO/OpenSSL/CMake 运行时依赖）
- **可选 — `douyin-open-cli >= 1.0.12`**：仅在真实账号测试（模式 2 与模式 3）时需要；离线 Mock 测试（模式 1）无需安装
- **可选 — Node.js（`npx`）**：用于运行 MCP Inspector 交互调试界面

### 克隆与构建

**Windows (PowerShell)：**
```powershell
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

**macOS / Linux (Bash)：**
```bash
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

构建完成后，三个工作区二进制文件会生成在 `target/debug/` 下：`douyin-mcp-cloud`、`douyin-mcp-local` 和 `mock-douyin-open-cli`。

### 极简两步启动

> 请注意：`douyin-mcp-local` 通过 **stdio MCP JSON-RPC**（`stdin`/`stdout`）通信，日志输出到 `stderr`。请通过 MCP Inspector 或 MCP 客户端启动，不要在裸终端里手动输入。

#### 方式 A：离线 Mock + 本地云端（两步跑通）

1. **终端 1 — 启动 `douyin-mcp-cloud`：**

**Windows (PowerShell)：**
```powershell
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

**macOS / Linux (Bash)：**
```bash
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

2. **终端 2 — 使用 `mock-douyin-open-cli` 启动 `douyin-mcp-local`：**

**Windows (PowerShell)：**
```powershell
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe `
  --cli-path .\target\debug\mock-douyin-open-cli.exe `
  --profile offline-demo `
  --no-browser
```

**macOS / Linux (Bash)：**
```bash
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --profile offline-demo \
  --no-browser
```

#### 方式 B：真实 `douyin-open-cli` 纯本地模式（两步跑通，无需云端）

1. 确认已安装 `douyin-open-cli >= 1.0.12`：

```bash
douyin-open-cli --version
```

2. 以只读纯本地模式启动 `douyin-mcp-local`：

**Windows (PowerShell)：**
```powershell
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash)：**
```bash
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only
```

---

## 本地开发启动

日常修改 Rust 代码并快速联调时，请使用下方的**双终端 `cargo run` 工作流**。

> **为什么 `RUST_LOG=debug` 不会破坏 stdio MCP**：`douyin-mcp-cloud` 与 `douyin-mcp-local` 均通过 `.with_writer(std::io::stderr)` 将 `tracing` 调试日志输出到 **`stderr`**，从而保证 **`stdout` 始终只传输纯净的 stdio JSON-RPC 协议消息**。

### 终端 1：携带调试日志启动 `douyin-mcp-cloud` 并验证 `/health`

**Windows (PowerShell)：**
```powershell
$env:RUST_LOG = "debug"
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

**macOS / Linux (Bash)：**
```bash
RUST_LOG=debug \
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

在另一个终端窗口验证 `GET /health`：

**Windows (PowerShell)：**
```powershell
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
# 预期输出：@{ status = "ok"; service = "douyin-mcp-cloud" }
```

**macOS / Linux (Bash)：**
```bash
curl -fsS http://127.0.0.1:8787/health
# 预期输出：{"service":"douyin-mcp-cloud","status":"ok"}
```

### 终端 2：通过 `cargo run` 启动 `douyin-mcp-local`

- **Mock CLI 开发模式**（请先确保已构建 `mock-douyin-open-cli`）：

**Windows (PowerShell)：**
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

**macOS / Linux (Bash)：**
```bash
cargo build -p douyin-mcp-local --bin mock-douyin-open-cli
RUST_LOG=debug cargo run -p douyin-mcp-local -- \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --profile dev-mock \
  --no-browser \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

- **真实 `douyin-open-cli` 联邦开发模式**（连接终端 1 的云端服务）：

**Windows (PowerShell)：**
```powershell
$env:RUST_LOG = "debug"
cargo run -p douyin-mcp-local -- `
  --no-browser `
  --cloud-url http://127.0.0.1:8787/mcp `
  --cloud-token demo-pro-key
```

**macOS / Linux (Bash)：**
```bash
RUST_LOG=debug cargo run -p douyin-mcp-local -- \
  --no-browser \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

- **纯本地开发模式（不连接云端）**：

**Windows (PowerShell)：**
```powershell
$env:RUST_LOG = "debug"
cargo run -p douyin-mcp-local -- --read-only
```

**macOS / Linux (Bash)：**
```bash
RUST_LOG=debug cargo run -p douyin-mcp-local -- --read-only
```

### 开发验证闭环

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p douyin-mcp-local --test e2e_federation
```

---

## 模式 1：离线测试（`mock-douyin-open-cli` + 本地 `douyin-mcp-cloud`）

模式 1 可在不向抖音发起任何网络请求的情况下，完整验证联邦协议、双通道扫码登录、分页转换、`28001007` 文案状态映射、快照增量对比、WriteGuard 双阶段写保护以及云端订阅等级与配额控制。

### 1. 在本地启动 `douyin-mcp-cloud`

**Windows (PowerShell)：**
```powershell
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

**macOS / Linux (Bash)：**
```bash
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
```

### 2. 在第二个终端中验证 `/health`

**Windows (PowerShell)：**
```powershell
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
# 预期输出：@{ status = "ok"; service = "douyin-mcp-cloud" }
```

**macOS / Linux (Bash)：**
```bash
curl -fsS http://127.0.0.1:8787/health
# 预期输出：{"service":"douyin-mcp-cloud","status":"ok"}
```

### 3. 针对 `mock-douyin-open-cli` 运行 `douyin-mcp-local`

通过 `--cli-path` 指定 Mock CLI，配合 `--profile` 隔离模拟状态，并可按需传入 `--no-browser`（调用 `douyin_auth_login` 时跳过自动拉起系统浏览器）。

可选的 `mock-douyin-open-cli` 测试辅助环境变量：
- `MOCK_CLI_AUTO_COMPLETE_AFTER=1` — 在首次轮询 `douyin_auth_complete` 时即标记登录状态为 `"success"`
- `MOCK_CLI_AUTO_STEP_SNAPSHOT=1` — 每次调用 `video list` 时递增视频互动数据并新增一条作品，便于验证 `douyin_snapshot_diff`
- `MOCK_CLI_ENABLE_WRITE=1` — 在能力探测中暴露 `publish create`，从而启用 `douyin_write_action`

**Windows (PowerShell)：**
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

**macOS / Linux (Bash)：**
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

> 说明：`douyin-mcp-local` 通过 `stdin`/`stdout` 进行 MCP JSON-RPC 通信（日志输出至 `stderr`）。请通过 MCP 客户端或 MCP Inspector 启动，不要在裸终端中手动键入交互。

#### 离线 `mock-douyin-open-cli` 测试视频 ID

对 `mock-douyin-open-cli` 调用 `douyin_video_text` 或 `douyin_video_breakdown` 时：
- `7400000000000001001` -> 返回 `transcript_status: "available"`，包含清洗后的 `spoken_text` 与提取的 `frame_urls`
- `7400000000000008888` -> 模拟 `err_no: 28001007`（`只能查自己的视频`）-> 映射为 `transcript_status: "restricted"`
- `7400000000000009999` -> 模拟 `err_no: 28001007`（`item_id not available`）-> 映射为 `transcript_status: "missing"`

---

## 模式 2：纯本地测试（真实 `douyin-open-cli >= 1.0.12`，无云端）

当你只需要使用 12 个本地 `douyin_*` 工具与 2 个本地资源、而无需连接 `douyin-mcp-cloud` 时，可使用模式 2（省略 `DOUYIN_PRO_URL` / `DOUYIN_PRO_TOKEN`）。此时联邦客户端会自动优雅降级（`federation.connected = false`），全部本地工具依然完全可用。

### 1. 确认已安装 `douyin-open-cli`

**Windows (PowerShell)：**
```powershell
douyin-open-cli --version
# 预期输出：douyin-open-cli 1.0.12（或更高版本）
```

**macOS / Linux (Bash)：**
```bash
douyin-open-cli --version
# 预期输出：douyin-open-cli 1.0.12（或更高版本）
```

`douyin-mcp-local` 按以下优先级自动定位 `douyin-open-cli`：
1. `--cli-path` 参数
2. `DOUYIN_OPEN_CLI_BIN` 环境变量
3. `PATH` 环境变量
4. 系统默认安装路径：Windows 为 `%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe`，macOS/Linux 为 `~/.local/bin/douyin-open-cli`

### 2. 纯本地运行（系统原生加密存储 vs `--profile`，以及 `--read-only`）

- **默认方式（推荐）**：省略 `--profile`。`douyin-open-cli` 将使用**操作系统原生加密凭据存储**（`douyin_status` 返回 `credential_storage: "os_native_encrypted_store"`）。
- **多账号隔离 `--profile <name>`**：设置 `DOUYIN_OPEN_CLI_AUTH_DIR=<data-dir>/profiles/<name>/auth`（Unix 下权限 `0700`），避免多账号互相覆盖。`douyin_status` 会返回 `credential_storage: "profile_auth_dir"` 并附带 `profile_warning`，提示目录模式下的凭据可能以明文形式落盘而非存入系统原生加密存储。
- **只读保护（`--read-only`）**：隐藏并拒绝调用 `douyin_auth_logout` 与 `douyin_write_action`。

**Windows (PowerShell — 默认系统加密存储 + 只读模式)：**
```powershell
.\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash — 默认系统加密存储 + 只读模式)：**
```bash
./target/debug/douyin-mcp-local --read-only
```

### 3. `douyin-open-cli 1.0.12` 预期行为

- `douyin_video_text` / `douyin_video_breakdown` 底层调用 `douyin-open-cli video text --video-id <id>`。
- 在 `douyin-open-cli 1.0.12` 中，`video text` 仅限查询当前登录账号自己的作品：查询他人视频会返回 `ok: false`、`err_no = 28001007` 和 `err_msg = "只能查自己的视频"`，`douyin-mcp-local` 会将其准确映射为 `transcript_status: "restricted"`，同时保留 `err_no`、`err_msg` 与 `log_id`。

---

## 模式 3：完整联邦测试（真实 `douyin-open-cli >= 1.0.12` + `douyin-mcp-cloud`）

1. 启动 `douyin-mcp-cloud`（参见模式 1 第 1 步），并确认 `/health` 返回 `{"service":"douyin-mcp-cloud","status":"ok"}`。
2. 在 MCP 客户端或 MCP Inspector 中配置 `douyin-mcp-local`（若 `douyin-open-cli` 已在 `PATH` 或系统默认路径中，可省略 `--cli-path`），并传入 `DOUYIN_PRO_URL` 与 `DOUYIN_PRO_TOKEN`。

### 使用 MCP Inspector 进行调试

需要安装 Node.js（提供 `npx`）。

**Windows (PowerShell)：**
```powershell
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --no-browser
```

**macOS / Linux (Bash)：**
```bash
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --no-browser
```

*（如需配合离线 Mock 在 Inspector 中调试，在命令末尾追加 `--cli-path ./target/debug/mock-douyin-open-cli --profile inspector-demo` 即可，Windows 下使用 `.\target\debug\mock-douyin-open-cli.exe`。）*

### 端到端验证清单

1. **`douyin_status`** — 检查 `cli_version`、`credential_storage`（`"os_native_encrypted_store"` 或 `"profile_auth_dir"`）、`capabilities` 以及 `federation.connected: true`（同时包含 `remote_tool_count: 4`、`remote_prompt_count: 4`）。
2. **读取资源** — 读取 `douyin://capabilities` 与 `douyin://snapshots/latest`。
3. **`douyin_auth_login` -> `douyin_auth_complete`** — 扫描返回的 MCP `ImageContent` 二维码图片或打开临时 `http://127.0.0.1:<port>/login/<nonce>` 网页，随后调用 `douyin_auth_complete` 确认登录成功并关闭临时二维码 HTTP 服务。
4. **`douyin_video_list` 与 `douyin_user_favorites`** — 传入 `count`（`1-30`）、可选的 ISO-8601/Unix 秒格式 `min_time` / `max_time`，并使用返回的 `cursor` 请求下一页（条目被过滤时会返回 `filtered_count` 与 `filtered_reasons`）。
5. **`douyin_video_breakdown` 与 `douyin_video_text`** — 传入分享链接/口令文案或 `item_id`，核对返回的 `spoken_text`、`frame_urls`、`effective_char_count`，或在 `1.0.12` 中验证他人视频返回 `transcript_status: "restricted"`（`28001007`）。
6. **`douyin_snapshot_capture` -> `douyin_snapshot_diff`** — 连续采集两期快照（模式 1 中启用 `MOCK_CLI_AUTO_STEP_SNAPSHOT=1`，模式 3 中间隔一段时间采集），检查 `deltas`、`new_video_count` 与 `surging_video_count`。
7. **云端工具与 Prompts** — 依次调用 `pro_list_skills` -> `pro_load_skill`（或 MCP `prompts/get`）-> `pro_analyze_breakdown`（仅传脱敏 `transcript_text`）-> `pro_get_custom_plan`（传入 `niche`、`goal` 与可选 `account_summary`）。
8. **可选 WriteGuard（`douyin_write_action`）** — 不传 `--read-only`，确认 `capabilities.discovered_commands` 中包含 `publish create`，先以 `mode: "preview"` 获取 `confirm_token`，再使用完全一致的 `command`、`payload` 和 `confirm_token` 调用 `mode: "execute"`。

---

## 完整 MCP Tools / Prompts / Resources 参考

### 本地工具（`douyin-mcp-local` — 12 个）

| 工具名 | 参数 | 说明 |
| :--- | :--- | :--- |
| `douyin_status` | *（无）* | 返回 CLI 版本与来源、只读标记、Profile 警告、`credential_storage`、能力矩阵 `capabilities`、登录态 `auth` 与云端联邦状态 `federation`。 |
| `douyin_auth_login` | *（无）* | 启动双通道扫码登录：返回 MCP `ImageContent` PNG 二维码、`http://127.0.0.1:<port>/login/<nonce>` 临时本地页与官方指引链接。 |
| `douyin_auth_complete` | *（无）* | 在共享认证互斥锁下轮询一次登录状态；成功后自动停止临时二维码 HTTP 服务。 |
| `douyin_auth_logout` | *（无）* | 退出本地登录状态；`--read-only` 模式下不可见且被拒绝。 |
| `douyin_video_list` | `min_time?`, `max_time?`, `cursor?`, `count?`（`1-30`） | 将 ISO-8601 / Unix 秒转换为毫秒；未传 `max_time` 时自动将 `cursor` 映射为 `--max-time`。 |
| `douyin_video_text` | `item_id` *（必填）* | 调用 `video text --video-id <item_id>`；将 `28001007` 映射为 `transcript_status: "restricted"` 或 `"missing"`，保留 `err_no`、`err_msg`、`log_id`。 |
| `douyin_user_favorites` | `min_time?`, `max_time?`, `cursor?`, `count?`（`1-30`） | 将 ISO-8601 / Unix 秒转换为微秒；`cursor` 映射为 `--max-time`；上报 `filtered_count` 与 `filtered_reasons`。 |
| `douyin_resolve_share_link` | `input` *（必填）* | 解析抖音分享口令、短链（`v.douyin.com/...`）、规范链接或纯数字 `item_id`（短链解析采用禁用自动重定向的 HTTP HEAD）。 |
| `douyin_video_breakdown` | `input` *（必填）* | 解析 `input` 并获取视频口播文本，分离纯净 `spoken_text` 与 `frame_urls`，并计算 `effective_char_count`。 |
| `douyin_snapshot_capture` | `cursor?`, `count?`（`1-30`） | 采集当前账号作品数据并持久化脱敏快照至 `<data-dir>/snapshots/`。 |
| `douyin_snapshot_diff` | `baseline_snapshot_id?`, `current_snapshot_id?` | 对比两期快照（默认上一期 vs 最新一期），返回各作品指标增量、`new_video_count` 与 `surging_video_count`。 |
| `douyin_write_action` | `command`（`["publish", "create"]`）, `payload`, `mode?`（`"preview"` \| `"execute"`）, `confirm_token?` | 双阶段 WriteGuard：`preview` 执行 `--dry-run` 并签发绑定 `(profile, command, payload)` SHA-256 的 5 分钟一次性 `wct_*` 令牌；`execute` 消费令牌并执行一次 `--yes`。`--read-only` 或 CLI 不支持写命令时隐藏。 |

### 云端联邦工具（`douyin-mcp-cloud` — 4 个）

| 工具名 | 参数 | 说明 |
| :--- | :--- | :--- |
| `pro_list_skills` | `tier_filter?`（`"free"` \| `"pro"` \| `"enterprise"`） | 列出可用 Skill 的目录元数据与配额状态，不返回完整 SOP 正文。 |
| `pro_load_skill` | `skill_id` *（必填）* | 按 `skill_id` 加载完整 SOP Markdown 与核对清单，校验订阅等级并扣减配额。 |
| `pro_get_custom_plan` | `niche` *（必填）*, `goal` *（必填）*, `account_summary?`, `horizon_days?` | 依据垂类、目标与脱敏账号摘要生成分阶段执行计划（默认 14 天）。 |
| `pro_analyze_breakdown` | `transcript_text` *（必填）*, `title?`, `stats?`, `niche?` | 基于纯净口播文本与脱敏统计指标生成五步爆款拆解、`hook_score`、可复用开头钩子与 CTA 模板。 |

### MCP Prompts（`douyin-mcp-cloud` — 4 个，由 `douyin-mcp-local` 联邦透传）

全部支持可选参数 `topic`，并在调用 `prompts/get` 时校验订阅等级与配额：

| Prompt 名称 | 订阅等级要求 | 说明 |
| :--- | :--- | :--- |
| `viral_breakdown_sop` | `free` | 爆款视频五步拆解 SOP（前 3 秒钩子、中段留存、价值密度、评论区 CTA）。 |
| `account_review_sop` | `pro` | 账号周期复盘与涨粉诊断 SOP（结合快照增量对比）。 |
| `favorites_curation_sop` | `pro` | 收藏夹灵感库选题萃取 SOP（结合 `filtered_count` 剔除失效样本）。 |
| `enterprise_matrix_sop` | `enterprise` | 多号矩阵协同、AB 钩子测试与 WriteGuard 合规发布 SOP。 |

### MCP Resources（`douyin-mcp-local` — 2 个）

| URI | MIME 类型 | 说明 |
| :--- | :--- | :--- |
| `douyin://capabilities` | `application/json` | 探测得到的 `douyin-open-cli` 能力矩阵、`cli_source`、`profile`、`profile_warning`、`read_only` 与 `federation` 状态。 |
| `douyin://snapshots/latest` | `application/json` | 本地最新采集的快照元数据摘要（`available`、`latest`）。 |
