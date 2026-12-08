# douyin-mcp

[English](README.md) | 简体中文

面向抖音官方 CLI（`douyin-open-cli 1.0.12+`）的 Rust 联邦式 Model Context Protocol（MCP）工作区，将**本地 stdio 官方桥接服务**（`douyin-mcp-local`）与**远程 VPS 增值 Streamable HTTP 服务端**（`douyin-mcp-cloud`）协同组合。

> **使用指南与实战手册**：查看完整客户端接入配置与六大抖音实战操作场景，请参阅 [`docs/USAGE_GUIDE.zh-CN.md`](docs/USAGE_GUIDE.zh-CN.md)（[English](docs/USAGE_GUIDE.md)）。

---

## 联邦式架构

```text
+-----------------------------------------------------------------------------------+
| MCP 客户端（Claude Desktop / Cursor / Cherry Studio / MCP Inspector）              |
+-----------------------------------------+-----------------------------------------+
                                          | stdio (JSON-RPC)
                                          v
+-----------------------------------------------------------------------------------+
| douyin-mcp-local（本地官方桥接 + 联邦客户端）                                      |
|                                                                                   |
|  1. CLI 定位与动态探测（--version、--help、子命令 --help）                          |
|  2. 凭据隔离：操作系统原生加密存储（或通过 --profile 指定 auth 目录）                |
|  3. 双通道扫码登录：MCP ImageContent PNG + 127.0.0.1:0/login/<nonce>                |
|  4. 16 个本地工具：status、auth_{login,complete,logout}、video_{list,text,         |
|     breakdown}、user_favorites、resolve_share_link、snapshot_{capture,diff}、      |
|     write_action（仅白名单允许 publish create：preview -> confirm_token -> execute）|
|     以及 publish_{video,status,resume,cancel}（自托管浏览器异步发布引擎）           |
|  5. 2 个本地资源：douyin://capabilities、douyin://snapshots/latest                  |
|                                                                                   |
|  [隐私边界：绝不向云端传输本地抖音 Token、auth 路径或环境变量]                        |
+-----------------------------------------+-----------------------------------------+
                                          | Streamable HTTP + Bearer Token（3s 超时，
                                          | 401/断网时优雅降级）
                                          v
+-----------------------------------------------------------------------------------+
| douyin-mcp-cloud（远程 VPS 增值 MCP 服务端）                                       |
|                                                                                   |
|  1. Axum Bearer 鉴权中间件（缺失或无效返回 401，注入 SubscriberContext 等级上下文）  |
|  2. 4 个按订阅等级鉴权的工具 + 4 个 MCP Prompts（按会话/Token 计算配额）：          |
|     - pro_list_skills（仅返回目录元数据；绝不一次性倾倒全部 SOP 正文）              |
|     - pro_load_skill（校验订阅等级 + 扣减配额）                                     |
|     - pro_get_custom_plan（垂类 + 目标 + 脱敏账号指标 -> 3 阶段执行计划）            |
|     - pro_analyze_breakdown（纯净口播 transcript_text + 数据指标 -> 5 步拆解）       |
|  3. 端点：GET /health、POST/GET/DELETE /mcp                                        |
+-----------------------------------------------------------------------------------+
```

### 工作区结构

| Crate | 职责 |
| :--- | :--- |
| [`crates/douyin-mcp-common`](crates/douyin-mcp-common) | 严格脱敏的共享领域模型（`VideoItem`、`TranscriptResult`、`CapabilityMatrix`、`SnapshotRecord`、`SnapshotDiff`、`SkillSummary`、`CustomPlanRequest`、`ViralBreakdownAnalysis`）及错误类型，零密钥/零 Token 字段。 |
| [`crates/douyin-mcp-cloud`](crates/douyin-mcp-cloud) | 远程 Streamable HTTP MCP 服务端（`rmcp 3.12.1`、`axum`、`tokio`），提供 Bearer 鉴权（`free` / `pro` / `enterprise`）、同时以工具（`pro_*`）和 MCP Prompts 暴露的 4 个分级 Skill、定制增长计划与五步爆款拆解引擎。 |
| [`crates/douyin-mcp-browser`](crates/douyin-mcp-browser) | 自托管 Rust 原生 CDP 浏览器发布引擎（`chromiumoxide`），包含有头模式创作者中心扫码登录嗅探、拟人化交互原语、分层选择器规则集、多账号独立 Profile 与文件锁隔离，以及支持崩溃恢复的 10 状态持久化任务管理器（[ADR-0001](docs/adr/0001-self-hosted-browser-publish-bot.zh-CN.md)）。 |
| [`crates/douyin-mcp-local`](crates/douyin-mcp-local) | 本地 stdio MCP 服务端（`rmcp 3.12.1`），暴露 16 个 `douyin_*` 工具（含 4 个异步浏览器发布工具）与 2 个 `douyin://` 资源，封装 `douyin-open-cli`、双通道扫码登录、WriteGuard、本地快照、`publish` CLI 子命令、支持 3 秒优雅降级的联邦云端客户端，以及用于离线验证的 `mock-douyin-open-cli` 二进制程序。 |

---

## 快速开始

### 环境准备

- **Rust `1.88.0+`**（纯 Rust `rustls` + `ring`，零 C/CGO/OpenSSL/CMake 运行时依赖）
- **可选 — `douyin-open-cli >= 1.0.12`**：仅真实抖音账号实机调用时需要（离线 Mock 测试无需安装）
- **可选 — Node.js（`npx`）**：用于通过 MCP Inspector 交互式调试工具

### 克隆与构建

```bash
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

### 极简两步启动

> 以下出现的 `demo-*` Token 均为非生产演示占位符。由于 `douyin-mcp-local` 通过 **stdio MCP JSON-RPC** 通信，请通过 MCP 客户端（Claude Desktop、Cursor、Cherry Studio）或 [MCP Inspector](#使用-mcp-inspector-交互调试) 启动，不要在裸终端中手动键入标准输入。

#### 方式 A：离线 Mock + 本地云端（无需登录抖音账号）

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

2. **终端 2 — 使用 `mock-douyin-open-cli` 启动 `douyin-mcp-local`（通过 MCP Inspector）：**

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

#### 方式 B：真实 `douyin-open-cli` 纯本地模式（无需启动云端）

1. 确认官方 CLI 已安装：

```bash
douyin-open-cli --version
# 预期输出：douyin-open-cli 1.0.12（或更高版本）
```

2. 以只读纯本地模式启动 `douyin-mcp-local`（省略 `--cloud-url` / `--cloud-token`）：

**Windows (PowerShell)：**
```powershell
.\target\debug\douyin-mcp-local.exe --read-only
# 或使用 MCP Inspector 交互调试：
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash)：**
```bash
./target/debug/douyin-mcp-local --read-only
# 或使用 MCP Inspector 交互调试：
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only
```

---

## 本地开发启动

在日常 Rust 开发调试中，建议使用**双终端 `cargo run` 工作流**直接从源码运行。

> **日志说明**：`douyin-mcp-cloud` 与 `douyin-mcp-local` 均将 `tracing` 日志（如 `RUST_LOG=debug`）输出到 **`stderr`**。其中 `douyin-mcp-local` 的 **`stdout` 严格保留给 stdio MCP JSON-RPC** 协议帧，开启调试日志不会污染协议通道。

### 终端 1：携带调试日志启动 `douyin-mcp-cloud` 并验证 `/health`

**Windows (PowerShell)：**
```powershell
$env:RUST_LOG = "debug"
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787

# 在另一个终端中验证健康检查：
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
```

**macOS / Linux (Bash)：**
```bash
RUST_LOG=debug \
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787

# 在另一个终端中验证健康检查：
curl -fsS http://127.0.0.1:8787/health
```

### 终端 2：通过 `cargo run` 启动 `douyin-mcp-local`

按需选择以下三种开发模式之一：

1. **Mock CLI 开发模式**（如尚未执行过 `cargo build --workspace`，请先构建 `mock-douyin-open-cli`）：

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

2. **真实 `douyin-open-cli` 联邦开发模式**（连接终端 1 的本地云端）：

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

3. **纯本地开发模式（不连云端）**：

**Windows (PowerShell)：**
```powershell
$env:RUST_LOG = "debug"
cargo run -p douyin-mcp-local -- --read-only
```

**macOS / Linux (Bash)：**
```bash
RUST_LOG=debug cargo run -p douyin-mcp-local -- --read-only
```

### 使用 MCP Inspector 交互调试

需要安装 Node.js（提供 `npx`）。既可以直接调试已编译的二进制程序，也可以通过 `cargo run -q` 从源码启动：

**Windows (PowerShell)：**
```powershell
$env:RUST_LOG = "debug"
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --no-browser
# 或在频繁改代码期间直接通过 Cargo 启动：
npx @modelcontextprotocol/inspector cargo run -q -p douyin-mcp-local -- --no-browser
```

**macOS / Linux (Bash)：**
```bash
RUST_LOG=debug \
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --no-browser
# 或在频繁改代码期间直接通过 Cargo 启动：
RUST_LOG=debug DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" DOUYIN_PRO_TOKEN="demo-pro-key" \
  npx @modelcontextprotocol/inspector cargo run -q -p douyin-mcp-local -- --no-browser
```

### 开发验证闭环

每次提交前建议依次执行格式检查、Lint、全量测试以及端到端联邦测试：

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p douyin-mcp-local --test e2e_federation
```

---

## CLI 配置参考

### `douyin-mcp-cloud` 参数与环境变量

| 参数 | 环境变量 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `--bind` | `DOUYIN_CLOUD_BIND` | `127.0.0.1:8787` | 监听地址（支持 `:0` 临时端口；位于反向代理后时请使用 `0.0.0.0:8787`）。 |
| `--tokens` | `DOUYIN_CLOUD_TOKENS` | *（必填）* | 逗号分隔的 `<token>:<tier>` 键值对（支持 `free`、`pro`、`enterprise`）。 |
| `--allowed-hosts` | `DOUYIN_CLOUD_ALLOWED_HOSTS` | 回环地址 + 绑定主机 | 逗号分隔的允许 `Host` 请求头列表（反向代理后可使用 `*`）。 |
| `--quota-free` | — | `3` | `free` 等级单会话/单 Token 的 Skill 加载配额上限。 |
| `--quota-pro` | — | `50` | `pro` 等级单会话/单 Token 的 Skill 加载配额上限。 |
| `--quota-enterprise` | — | `500` | `enterprise` 等级单会话/单 Token 的 Skill 加载配额上限。 |

服务端点：
- 健康检查：`GET http://127.0.0.1:8787/health`
- Streamable HTTP MCP：`POST/GET/DELETE http://127.0.0.1:8787/mcp`（需携带 `Authorization: Bearer <token>`）

### `douyin-mcp-local` 参数与环境变量

| 参数 | 环境变量 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `--cli-path` | `DOUYIN_OPEN_CLI_BIN` | 自动探测 | `douyin-open-cli` 可执行文件路径（未指定时依次查找 `PATH`、Windows `%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe` 或 macOS/Linux `~/.local/bin/douyin-open-cli`）。 |
| `--profile` | `DOUYIN_PROFILE` | *（未设置）* | 将认证目录隔离到 `<data-dir>/profiles/<name>/auth`（`DOUYIN_OPEN_CLI_AUTH_DIR`，Unix 权限 `0700`），并在 `douyin_status` 中返回明文存储警告。省略时保留操作系统原生加密凭据存储。 |
| `--data-dir` | `DOUYIN_MCP_DATA_DIR` | 系统本地数据目录 | 覆盖快照与 profile 目录的存储根目录。 |
| `--cloud-url` | `DOUYIN_PRO_URL` | *（未设置）* | 远程 `douyin-mcp-cloud` 的 `/mcp` URL。 |
| `--cloud-token` | `DOUYIN_PRO_TOKEN` | *（未设置）* | 访问 `douyin-mcp-cloud` 的 Bearer 订阅 Token。 |
| `--read-only` | — | `false` | 隐藏并拒绝所有写工具（`douyin_auth_logout`、`douyin_write_action`、`douyin_publish_video`、`douyin_publish_resume`、`douyin_publish_cancel`）及写操作 `publish` CLI 子命令（`douyin_publish_status` / `publish status` 仍可只读查询）。 |
| `--no-browser` | — | `false` | 调用 `douyin_auth_login` 时不自动拉起系统默认浏览器。 |
| `--cloud-timeout-ms` | — | `3000` | 联邦连接超时毫秒数（最小 `100`）。云端未配置、返回 `401` 或超时时，本地工具仍保持 100% 可用。 |
| `--cli-timeout-ms` | — | `15000` | 调用本地 `douyin-open-cli` 子进程的超时毫秒数（最小 `500`）。 |
| — | `DOUYIN_CHROME_PATH` / `DOUYIN_CHROME_BIN` | 自动探测 | 自托管浏览器发布使用的本地 Chrome / Chromium 可执行文件路径覆盖（依次回退至 `CHROME_PATH`、各平台默认安装路径与 `PATH`）。 |

### 自托管浏览器发布 CLI 子命令（`douyin-mcp-local publish`）

除默认 stdio MCP 服务模式外，也可直接通过 `douyin-mcp-local publish` 子命令以有头 Chrome 模式执行抖音创作者中心视频发布（详见 [ADR-0001](docs/adr/0001-self-hosted-browser-publish-bot.zh-CN.md) 与 [`docs/USAGE_GUIDE.zh-CN.md`](docs/USAGE_GUIDE.zh-CN.md#自托管浏览器视频发布)）：

```bash
# 提交发布任务（按 --account-id 隔离独立 Chrome Profile 并拉起有头浏览器窗口）
douyin-mcp-local publish start \
  --account-id creator_main \
  --video /path/to/demo.mp4 \
  --title "Rust MCP 自托管发布演示" \
  --caption "通过拟人化交互自动完成抖音创作者中心视频投稿" \
  --hashtag Rust --hashtag 抖音创作 \
  --visibility public

# 可选：接管已打开的 Chrome 调试端口，或提交后立即返回不阻塞等待
douyin-mcp-local publish start \
  --account-id creator_main \
  --video /path/to/demo.mp4 \
  --title "演示视频" \
  --cdp-endpoint http://127.0.0.1:9222 \
  --no-wait

# 查询持久化任务状态、阶段历史、人工介入指引与脱敏诊断包路径
douyin-mcp-local publish status --job-id <job_id>

# 人工完成扫码登录或滑块验证后，恢复处于 needs_intervention 的任务
douyin-mcp-local publish resume --job-id <job_id>

# 取消处于可取消状态的任务（拒绝取消 publishing / published 状态）
douyin-mcp-local publish cancel --job-id <job_id>
```

> 传入 `--read-only` 会拒绝 `publish start`、`publish resume` 与 `publish cancel`，但仍允许执行只读的 `publish status`。

---

## 本地测试指南

完整的分步指南（包含 `mock-douyin-open-cli` 辅助环境变量与端到端工具检查清单）请参阅 [`docs/LOCAL_TESTING.zh-CN.md`](docs/LOCAL_TESTING.zh-CN.md)。

> 以下出现的 `demo-*` Token 均为非生产演示占位符。

### 模式 1：离线测试（`mock-douyin-open-cli` + 本地 `douyin-mcp-cloud`）

使用演示 Token 启动 `douyin-mcp-cloud` 并验证 `/health`：

**Windows (PowerShell)：**
```powershell
$env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
# 在另一个终端中执行：
Invoke-RestMethod -Uri "http://127.0.0.1:8787/health"
```

**macOS / Linux (Bash)：**
```bash
DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
  cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
# 在另一个终端中执行：
curl -fsS http://127.0.0.1:8787/health
```

使用 `mock-douyin-open-cli` 启动 `douyin-mcp-local`（配合 `--cli-path`、`--profile`、`--no-browser`）：

**Windows (PowerShell)：**
```powershell
cargo build --workspace
.\target\debug\douyin-mcp-local.exe `
  --cli-path .\target\debug\mock-douyin-open-cli.exe `
  --profile offline-demo `
  --no-browser `
  --cloud-url http://127.0.0.1:8787/mcp `
  --cloud-token demo-pro-key
```

**macOS / Linux (Bash)：**
```bash
cargo build --workspace
./target/debug/douyin-mcp-local \
  --cli-path ./target/debug/mock-douyin-open-cli \
  --profile offline-demo \
  --no-browser \
  --cloud-url http://127.0.0.1:8787/mcp \
  --cloud-token demo-pro-key
```

### 模式 2：纯本地测试（真实 `douyin-open-cli >= 1.0.12`，无云端）

省略 `DOUYIN_PRO_URL` / `--cloud-url` 与 `DOUYIN_PRO_TOKEN` / `--cloud-token`：

**Windows (PowerShell)：**
```powershell
douyin-open-cli --version
.\target\debug\douyin-mcp-local.exe --read-only
```

**macOS / Linux (Bash)：**
```bash
douyin-open-cli --version
./target/debug/douyin-mcp-local --read-only
```

- **凭据存储**：省略 `--profile` 时使用操作系统原生加密凭据存储（`credential_storage: "os_native_encrypted_store"`）。传入 `--profile <name>` 则切换至 `DOUYIN_OPEN_CLI_AUTH_DIR`（`credential_storage: "profile_auth_dir"`），并在 `douyin_status` 中提示明文存储警告。
- **只读模式**：`--read-only` 会隐藏并拒绝 `douyin_auth_logout` 与 `douyin_write_action`。
- **`1.0.12` 仅查自己作品的 `video text`**：通过 `douyin_video_text` / `douyin_video_breakdown` 查询他人作品时，官方 CLI 会返回 `err_no = 28001007`（`只能查自己的视频`），本地将其映射为 `transcript_status: "restricted"`。

### 模式 3：完整联邦测试（真实 `douyin-open-cli 1.0.12` + `douyin-mcp-cloud`）

启动 `douyin-mcp-cloud`（本地运行或在 VPS 上配合 `--bind 0.0.0.0:8787 --allowed-hosts mcp.example.com`），然后通过 MCP 客户端或 MCP Inspector 启动 `douyin-mcp-local`：

**Windows (PowerShell — MCP Inspector)：**
```powershell
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --no-browser
```

**macOS / Linux (Bash — MCP Inspector)：**
```bash
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --no-browser
```

---

## MCP 客户端配置示例

> 详细的图文级接入步骤、Windows 路径转义说明、MCP Inspector 校验与六大实战场景用法，请参阅 [`docs/USAGE_GUIDE.zh-CN.md`](docs/USAGE_GUIDE.zh-CN.md)（[English](docs/USAGE_GUIDE.md)）。

### Claude Desktop（`claude_desktop_config.json`）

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

### Cursor（`.cursor/mcp.json`）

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

### Cherry Studio（MCP JSON）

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

## MCP Tools、Resources 与 Prompts 参考

### 本地工具（`douyin-mcp-local` — 16 个工具）

| 工具名 | 主要输入参数 | 行为与说明 |
| :--- | :--- | :--- |
| `douyin_status` | *（无）* | 返回 `cli_version`、`cli_path`、`cli_source`、`read_only`、`profile`、`credential_storage`（`os_native_encrypted_store` \| `profile_auth_dir`）、`profile_warning`、`capabilities`、`auth` 与 `federation`。 |
| `douyin_auth_login` | *（无）* | 启动双通道扫码登录：返回 MCP `ImageContent` 二维码 PNG + 临时本地网页 `http://127.0.0.1:<port>/login/<nonce>` + 官方 CLI 文档链接。 |
| `douyin_auth_complete` | *（无）* | 在共享认证互斥锁下轮询一次待完成登录状态；登录完成后自动关闭临时二维码 HTTP 服务。 |
| `douyin_auth_logout` | *（无）* | 退出本地登录态。启用 `--read-only` 时隐藏并拒绝调用。 |
| `douyin_video_list` | `min_time?`, `max_time?`, `cursor?`, `count?`（`1-30`） | 将 ISO-8601 或 Unix 秒时间戳转换为毫秒；未传 `max_time` 时自动将 `cursor` 转发为 `--max-time`。 |
| `douyin_video_text` | `item_id` *（必填）* | 执行 `video text --video-id <item_id>`。将 `err_no=28001007` 映射为 `transcript_status: "restricted"` 或 `"missing"`，同时保留 `err_no`、`err_msg`、`log_id`。 |
| `douyin_user_favorites` | `min_time?`, `max_time?`, `cursor?`, `count?`（`1-30`） | 将 ISO-8601 或 Unix 秒时间戳转换为微秒；将 `cursor` 转发为 `--max-time`；返回 `filtered_count` 与 `filtered_reasons`。 |
| `douyin_resolve_share_link` | `input` *（必填）* | 从分享口令文案 / 短链（`v.douyin.com/...`）/ 规范链接 / `item_id` 中提取视频 ID，通过禁止自动跳转的 HTTP HEAD（`Policy::none()`）解析短链。 |
| `douyin_video_breakdown` | `input` *（必填）* | 解析 `input`，调用 `video text --video-id`，剥离画面链接保留纯净口播 `spoken_text` 与 `frame_urls`，并计算 `effective_char_count`。 |
| `douyin_snapshot_capture` | `cursor?`, `count?`（`1-30`） | 将脱敏的视频互动数据快照持久化到 `<data-dir>/snapshots/`。 |
| `douyin_snapshot_diff` | `baseline_snapshot_id?`, `current_snapshot_id?` | 对比两期快照（默认对比上一期与最新一期），输出单作品互动增量、`new_video_count` 与 `surging_video_count`。 |
| `douyin_write_action` | `command`（`["publish", "create"]`）, `payload`, `mode?`（`"preview"` \| `"execute"`）, `confirm_token?` | 双阶段 WriteGuard：`mode="preview"` 执行 `--dry-run` 并签发绑定 `(profile, command, payload)` SHA-256 的 5 分钟一次性 `wct_*` `confirm_token`；`mode="execute"` 消费令牌并执行一次 `--yes`（超时或结果不确定时绝不自动重试）。当开启 `--read-only` 或 `supports_write_commands` 为 `false` 时隐藏。 |
| `douyin_publish_video` | `video_path` *（必填）*, `title` *（必填）*, `caption?`, `hashtags?`, `visibility?`（`"public"` \| `"friends"` \| `"private"`）, `account_id?`（`"default"`）, `idempotency_key?`, `cdp_endpoint?` | 提交自托管浏览器异步视频发布任务（ADR-0001）。立即返回 `job_id`、`idempotency_key` 与初始状态，自动基于幂等键去重防重发。启用 `--read-only` 时隐藏并拒绝调用。 |
| `douyin_publish_status` | `job_id` *（必填）* | 只读查询持久化任务状态、状态迁移历史、`intervention_guidance`（人工介入指引）、脱敏诊断包路径与可选非阻塞 `douyin-open-cli` 回查结果。`--read-only` 模式下仍可用。 |
| `douyin_publish_resume` | `job_id` *（必填）* | 恢复处于 `needs_intervention` 的发布任务（如人工完成扫码登录或风控验证后）。若处于不确定发布后状态（`publishing` / `verifying`），先核查 `/creator-micro/content/manage` 绝不盲目二次点击「发布」。启用 `--read-only` 时隐藏并拒绝调用。 |
| `douyin_publish_cancel` | `job_id` *（必填）* | 取消处于可取消状态（`pending`..`checking`、`needs_intervention`）的任务；严格拒绝取消 `publishing`、`published`、`failed` 与 `cancelled` 状态。启用 `--read-only` 时隐藏并拒绝调用。 |

### 云端联邦工具（`douyin-mcp-cloud` — 4 个工具）

| 工具名 | 主要输入参数 | 行为与说明 |
| :--- | :--- | :--- |
| `pro_list_skills` | `tier_filter?`（`"free"` \| `"pro"` \| `"enterprise"`） | 列出 Skill 元数据（含 `accessible`、`tier`）与当前配额状态，绝不一次性返回全部 SOP 正文。 |
| `pro_load_skill` | `skill_id` *（必填）* | 返回指定 Skill 的完整 SOP Markdown 与核对清单；校验订阅等级并扣减单会话/单 Token 配额。 |
| `pro_get_custom_plan` | `niche` *（必填）*, `goal` *（必填）*, `account_summary?`, `horizon_days?` | 基于脱敏指标生成结构化多阶段执行计划（`horizon_days` 默认 `14` 天）。 |
| `pro_analyze_breakdown` | `transcript_text` *（必填）*, `title?`, `stats?`, `niche?` | 生成确定性的五步爆款拆解、`hook_score`、`reusable_opening_hooks` 与 `cta_templates`。 |

### MCP Prompts（`douyin-mcp-cloud` 提供 4 个，由 `douyin-mcp-local` 联邦透传）

4 个云端 Skill 同时通过 `prompts/list` 与 `prompts/get` 暴露（支持可选 `topic` 参数，同样校验订阅等级与配额）：

| Prompt 名称 | 所需订阅等级 | 说明 |
| :--- | :--- | :--- |
| `viral_breakdown_sop` | `free` | 爆款视频五步拆解 SOP（钩子、留存、价值密度、评论区 CTA）。 |
| `account_review_sop` | `pro` | 结合周期快照增量的账号复盘与涨粉诊断 SOP。 |
| `favorites_curation_sop` | `pro` | 公开收藏夹高互动灵感样本萃取 SOP（感知 `filtered_count`）。 |
| `enterprise_matrix_sop` | `enterprise` | 多号矩阵协同、AB 钩子测试与 WriteGuard 合规发布 SOP。 |

### MCP Resources（`douyin-mcp-local` — 2 个资源）

| URI | MIME 类型 | 内容 |
| :--- | :--- | :--- |
| `douyin://capabilities` | `application/json` | 探测得到的 `douyin-open-cli` `CapabilityMatrix`、`cli_source`、`profile`、`profile_warning`、`read_only` 与 `federation` 状态。 |
| `douyin://snapshots/latest` | `application/json` | 本地最新采集的 `SnapshotMeta` 摘要（`available`、`latest`）。 |

---

## 验证与协议说明

### 自动化工作区验证

运行代码格式化检查、Lint 检查、单元测试以及 stdio + Streamable HTTP 端到端集成测试：

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### 已验证的 `douyin-open-cli 1.0.12` 协议细节

- **双层信封 OpenAPI JSON**：OpenAPI 响应在外层信封内包裹业务状态与数据（`{ "ok": true|false, "data": { "err_no": 0, "err_msg": "...", "log_id": "...", "data": { ... } }, "meta": { "schema_version": "1" } }`）。`auth status` 返回 `data.logged_in`、`data.credential_status`、`data.missing_scopes`、`data.reauthorization_required` 与 `data.requested_scopes`。
- **通过 `Cursor` -> `--max-time` 分页与 `--count` 范围 `1-30`**：`video list` 和 `user favorites` 均不接受 `--cursor` 参数。二者均接受 `1..=30` 的 `--count` 并返回数值型 `Cursor`；翻页时需将 `Cursor` 传入 `--max-time`（`video list` 为毫秒，`user favorites` 为微秒），显式传入的 `max_time` 优先级更高。被过滤条目通过 `FilterReason`（`filtered_reasons` 映射 + `filtered_count`）上报，且列表条目使用嵌套结构 `ItemInfo.{BaseInfo, ShareInfo, StatisticsInfo}`。
- **`video text --video-id` 与 `1.0.12` 仅限本人视频约束**：口播文案查询调用的是 `douyin-open-cli video text --video-id <id>`（而非 `--item-id`）。在 `1.0.12` 中，`video text` 仅限查询当前登录账号自己的视频：查询他人作品会返回 `ok: false` 且 `data.err_no=28001007`、`data.err_msg="只能查自己的视频"`，本地将其映射为 `transcript_status: "restricted"`（不可用视频映射为 `transcript_status: "missing"`），并完整保留 `err_no`、`err_msg` 与 `log_id`。

### 真实 `douyin-open-cli` 实机联调步骤

1. 安装官方 `douyin-open-cli`（`>= 1.0.12`），并确认 `douyin-open-cli --version` 正常返回。
2. 按需在本地或 VPS 启动 `douyin-mcp-cloud`，并在环境中配置 `DOUYIN_PRO_URL` / `DOUYIN_PRO_TOKEN`。
3. 在 MCP 客户端（或 MCP Inspector）中配置 `douyin-mcp-local`（若 CLI 已位于 `PATH` 或系统默认安装路径，可省略 `--cli-path`）。
4. 按顺序执行完整业务主流程：
   1. 调用 `douyin_status` —— 确认探测到的 `cli_version`、`credential_storage`（未传 `--profile` 时为 `"os_native_encrypted_store"`）以及 `federation.connected`。
   2. 调用 `douyin_auth_login` —— 扫描返回的 MCP `ImageContent` 二维码图片或打开临时 `http://127.0.0.1:<port>/login/<nonce>` 网页，随后调用 `douyin_auth_complete` 完成登录并确认临时服务关闭。
   3. 调用 `douyin_video_list`（传入 ISO-8601 或 Unix 秒格式的 `min_time` / `max_time`、`count` 取 `1-30`，并用 `cursor` 翻页为 `--max-time`）与 `douyin_user_favorites`（核对 `filtered_reasons` 与 `filtered_count`）。
   4. 调用 `douyin_video_breakdown`（`input`）或 `douyin_video_text`（`item_id`），传入抖音分享文案或 `item_id` 提取纯净 `spoken_text`、`frame_urls` 与 `effective_char_count`（或在 `1.0.12` 中确认他人视频返回 `transcript_status: "restricted"`）。
   5. 调用 `douyin_snapshot_capture`，间隔一段时间后再次采集并调用 `douyin_snapshot_diff` 查看互动数据变化。
   6. 依次调用 `pro_list_skills` -> `pro_load_skill` -> `pro_analyze_breakdown`（传入脱敏 `transcript_text`）/ `pro_get_custom_plan`（传入 `niche`、`goal`），全程仅向云端发送脱敏指标与纯净口播文本。
