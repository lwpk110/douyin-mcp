# ADR-0002：多平台内容 MCP（Content Platform MCP）与通用 Web-to-MCP 插件化框架

简体中文

---

## 1. 元数据（Metadata）

| 字段 | 值 |
| :--- | :--- |
| **状态（Status）** | `Accepted` |
| **日期（Date）** | `2026-12-28` |
| **决策者（Deciders）** | `douyin-mcp` 项目维护者 |
| **关联 ADR** | 继承并演进自 [ADR-0001](0001-self-hosted-browser-publish-bot.zh-CN.md) |
| **影响范围（Scope）** | Workspace 整体架构、新增 `content-mcp-core` / `content-mcp-storage` / `content-mcp-plugin-douyin` / `content-mcp-node` / `content-mcp-server`、`douyin-mcp-local` 兼容保留 |

---

## 2. 背景与问题陈述（Context & Problem Statement）

在 ADR-0001 中，`douyin-mcp` 成功构建了基于 Rust 原生 CDP 的自托管抖音浏览器发布 Bot，实现了零 Node/Python 依赖的本地单机异步发布闭环。但在面向多平台运营与远程 Agent 接入时，单平台本地 stdio 架构逐渐暴露出以下局限：

1. **单平台耦合**：领域模型、状态机、MCP 工具与 CLI 均直接面向抖音（`douyin_*`），难以低成本扩展到小红书、百家号、微信公众号、知乎等内容平台，更难以承载通用 Web 站点的 MCP 化（Web-to-MCP）。
2. **单一执行层限制**：仅依赖浏览器 DOM 自动化（L3）虽然通用，但在存在官方 API 的场景下效率偏低；在登录态已确立、内部 HTTP 协议稳定的站点上，页内 `fetch` / 会话 HTTP 回放（L2）往往比 DOM 点击更快、更稳定。
3. **部署拓扑受限**：本地 stdio 模式要求 MCP 客户端与有头 Chrome 驻留同一台机器。在云端 Agent、团队协作或多账号分布场景下，需要**中心控制面 + 反向 WebSocket 执行节点**的解耦拓扑，同时保留本地零配置使用体验。
4. **缺少统一持久化与多租户鉴权**：原有基于 JSON 文件的任务存储适合单机单用户，难以支撑多租户 API Key 鉴权、节点注册/心跳、账号亲和绑定（Account-to-Node Affinity）与跨节点审计查询。

因此，项目维护者决定将 `lwpk110/douyin-mcp` **就地重构**为多平台**内容平台 MCP（Content Platform MCP）**与通用 **Web-to-MCP** 插件化框架，并按三阶段（Phase 1 → Phase 2 → Phase 3）演进落地。

---

## 3. 决策驱动因素（Decision Drivers）

1. **原仓就地重构与向后兼容**：保留 `douyin-mcp-local` 可执行入口与全部旧版 `douyin_*` 工具别名，确保既有用户与自动化测试零退化。
2. **三层执行引擎自动降级**：按 **L1 官方通道 → L2 网络协议层（Web-to-MCP 核心）→ L3 浏览器 DOM 兜底** 自动选择最优通道并支持可恢复降级。
3. **双模可扩展插件体系**：同时支持高性能内置 Rust 插件、声明式 YAML/JSON 配置包（热加载）以及跨语言外部 MCP 进程插件。
4. **控制面与执行节点解耦**：控制面提供标准 Streamable HTTP/SSE MCP Server（并支持本地 stdio），执行节点通过出向反向 WebSocket 主动连接控制面，无需暴露内网或桌面端口。
5. **强账号亲和与串行隔离**：浏览器 Profile 固定驻留指定节点，控制面按 `account_id` 路由并执行单账号串行锁，杜绝多节点争抢与风控异地异常。
6. **严格安全与合规基线**：Profile 目录 `0700` 隔离、敏感凭据加密落盘（`0600` 密钥）、日志脱敏、遇验证码/滑块/短信风控一律挂起人工介入（严禁内置绕过逻辑）。

---

## 4. 整体架构设计（Architecture Overview）

```mermaid
flowchart TB
    subgraph Clients["上游 MCP 客户端 / AI Agent"]
        Remote["远程客户端 (Cursor / Claude / Agent)"]
        LocalCli["本地 CLI / 旧版 douyin-* 客户端"]
    end

    subgraph ControlPlane["content-mcp-server (中心控制面)"]
        Auth["多租户 API Key 鉴权"]
        McpSrv["Streamable HTTP / SSE & stdio MCP Server"]
        Router["统一工具路由 + douyin_* 别名映射 + 动态工具注册表"]
        Hub["Reverse WS Hub (/ws/node)<br/>账号亲和路由 & 单账号串行锁"]
        Storage[("content-mcp-storage<br/>SQLite (Storage Trait, 预留 PG)")]
    end

    subgraph Node["content-mcp-node (执行节点 - 本地/内网)"]
        WsClient["出向 WS 客户端 (断线重连 & 心跳)"]
        Executor["本地执行器 (Profile 0700 + 单账号锁)"]
        MediaCache["MediaRef 拉取 & SHA-256 去重缓存"]
        Cipher["AES-256-GCM 凭据加密存储"]
        subgraph Plugins["双模插件体系"]
            P1["内置 Rust 插件<br/>content-mcp-plugin-douyin"]
            P2["声明式 YAML/JSON 包<br/>(Phase 1 Schema / Phase 2 运行时)"]
            P3["ExternalMcp 跨语言插件<br/>(Phase 1 接口 / Phase 2 挂载)"]
        end
        subgraph Engines["三层统一执行引擎"]
            L1["L1 官方 API / 官方 MCP"]
            L2["L2 网络协议层 (页内 fetch / 会话 HTTP)"]
            L3["L3 有头 CDP 浏览器兜底"]
        end
    end

    Remote -->|"HTTPS / Streamable HTTP"| Auth --> McpSrv --> Router
    LocalCli -->|"stdio / 兼容入口"| McpSrv
    Router --> Hub
    Router <--> Storage
    Hub <-->|"反向 WebSocket"| WsClient
    WsClient --> Executor
    Executor --> MediaCache
    Executor --> Cipher
    Executor --> Plugins
    Plugins --> Engines
```

---

## 5. Workspace 与 Crate 划分

在保留现有 `douyin-mcp-common`、`douyin-mcp-browser`、`douyin-mcp-cloud`、`douyin-mcp-local` 零退化的前提下，新增以下 5 个核心 Crate：

| Crate | 职责 |
| :--- | :--- |
| `content-mcp-core` | 统一内容领域模型（`ContentKind`、`PublishMode`、`ExecutionTier`、`MediaRef`）、`PlatformPlugin` Trait、`PluginRegistry`、声明式/外部 MCP 插件 Schema 预留、`MediaCache`（SHA-256 去重与清理）、`SecretCipher`（AES-256-GCM）、日志脱敏、控制面 ↔ 节点反向 WS 协议消息、旧版 `douyin_*` 别名映射 |
| `content-mcp-storage` | `Storage` Trait 抽象与内置 SQLite 实现（`rusqlite` bundled，自动迁移：`tenants`、`api_keys`、`nodes`、`accounts`、`auth_sessions`、`publish_tasks`、`idempotency_keys`），预留 PostgreSQL 扩展点 |
| `content-mcp-plugin-douyin` | 将现有 `douyin-mcp-browser` 与可选 `douyin-open-cli` 能力封装为 `PlatformPlugin` 实现（支持 `L1Official` 与 `L3BrowserDom`），暴露抖音专属动态工具 |
| `content-mcp-node` | 执行节点库与 `content-mcp-node` 二进制：反向 WS 客户端（鉴权、心跳、指数退避重连）、本地 `0700` Profile 管理、加密凭据存储、`MediaRef` 拉取/SHA-256 缓存清理、插件承载与单账号串行执行锁 |
| `content-mcp-server` | 中心控制面库与 `content-mcp-server` 二进制：Streamable HTTP/SSE + stdio MCP Server、多租户 API Key 鉴权、反向 WS Hub（`/ws/node`）、账号亲和路由与单账号锁、统一 MCP 工具集 + 动态插件工具路由 + `douyin_*` 兼容别名 |

> **向后兼容策略**：`douyin-mcp-local` 原样保留，其既有 CLI、MCP 工具与全部端到端测试不受影响；同时 `content-mcp-server` 内置 `douyin_*` 工具别名映射（如 `douyin_publish_video` → `content_publish`、`douyin_publish_status` → `content_publish_status` 等），确保旧客户端平滑迁移。

---

## 6. 核心抽象与决策详情

### 6.1 统一内容领域模型与能力边界

- **`ContentKind`**：
  - `video`（短视频 / 长视频）
  - `image_text`（图文笔记 / 多图动态）
  - `article`（长文 / 专栏文章）
- **`PublishMode`**：
  - `publish_now`（立即发布）
  - `draft`（保存草稿）
  - `scheduled`（定时发布，携带 `publish_at` UTC 时间戳）
- **核心统一 MCP 工具集**：
  - `platform_list`：列出已注册平台插件、支持的内容类型、执行层级与动态工具元数据；
  - `node_list`：列出在线/离线执行节点、能力声明与绑定账号统计；
  - `account_auth_start`：在指定或亲和节点发起异步登录会话，返回 `auth_session_id`、状态以及预留的 `qr_image_base64` / `novnc_url` 接管字段；
  - `account_auth_status`：查询异步认证会话状态；
  - `content_publish`：统一异步发布入口（支持 `idempotency_key` 防重与 `preferred_tier` 层级偏好）；
  - `content_publish_status`：查询任务阶段、执行层级、进度、人工介入提示与结果；
  - `content_publish_resume`：人工完成验证码/风控验证后恢复挂起任务；
  - `content_publish_cancel`：取消尚未进入不可逆提交阶段的任务。

### 6.2 三层统一执行引擎（自动降级）

1. **`L1Official`（官方通道）**：优先调用官方 OpenAPI 或官方 MCP；当平台无写权限或接口不可用时自动降级。
2. **`L2NetworkProtocol`（网络协议层 / Web-to-MCP 核心）**：在人工登录后复用受保护会话态，通过页内 `fetch` 或会话 HTTP 协议回放执行。
3. **`L3BrowserDom`（浏览器 DOM 兜底）**：遇到复杂签名加密、大文件分片上传或风控交互时，自动降级至 Rust 原生 CDP 有头浏览器仿人工操作。

**硬性红线**：遇到验证码、滑块或短信风控（`InterventionRequired`）时**严禁自动降级绕过或重试**，一律挂起任务转人工接管。

### 6.3 分层双模插件体系

- **`PluginKind::BuiltinRust`**：编译期静态链接的 `PlatformPlugin` 实现（如 `content-mcp-plugin-douyin`），Phase 1 落地。
- **`PluginKind::DeclarativePack`**：YAML/JSON 声明式站点配置包（支持热加载与 Web-to-MCP 录制导出）。Phase 1 定义 `DeclarativePackManifest` Schema 与注册表接口，Phase 2 落地录制与热加载执行器。
- **`PluginKind::ExternalMcp`**：跨语言外部进程/HTTP MCP 插件。Phase 1 预留 `ExternalMcpManifest` Schema 与注册表接口，Phase 2 落地子进程/HTTP 运行时挂载。

### 6.4 反向 WebSocket 节点协议与账号亲和

- 执行节点**主动出向**连接控制面 `/ws/node`，携带节点 Bearer Token 完成认证并上报 `NodeCapability`（支持平台、执行层级、已绑定账号列表）。
- **Account-to-Node Affinity**：每个 `account_id` 在持久化存储中强绑定至单一 `node_id`（首次授权时确定）。控制面按 `account_id` 精确路由认证、发布与自定义工具请求至亲和节点。
- **双层单账号串行锁**：控制面 Hub 与执行节点各持有一份按 `account_id` 划分的异步互斥锁（节点侧叠加 OS 文件锁），确保同一账号绝不并发争抢浏览器 Profile。
- **断线重连与心跳**：节点按可配置间隔发送 `Heartbeat`，控制面返回 `HeartbeatAck`；连接中断后节点执行带抖动的指数退避自动重连，控制面将超时节点标记为离线。

### 6.5 统一素材引用（`MediaRef`）与 SHA-256 缓存

- **`MediaRef::LocalPath`**：同机零拷贝直读，不额外复制大文件。
- **`MediaRef::Url`**：支持 OSS / S3 / 内网预签名 HTTP(S) 链接，节点流式拉取至本地缓存目录，可选校验 `expected_sha256`。
- **`MediaCache`**：按内容 SHA-256 去重命名存储，提供按年龄（`cleanup_older_than`）与容量预算（`evict_over_budget`）的自动清理机制。

---

## 7. 安全与风控基线（Security & Compliance Baseline）

1. **目录与文件权限**：Unix 下所有浏览器 Profile 目录与缓存目录强制 `0700`；本地密钥文件、锁文件与加密凭据文件强制 `0600`。
2. **凭据加密落盘**：通过 `SecretCipher` 使用 **AES-256-GCM** 对 Cookie/敏感凭据加密存储（每条消息独立随机 12 字节 Nonce，版本前缀 `v1:`）。主密钥优先读取环境变量 `CONTENT_MCP_MASTER_KEY`，缺省时自动生成并写入本机 `0600` 密钥文件。
3. **日志严格脱敏**：提供 `redact_sensitive` 工具函数，禁止在日志、诊断快照、错误消息或 MCP 响应中输出 `Authorization`、`Bearer`、`Cookie`、`Set-Cookie`、`sessionid`、`api_key` 等敏感值。
4. **多租户 API Key 鉴权**：数据库仅保存 API Key 的 SHA-256 哈希，不存储明文密钥。
5. **合规红线**：严禁集成任何验证码破解、滑块绕过或短信拦截能力；遇风控立即挂起转 `needs_intervention` 人工接管。

---

## 8. 三阶段演进路线图（Roadmap）

### Phase 1：统一内核、控制面/反向 WS 节点与抖音迁移回归（当前）
- 编写 ADR-0002；
- 交付 `content-mcp-core`、`content-mcp-storage`（SQLite）、`content-mcp-plugin-douyin`、`content-mcp-node`、`content-mcp-server`；
- 实现控制面 ↔ 反向 WS 节点闭环、多租户 API Key 鉴权、账号亲和路由与双层串行锁、`MediaRef` SHA-256 缓存、AES-256-GCM 加密与脱敏；
- 保留 `douyin-mcp-local` 兼容入口与旧版 `douyin_*` 别名映射，确保全部既有测试零退化。

### Phase 2：Web-to-MCP 核心、声明式配置包与外部插件运行时
- 落地 **L2 网络协议层**（CDP 抓包录制器 + 页内 `fetch` / 会话 HTTP 回放引擎）；
- 落地 `DeclarativePack` YAML/JSON 热加载执行器；
- 落地 `ExternalMcp` 跨语言子进程 / HTTP MCP 运行时挂载；
- 实现远程二维码截图捕获与 noVNC 接管会话桥接。

### Phase 3：多平台插件生态与生产加固
- 交付小红书、百家号、微信公众号等核心内置插件（覆盖图文 `image_text` 与长文 `article`）；
- 增加 PostgreSQL `Storage` 后端实现；
- 补充可观测性指标、分布式任务恢复与生产部署编排指南。
