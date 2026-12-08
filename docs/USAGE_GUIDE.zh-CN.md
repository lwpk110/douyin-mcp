# douyin-mcp 使用指南与实战手册

[English](USAGE_GUIDE.md) | 简体中文

本指南面向已经安装或准备上手 `douyin-mcp` 的创作者、运营人员与 MCP 用户，完整覆盖**环境准备与极简启动**、**主流 MCP 客户端（Claude Desktop / Cursor / Cherry Studio / MCP Inspector）接入配置**、**六大抖音实战操作场景**以及**日常避坑与隐私边界**。

> **安全提示**：本文档中所有出现的 `demo-pro-key`、`demo-free-key` 等均为非生产演示占位符。切勿在配置文件或仓库中提交或泄露真实 Bearer Token 或个人凭据。

---

## 目录

1. [快速开始（Quickstart）](#快速开始quickstart)
2. [如何接入这款工具（客户端接入指南）](#如何接入这款工具客户端接入指南)
3. [六大抖音实战操作场景](#六大抖音实战操作场景)
4. [自托管浏览器视频发布](#自托管浏览器视频发布)
5. [日常避坑与隐私边界](#日常避坑与隐私边界)

---

## 快速开始（Quickstart）

### 1. 环境准备

- **`douyin-open-cli >= 1.0.12`**（真实抖音账号实机调用必需；仅体验离线 Mock 模式时可跳过）
  - 验证命令：`douyin-open-cli --version`
  - 默认自动探测顺序：`--cli-path` -> `DOUYIN_OPEN_CLI_BIN` -> `PATH` -> 系统默认路径（Windows 为 `%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe`，macOS/Linux 为 `~/.local/bin/douyin-open-cli`）。
- **Rust `1.88.0+`**（可选，仅在从源码编译时需要；纯 Rust `rustls` + `ring`，零 C/CGO/OpenSSL/CMake 依赖）
- **Node.js（`npx`）**（可选，仅在使用 MCP Inspector 交互式调试时需要）

如需从源码构建工作区二进制文件（输出至 `target/debug/`）：

```bash
git clone https://github.com/lwpk110/douyin-mcp.git
cd douyin-mcp
cargo build --workspace
```

构建后将生成三个可执行文件：`douyin-mcp-local`、`douyin-mcp-cloud` 与 `mock-douyin-open-cli`。

### 2. 极简两步启动

> **重要提醒**：`douyin-mcp-local` 使用 **stdio MCP JSON-RPC**（`stdin`/`stdout`）与客户端通信，运行日志输出至 `stderr`。请通过 MCP 客户端或 MCP Inspector 启动，不要在裸终端里直接手动键入命令。

#### 模式 A：纯本地模式（真实 `douyin-open-cli`，无需云端）

适合只想在本地安全查看个人数据、采集快照和拆解口播的用户。省略 `--cloud-url` / `--cloud-token` 时，联邦云端优雅降级为未连接（`federation.connected: false`），12 个本地工具与 2 个本地资源仍 100% 可用。

1. 确认官方 CLI 可用：
   ```bash
   douyin-open-cli --version
   ```
2. 以推荐的只读安全参数挂载到客户端或用 MCP Inspector 调试：
   - **Windows (PowerShell)**：
     ```powershell
     npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only --no-browser
     ```
   - **macOS / Linux (Bash)**：
     ```bash
     npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only --no-browser
     ```

#### 模式 B：本地 + 云端联邦模式（真实 `douyin-open-cli` + `douyin-mcp-cloud`）

适合需要同时使用 `pro_*` 云端分析工具、14 天增长计划和 4 个 SOP Prompts 的用户。

1. **终端 1 — 启动 `douyin-mcp-cloud`（或连接已有远程云端 HTTPS `/mcp` 地址）：**
   - **Windows (PowerShell)**：
     ```powershell
     $env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free"
     cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
   - **macOS / Linux (Bash)**：
     ```bash
     DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free" \
       cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
2. **终端 2 — 带上 `DOUYIN_PRO_URL` 与 `DOUYIN_PRO_TOKEN` 启动 `douyin-mcp-local`：**
   - **Windows (PowerShell)**：
     ```powershell
     $env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
     $env:DOUYIN_PRO_TOKEN = "demo-pro-key"
     npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only --no-browser
     ```
   - **macOS / Linux (Bash)**：
     ```bash
     DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
     DOUYIN_PRO_TOKEN="demo-pro-key" \
     npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only --no-browser
     ```

#### 模式 C：离线 Mock 模式（无需安装 `douyin-open-cli` 与真实账号）

适合快速体验完整工具链、测试客户端接入或离线开发验证。

1. **终端 1 — 启动本地 `douyin-mcp-cloud`：**
   - **Windows (PowerShell)**：
     ```powershell
     $env:DOUYIN_CLOUD_TOKENS = "demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise"
     cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
   - **macOS / Linux (Bash)**：
     ```bash
     DOUYIN_CLOUD_TOKENS="demo-pro-key:pro,demo-free-key:free,demo-ent-key:enterprise" \
       cargo run -p douyin-mcp-cloud -- --bind 127.0.0.1:8787
     ```
2. **终端 2 — 使用 `mock-douyin-open-cli` 启动 `douyin-mcp-local`：**
   - **Windows (PowerShell)**：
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
   - **macOS / Linux (Bash)**：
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

> 更多开发调试参数与环境变量说明，请参阅 [`docs/LOCAL_TESTING.zh-CN.md`](LOCAL_TESTING.zh-CN.md)。

---

## 如何接入这款工具（客户端接入指南）

### 推荐参数与环境变量速查

| 参数 / 环境变量 | 建议用法 | 说明 |
| :--- | :--- | :--- |
| `--read-only` | **日常分析强烈推荐开启** | 隐藏并拒绝所有写工具（`douyin_auth_logout`、`douyin_write_action`、`douyin_publish_video`、`douyin_publish_resume`、`douyin_publish_cancel`），保留只读 `douyin_publish_status`。仅在需要发布或退出登录时移除。 |
| `--no-browser` | **推荐开启** | 调用 `douyin_auth_login` 时不自动弹出系统默认浏览器，直接通过聊天中的二维码图片或临时 `http://127.0.0.1:<port>/login/<nonce>` 链接完成扫码。 |
| 省略 `--profile`（`DOUYIN_PROFILE`） | **单账号日常使用强烈推荐省略** | 默认使用操作系统原生加密凭据存储（`os_native_encrypted_store`）。仅在需要多账号隔离或离线 Mock 时传入 `--profile <name>`（会切换为目录存储 `profile_auth_dir` 并提示明文告警）。 |
| `DOUYIN_OPEN_CLI_BIN`（或 `--cli-path`） | CLI 不在默认路径时填写 | 显式指向 `douyin-open-cli` 可执行文件绝对路径。GUI 客户端（如 Claude Desktop / Cherry Studio）通常不继承 shell `PATH`，建议直接填绝对路径。 |
| `DOUYIN_PRO_URL`（或 `--cloud-url`） | 需要云端分析能力时填写 | 远程或本地 `douyin-mcp-cloud` 的 `/mcp` 地址（如 `http://127.0.0.1:8787/mcp` 或 `https://mcp.example.com/mcp`）。省略则自动以纯本地模式运行。 |
| `DOUYIN_PRO_TOKEN`（或 `--cloud-token`） | 与 `DOUYIN_PRO_URL` 配对填写 | 云端订阅 Bearer Token（本地调试可用 `demo-pro-key`）。 |

> **Windows JSON 路径转义提示**：在所有 JSON 配置文件中，Windows 反斜杠必须双写为 `\\`，例如：
> `"C:\\Users\\<you>\\douyin-mcp\\target\\debug\\douyin-mcp-local.exe"`，不可写成单反斜杠 `C:\Users\...`（会导致 JSON 解析报错）。

---

### 1. Claude Desktop

配置文件路径：
- **Windows**：`%APPDATA%\Claude\claude_desktop_config.json`
- **macOS**：`~/Library/Application Support/Claude/claude_desktop_config.json`

**操作步骤：**
1. 打开上述 `claude_desktop_config.json`（不存在则新建）。
2. 写入下方配置（以下以 Windows 联邦 + 只读安全模式为例；macOS/Linux 请替换为 POSIX 路径并去掉 `.exe`）：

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

*(若只用纯本地模式，删除 `env` 中的 `DOUYIN_PRO_URL` 和 `DOUYIN_PRO_TOKEN` 即可。)*

3. **完全退出并重启 Claude Desktop**。
4. **验证方法**：点击输入框右侧工具图标（或询问 Claude：“帮我调用 `douyin_status` 检查连接状态”），确认工具列表包含 `douyin_*`（及联邦开启时的 `pro_*`）且 `douyin_status` 返回 `cli_version` 与 `credential_storage: "os_native_encrypted_store"`。

---

### 2. Cursor

配置文件路径：
- **项目级**：项目根目录 `.cursor/mcp.json`
- **全局级**：`~/.cursor/mcp.json`（Windows 为 `%USERPROFILE%\.cursor\mcp.json`）

**操作步骤：**
1. 创建或编辑 `.cursor/mcp.json`（以下示例展示 Windows 路径转义与完整环境变量）：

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

2. 打开 **Cursor Settings -> Tools & MCP**，确认 `douyin-mcp` 旁出现绿色圆点（如未刷新可点击右上角 Reload）。
3. **验证方法**：在 Agent 模式下发送 `请读取 douyin://capabilities 资源并调用 douyin_status`，核对 `capabilities` 与 `federation.connected` 状态。

---

### 3. Cherry Studio

Cherry Studio 支持通过 JSON 导入 stdio MCP 服务器（要求显式包含 `"type": "stdio"`）。

**操作步骤：**
1. 打开 **Cherry Studio -> 设置 -> MCP 服务器 -> 添加服务器 -> 快速创建 / 编辑 JSON**。
2. 粘贴以下配置（macOS / Linux 示例，Windows 请按上文双反斜杠格式填写 `.exe` 路径）：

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

3. 保存并开启该 MCP 开关。
4. **验证方法**：在 Cherry Studio 的 MCP 工具详情面板中查看已注册工具列表，并在对话中勾选启用 `douyin-mcp` 后调用 `douyin_status`；如使用扫码登录，Cherry Studio 支持直接渲染 `douyin_auth_login` 返回的 `ImageContent` 二维码图片，也可点击返回的 `qr_url` 在本地浏览器扫码。

---

### 4. MCP Inspector（调试与排障首选）

当某个客户端连不上，或者你想直观查看每个工具的原始 JSON 入参与返回结构时，推荐使用官方 MCP Inspector：

**Windows (PowerShell)：**
```powershell
$env:DOUYIN_OPEN_CLI_BIN = "C:\Users\<you>\AppData\Local\douyin-open-cli\bin\douyin-open-cli.exe"
$env:DOUYIN_PRO_URL = "http://127.0.0.1:8787/mcp"
$env:DOUYIN_PRO_TOKEN = "demo-pro-key"
npx @modelcontextprotocol/inspector .\target\debug\douyin-mcp-local.exe --read-only --no-browser
```

**macOS / Linux (Bash)：**
```bash
DOUYIN_OPEN_CLI_BIN="$HOME/.local/bin/douyin-open-cli" \
DOUYIN_PRO_URL="http://127.0.0.1:8787/mcp" \
DOUYIN_PRO_TOKEN="demo-pro-key" \
npx @modelcontextprotocol/inspector ./target/debug/douyin-mcp-local --read-only --no-browser
```

**验证清单（Inspector 界面中依次检查）：**
1. 点击 **Connect** 后，**Tools** 标签应列出 11 个（`--read-only` 下隐藏所有写工具，保留只读 `douyin_publish_status`）或 16 个本地工具；若云端连通，额外显示 4 个 `pro_*` 工具。
2. **Resources** 标签应包含 `douyin://capabilities` 与 `douyin://snapshots/latest`。
3. **Prompts** 标签（云端连通时）应包含 `viral_breakdown_sop`、`account_review_sop`、`favorites_curation_sop`、`enterprise_matrix_sop`。
4. 在 **Tools** 中运行 `douyin_status`（无参），检查 `federation.connected`、`credential_storage` 与 `capabilities` 是否符合预期。

---

## 六大抖音实战操作场景

以下每个场景均提供可直接复制给 AI 的**自然语言 Prompt 示例**、**底层 MCP 调用链路**与**预期输出字段说明**。

---

### 场景 1：首次配置自检与双通道扫码登录

**适用时机**：刚接入 MCP 客户端、更换环境、或授权过期需要重新扫码时。

**自然语言 Prompt 示例：**
> “先帮我检查一下抖音 MCP 当前环境、授权存储方式和云端连接状态；如果还没登录，请发起抖音扫码登录，等我扫完后再帮我确认登录结果。”

**底层工具链路：**
1. `douyin_status`（或读取资源 `douyin://capabilities`）
2. `douyin_auth_login`
3. 用户用抖音 App 扫码后调用 `douyin_auth_complete`
4. *(可选)* 需要切换账号或清理会话时（未开启 `--read-only`）：`douyin_auth_logout`

**预期输出与关键行为：**
- `douyin_status` 返回：
  - `cli_version`（如 `"1.0.12"`）、`cli_source`（如 `"PATH"` / `"env:DOUYIN_OPEN_CLI_BIN"` / `"os-default"`）
  - `credential_storage`：未传 `--profile` 时为 `"os_native_encrypted_store"`；传入 `--profile` 时为 `"profile_auth_dir"` 且附带 `profile_warning`
  - `read_only`、`capabilities`（各子命令探测布尔值与 `discovered_commands`）
  - `auth`（`authenticated`、`status`、`credential_status`、`missing_scopes`、`reauthorization_required`）
  - `federation`（`enabled`、`connected`、`remote_tool_count`、`remote_prompt_count`）
- `douyin_auth_login` 启动**双通道扫码**：
  - 返回 `ImageContent`（`image/png` 二维码，支持图片渲染的客户端会直接显示二维码）
  - 同时返回 JSON 元数据：`qr_url`（临时本地网页 `http://127.0.0.1:<port>/login/<nonce>`）、`qr_image_path`、`expires_at`、`official_guide_url`
- `douyin_auth_complete` 在共享互斥锁（`poll_lock`）下安全轮询一次状态；当返回 `authenticated: true`（或 `status: "success"`）时，自动关闭临时二维码 HTTP 服务。

---

### 场景 2：复盘个人作品与爆款口播五步拆解

**适用时机**：筛选自己近期数据表现最好的作品，剥离画面链接提取纯净口播稿，进行结构化爆款拆解并提炼可复拍开头钩子。

**自然语言 Prompt 示例：**
> “拉取我最近发布的 10 条抖音作品，挑出点赞/收藏表现最好的一条，提取它的纯净口播文案并加载爆款拆解 SOP，帮我做一次五步爆款拆解，顺便给我 3 条可直接复用的开头钩子。”

**底层工具链路：**
1. `douyin_video_list`（参数：`count: 10`，可选 `min_time` / `max_time` / `cursor`）
2. `douyin_video_breakdown`（参数：`input: "<aweme_id 或分享链接>"`）
3. `pro_load_skill`（参数：`skill_id: "viral_breakdown_sop"`，或通过 MCP Prompt `viral_breakdown_sop` 获取）
4. `pro_analyze_breakdown`（参数：`transcript_text: "<spoken_text>"`, `title?`, `stats?`, `niche?`）

**预期输出与关键行为：**
- `douyin_video_list` 返回 `items`（含 `aweme_id`、`desc`、`create_time`、`share_url`、`stats`）、`cursor`、`has_more`、`filtered_count`。
- `douyin_video_breakdown` 自动完成链接解析 -> 调用 `video text --video-id` -> 剥离内嵌画面链接：
  - `transcript_status`: `"available"`
  - `spoken_text`: 清洗后的纯口播文本（已去除视频帧/截图 URL）
  - `frame_urls`: 提取出的画面截图 URL 列表
  - `effective_char_count`: 口播有效字数
- `pro_analyze_breakdown` 仅接收脱敏后的 `transcript_text`、标题与公开互动计数，输出：
  - `effective_char_count`、`estimated_duration_seconds`、`hook_score`、`engagement_signals`
  - `five_step_breakdown`（5 个结构化步骤：`step_number`、`stage`、`observation`、`why_it_works`、`replication_tip`）
  - `reusable_opening_hooks`（可直接改写复拍的开头钩子）与 `cta_templates`（评论区引导模板）

---

### 场景 3：定期快照采集与涨粉/互动增量追踪

**适用时机**：发完新视频后每隔几小时或每周复盘，追踪每条作品的点赞/评论/转发/收藏真实增量，识别“正在飙升”的潜力爆款。

**自然语言 Prompt 示例：**
> “先帮我采集一期当前账号作品数据快照；然后对比上一期快照，找出最近新增作品数、正在飙升的作品以及各作品的赞评藏转增量。”

**底层工具链路：**
1. `douyin_snapshot_capture`（参数：`count: 20`，可选 `cursor`）
2. *(可选)* 读取资源 `douyin://snapshots/latest` 查看最新快照汇总元数据
3. 间隔一段时间后再次调用 `douyin_snapshot_capture`
4. `douyin_snapshot_diff`（参数可选：`baseline_snapshot_id`、`current_snapshot_id`，省略时默认对比“上一期 vs 最新一期”）
5. *(可选，Pro 等级)* 结合 `pro_load_skill(skill_id: "account_review_sop")` 进行涨粉诊断

**预期输出与关键行为：**
- `douyin_snapshot_capture` 将脱敏作品统计持久化到本地 `<data-dir>/snapshots/`，返回 `snapshot_id`、`captured_at`、`video_count`、`videos`（绝不写入任何 Token 或凭据）。
- `douyin://snapshots/latest` 返回 `{ "available": true, "latest": { snapshot_id, captured_at, video_count, total_digg, total_comment, total_share, total_collect } }`。
- `douyin_snapshot_diff` 返回：
  - 汇总增量：`new_video_count`、`surging_video_count`、`total_digg_delta`、`total_comment_delta`、`total_share_delta`、`total_collect_delta`
  - 单作品明细 `deltas`：包含 `aweme_id`、`desc`、`is_new`、`is_surging`、`digg_delta`、`comment_delta`、`share_delta`、`collect_delta` 与 `current_stats`

---

### 场景 4：收藏夹灵感萃取与 `1.0.12` 仅限本人视频边界

**适用时机**：从个人公开收藏夹挖掘高互动对标选题，或解析他人分享口令链接，并正确处理 `douyin-open-cli 1.0.12` 的“仅查自己视频”接口限制。

**自然语言 Prompt 示例：**
> “拉取我收藏夹里最近 15 条视频，统计有没有被过滤掉的失效视频；尝试解析我收藏里一条对标链接的口播文案，如果遇到官方 CLI 权限限制，请结合收藏夹萃取 SOP 和我的垂类帮我转化成可复拍选题计划。”

**底层工具链路：**
1. `douyin_user_favorites`（参数：`count: 15`，可选 `min_time` / `max_time` / `cursor`）
2. `douyin_resolve_share_link`（参数：`input: "<抖音分享口令文案 或 v.douyin.com 短链>"`）
3. `douyin_video_breakdown`（参数：`input`）或 `douyin_video_text`（参数：`item_id`）
4. 遇到他人作品返回 `transcript_status: "restricted"`（`err_no: 28001007`）时，调用：
   - MCP Prompt `favorites_curation_sop`（或 `pro_load_skill(skill_id: "favorites_curation_sop")`，`pro` 等级）
   - `pro_get_custom_plan`（基于收藏夹高赞/高藏标题、话题标签与自身账号脱敏数据生成改写选题）

**预期输出与关键行为：**
- `douyin_user_favorites` 自动将时间转换为微秒传给 CLI，并在返回中明确报告 `filtered_count`（被平台过滤/失效数量）及 `filtered_reasons` 映射。
- `douyin_resolve_share_link` 使用禁用自动重定向的 HTTP HEAD（`Policy::none()`）安全提取规范 `item_id` 与 `resolution_method`。
- **`douyin-open-cli 1.0.12` 仅查自己作品边界**：
  - 当通过 `douyin_video_text` / `douyin_video_breakdown` 查询**他人作品**时，官方 CLI 会返回 `err_no: 28001007`（`err_msg: "只能查自己的视频"`），本地服务会将其精确映射为 `transcript_status: "restricted"`（若作品不存在/不可用则映射为 `"missing"`），同时完整保留 `err_no`、`err_msg` 与 `log_id`。
  - 此时 AI 不应反复重试抓取他人字幕，而应根据 `favorites_curation_sop` 提示，利用公开收藏列表中的 `desc`（标题文案）、`stats`（高收藏/高转发样本）与 `filtered_count` 筛除无效样本，结合 `pro_get_custom_plan` 转化为适配自己人设的原创翻拍选题。

---

### 场景 5：生成 14 天账号增长执行计划

**适用时机**：确定新周期运营方向、结合近期脱敏账号均值制定分阶段更新节奏与 KPI。

**自然语言 Prompt 示例：**
> “我的赛道是‘AI效率工具’，未来 14 天的核心目标是‘提升完播率与收藏转化’。请根据我最近 12 条视频的平均互动数据（均赞 420、均评 38、均转发 65、均收藏 190，高频主题为工作流拆解和效率神器测评），调用云端规划工具生成一份 14 天执行计划。”

**底层工具链路：**
1. *(可选)* 先调用 `douyin_video_list` 或 `douyin_snapshot_capture` 在本地汇总脱敏均值
2. `pro_get_custom_plan`：
   - `niche`: `"AI效率工具"`
   - `goal`: `"提升完播率与收藏转化"`
   - `horizon_days`: `14`（省略时默认 `14`）
   - `account_summary`（可选 `SanitizedAccountSummary`）：`{ video_count, avg_digg_count, avg_comment_count, avg_share_count, avg_collect_count, top_themes }`

**预期输出与关键行为：**
- 返回结构化 `CustomPlanResponse`：
  - `subscriber_tier`、`niche`、`goal`、`horizon_days`
  - `positioning_angle`（差异化账号定位切入点）
  - `baseline_diagnosis`（基于均赞/均藏/均转的基线诊断结论）
  - `phases`（分阶段执行计划，每阶段含 `phase_name`、`day_range`、`focus`、`cadence`、`deliverables`、`target_kpis`）
  - `hook_formulas`（定制开头公式）与 `next_actions`（立即可执行的下一步清单）

---

### 场景 6：受保护的写操作（Preview -> Confirm Token -> Execute）

**适用时机**：仅当你明确需要通过 `douyin-open-cli` 执行投稿/创建发布（`publish create`）时使用。

**前置条件**：
1. 启动 `douyin-mcp-local` 时**不能**传入 `--read-only`。
2. 当前安装的 `douyin-open-cli` 探测结果显示 `capabilities.supports_write_commands == true` 且 `discovered_commands` 包含 `"publish create"`（否则该工具会自动从工具列表隐藏）。

**自然语言 Prompt 示例：**
> “先帮我预演一条测试发布草稿（不要真正提交），把 `--dry-run` 预览结果和确认令牌发给我；等我明确回复‘确认执行’后，再正式执行一次。”

**底层工具链路（双阶段 WriteGuard）：**
1. **阶段 1 — 预演（Preview）**：
   - 调用 `douyin_write_action`：
     - `command`: `["publish", "create"]`
     - `payload`: `{ ... }`（由本地以无 BOM UTF-8 写入临时 `--data @FILE`）
     - `mode`: `"preview"`（默认值，内部执行 `--dry-run`）
   - 返回：`status: "preview"`、`executed: false`、`confirm_token: "wct_..."`、`expires_in_seconds: 300`（5 分钟有效期）、`arg_hash`（与 `(profile, command, payload)` 绑定的 SHA-256 摘要）。
2. **阶段 2 — 人工确认后执行（Execute）**：
   - 用户人工确认后，使用**完全一致**的 `command`、`payload` 与上一步签发的 `confirm_token` 调用：
     - `mode`: `"execute"`（内部消费一次性 `confirm_token` 并执行一次 `--yes`）
   - 返回：`status`、`executed`、`result`、`log_id`（以及异常情况下的 `read_back_suggestion`）。

> **重要安全约束**：
> - `confirm_token` 为**单次有效**且仅在 5 分钟内有效，任何参数篡改都会触发 `ArgumentMismatch` 并立即作废令牌。
> - 命令白名单仅允许 `["publish", "create"]`，任何夹带 `-` 开头参数或空白的注入均会被拦截为 `invalid_command`。
> - 若执行阶段遇到超时或不确定状态（`REQUEST_TIMEOUT` / `WRITE_OUTCOME_UNKNOWN`），WriteGuard **绝不自动重试**，避免重复发布。

---

## 自托管浏览器视频发布

除封装 `douyin-open-cli` 进行数据分析外，`douyin-mcp-local` 还内置了**自托管 Rust 原生 CDP 浏览器发布引擎**（`crates/douyin-mcp-browser`，架构设计见 [ADR-0001](adr/0001-self-hosted-browser-publish-bot.zh-CN.md)），支持通过 **MCP 工具**（`douyin_publish_video`、`douyin_publish_status`、`douyin_publish_resume`、`douyin_publish_cancel`）或 **CLI 子命令**（`douyin-mcp-local publish start|status|resume|cancel`）自动完成抖音创作者中心视频投稿。

### 1. 前置条件与强制有头（Headed）模式

- **本地 Chrome / Chromium**：跨平台自动探测 Linux（`/usr/bin/google-chrome`、`google-chrome-stable`、`chromium`、`chromium-browser`）、macOS（`/Applications/Google Chrome.app`）与 Windows（`Program Files` / `LocalAppData`）及 `PATH`。
  - 如安装在自定义路径，可通过环境变量 `DOUYIN_CHROME_PATH`（或 `DOUYIN_CHROME_BIN` / `CHROME_PATH`）显式指定。
- **强制有头模式**：遵循 ADR-0001，严格禁止 `--headless`，必须在可见桌面会话中运行 Chrome，便于首次扫码登录或在触发风控验证时人工介入。
- **发布时移除 `--read-only`**：开启 `--read-only` 会隐藏并拒绝 `douyin_publish_video`、`douyin_publish_resume`、`douyin_publish_cancel` 与写操作 CLI 子命令（`publish start|resume|cancel`），但仍允许只读查询 `douyin_publish_status` / `publish status`。

### 2. 首次扫码登录嗅探与多账号隔离（`--account-id`）

- 每个 `--account-id`（MCP 中为 `account_id`，默认 `"default"`，仅允许 `[a-zA-Z0-9_-]{1,64}`）都会分配独立的 Chrome `user-data-dir`（`<data-dir>/profiles/<account_id>`，Unix 权限 `0700`）与账号级串行文件锁。
  - 不同账号（如 `account_a` 与 `account_b`）可并发发布；同一账号下的多个任务会自动串行排队，避免 Profile 损坏。
- **首次登录**：若对应 Profile 尚未登录，任务会自动进入 `awaiting_auth` 并在可见 Chrome 窗口打开创作者中心登录页。使用抖音 App 扫码后，登录嗅探器会自动感知登录完成并继续上传，后续任务直接复用持久化登录态。

### 3. 可选 `--cdp-endpoint`（接管已有 Chrome 实例）

如果不希望由 `douyin-mcp-local` 拉起新浏览器，可先手动以远程调试端口启动 Chrome，再通过 `--cdp-endpoint`（或 MCP 参数 `cdp_endpoint`）接管：

```bash
# 示例：以远程调试端口启动本地 Chrome
google-chrome --remote-debugging-port=9222 --user-data-dir="$HOME/.douyin-chrome-profile"

# 通过 CLI 接管并提交发布任务
douyin-mcp-local publish start \
  --account-id creator_main \
  --video /path/to/demo.mp4 \
  --title "自托管浏览器发布演示" \
  --caption "通过本地 CDP 调试端口完成视频上传与发布" \
  --hashtag Rust --hashtag 抖音创作 \
  --visibility public \
  --cdp-endpoint http://127.0.0.1:9222
```

### 4. 幂等防重、崩溃恢复与诊断排障

- **幂等防重（Idempotency）**：每次提交会基于 `account_id + 视频文件 SHA-256 + 归一化标题/文案/话题/可见性` 自动计算确定性 `idempotency_key`（也支持手动传入 `--idempotency-key`）。重复提交相同进行中或已发布任务时，直接返回既有 `job_id`（`deduplicated: true`），绝不重复发布。
- **人工介入与安全恢复**：若遇到滑块/短信风控验证，或进程在任务进行中意外重启，任务会安全落盘为 `needs_intervention` 并附带 `intervention_guidance` 操作指引。在可见浏览器窗口中完成验证后执行：
  ```bash
  douyin-mcp-local publish status --job-id <job_id>
  douyin-mcp-local publish resume --job-id <job_id>
  ```
  对于在 `publishing` / `verifying` 阶段暂停或中断的任务，`resume` 会优先回查 `/creator-micro/content/manage`，**绝不盲目二次点击「发布」**。
- **脱敏诊断包**：任务进入 `needs_intervention` 或 `failed` 时，自动在 `<data-dir>/diagnostics/<run_id>/`（Unix `0700`/`0600`）保存脱敏后的 `screenshot.png`、`accessibility_summary.txt`、`step_trace.json` 与 `metadata.json`，全程自动剔除 Cookie、Token、URL 凭据、手机号与验证码。

---

## 日常避坑与隐私边界

### 1. 分页与 `count` `1-30` 上限
- `douyin_video_list`、`douyin_user_favorites` 与 `douyin_snapshot_capture` 的 `count` 参数严格受 `douyin-open-cli` 限制，有效范围为 **`1-30`**（超出范围会被夹紧/限制）。
- 官方 CLI 不接受 `--cursor` 参数。MCP 层会自动帮你把上一页返回的 `cursor` 映射为 CLI 的 `--max-time`（`video list` 使用毫秒，`user favorites` 使用微秒）；如果同时显式传了 `max_time`，则显式 `max_time` 优先级更高。

### 2. 日常分析强烈建议开启 `--read-only`
- 绝大多数运营场景（查状态、扫码登录、拉视频列表、查收藏、口播拆解、快照对比、查询发布任务状态、云端复盘与计划生成）均为只读操作。
- 启动时加上 `--read-only`，`douyin_auth_logout`、`douyin_write_action`、`douyin_publish_video`、`douyin_publish_resume` 与 `douyin_publish_cancel` 会直接对 AI 隐藏并拒绝执行，从机制上防止 AI 误退出登录或误发视频。

### 3. 本地 Token 隔离与系统加密存储
- **单账号推荐省略 `--profile`**：此时 `douyin-open-cli` 直接使用**操作系统原生加密凭据存储**（macOS Keychain / Windows Credential Manager 等），`douyin_status` 显示 `credential_storage: "os_native_encrypted_store"`。
- **多账号切换才使用 `--profile <name>`**：会通过 `DOUYIN_OPEN_CLI_AUTH_DIR` 将登录目录隔离到 `<data-dir>/profiles/<name>/auth`（Unix 权限 `0700`）。由于部分 CLI 模式下目录存储可能明文落盘，`douyin_status` 会返回 `credential_storage: "profile_auth_dir"` 并附带 `profile_warning` 提醒。

### 4. 严格隐私边界与 3 秒优雅降级
- **零密钥上云**：`douyin-mcp-local` 中的联邦客户端（`CloudFederation`）在结构上**不持有** `CliRunner`、auth 目录路径或任何本地抖音 Token。云端只能收到你主动或按流程传入的**脱敏互动统计、垂类目标和纯净口播文本（`transcript_text`）**。
- **云端不可用不影响本地**：联邦连接默认超时为 **3 秒**（`--cloud-timeout-ms 3000`）。当未配置 `DOUYIN_PRO_URL` / `DOUYIN_PRO_TOKEN`、云端返回 `401` 或网络不可达时，本地服务端会优雅降级（`federation.connected: false`），所有 12 个本地 `douyin_*` 工具与 2 个 `douyin://` 资源依然 100% 正常工作。
