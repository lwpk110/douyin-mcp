# ADR-0001：在 `douyin-mcp` 中构建自托管浏览器发布 Bot

[English](0001-self-hosted-browser-publish-bot.md) | 简体中文

---

## 1. 元数据（Metadata）

| 字段 | 值 |
| :--- | :--- |
| **状态（Status）** | `Accepted` |
| **日期（Date）** | `2026-12-08` |
| **决策者（Deciders）** | `douyin-mcp` 项目维护者 |
| **影响范围（Scope）** | `crates/douyin-mcp-browser`（新增）、`crates/douyin-mcp-local`、`crates/douyin-mcp-common`、本地 CLI 子命令、MCP Tools 与下游发布 Skill |

---

## 2. 背景与问题陈述（Context & Problem Statement）

当前 `douyin-mcp`（核心本地服务为 `douyin-mcp-local`）基于官方 CLI 工具 `douyin-open-cli`（已验证版本 `v1.0.12`）构建。在实际运行中，官方 OpenAPI 通道存在两项硬性约束：

1. **只读权限边界**：`douyin-open-cli 1.0.12` 仅提供只读 OpenAPI 权限范围（`user_info`、`user.video.list.info`、`user.video.engagement.records`），不包含 `publish` 子命令，也无法完成抖音创作服务平台的视频上传、封面检测与发布操作。
2. **认证体系不互通**：OpenAPI OAuth Token 仅适用于开放平台接口，无法直接复用为 `creator.douyin.com`（抖音创作服务平台）的浏览器会话 Cookie。

因此，目前全链路视频发布能力完全依赖外部宿主 Bot 生态（Orca Bot + Orca 内置浏览器 CLI + `douyin-video-publish` Skill）。这带来以下问题：

- **生态强绑定**：使用 Cursor、Claude Desktop、Cherry Studio 或自定义 Agent 的普通 MCP / CLI 用户无法脱离 Orca 独立完成抖音发布。
- **能力割裂**：查询分析在 `douyin-mcp-local`，发布执行在外部宿主浏览器链路，难以统一状态管理、多账号隔离、幂等防重和错误诊断。
- **行为与合规边界分散**：不同外部脚本对登录态管理、人机交互节奏与风控处理的做法不一，缺少统一的工程基线。

项目维护者决定在 `douyin-mcp` 内部建设自托管（Self-Hosted）的浏览器发布 Bot，使任何 MCP 客户端或 CLI 用户都能独立执行抖音全链路发布流程，用户仅需负责身份认证与授权（扫码登录及偶发风控验证）。

---

## 3. 决策驱动因素（Decision Drivers）

1. **零外部宿主依赖与单二进制交付**：延续 `douyin-mcp` 纯 Rust 工具链特性，不引入 Node.js / Python 运行时依赖，面向任意 MCP 客户端与 CLI 用户开箱即用。
2. **“用户只做授权”的极简体验**：登录有效且发文助手校验通过时自动完成全链路发布；未登录或触发风控时无缝交由用户在可见浏览器中完成扫码/验证，完成后自动继续。
3. **仿人工操作与风控友好**：避免无头浏览器特征、机械定时间隔和瞬间 DOM 注入，降低账号异常与风控拦截风险。
4. **长任务可观测与防重复发布**：视频上传、转码与人工等待均属长耗时操作，必须具备持久化状态机、断点恢复、幂等防重与多账号串行隔离能力。
5. **严格的凭据卫生与合规边界**：绝不导出或打印浏览器 Cookie/Token，绝不绕过或自动破解验证码/滑块/短信风控。
6. **清晰的职责边界**：Rust Bot 保持确定性且不内置 LLM，视频内容理解、标题/文案/`#话题` 创作仍归属上游 MCP 客户端或 LLM。

---

## 4. 备选方案权衡（Considered Options）

### 4.1 架构与集成形态

| 方案 | 优点 | 缺点 | 结论 |
| :--- | :--- | :--- | :--- |
| **A. 工作区内新增 `crates/douyin-mcp-browser` 并集成进 `douyin-mcp-local`（同时提供 MCP Tools 与 CLI 子命令）** | 复用现有 Workspace、类型模型与单二进制分发；对任意 MCP 客户端与 CLI 透明；职责清晰 | 需在 `douyin-mcp-local` 中维护异步任务编排 | **采纳** |
| B. 仅继续依赖外部宿主（Orca 浏览器 CLI + Skill） | 无需在 `douyin-mcp` 内开发浏览器驱动 | 强绑定 Orca，非 Orca 的 MCP/CLI 用户无法使用 | 否决 |
| C. 独立外部守护进程（单独仓库/HTTP 服务） | 进程彻底解耦 | 增加安装、鉴权与生命周期管理复杂度，背离本地 stdio 一体化体验 | 否决 |

### 4.2 浏览器自动化引擎

| 方案 | 优点 | 缺点 | 结论 |
| :--- | :--- | :--- | :--- |
| **A. 定义 `BrowserDriver` Trait，默认 Rust 原生 CDP（如 `chromiumoxide`）驱动本地 Chrome/Chromium，并支持附着 `--remote-debugging-port`** | 零 Node.js / Python 运行时依赖；保持单二进制分发；Trait 抽象便于测试与未来扩展 | 需自行封装部分高级等待与仿人工交互原语 | **采纳** |
| B. 内嵌/桥接 Playwright（Node.js 或 Python） | 生态成熟、选择器 API 丰富 | 引入 Node.js/Python 及浏览器下载依赖，破坏纯 Rust 单二进制交付 | 否决 |
| C. WebDriver（chromedriver / fantoccini） | 标准协议 | 需要额外部署与匹配版本的 `chromedriver`，且自动化指纹特征更明显 | 否决 |

### 4.3 浏览器运行模式（Headed vs Headless）

| 方案 | 优点 | 缺点 | 结论 |
| :--- | :--- | :--- | :--- |
| **A. 始终有头模式（Headed）+ 持久化隔离 Profile** | 显著降低无头浏览器指纹暴露；扫码登录与偶发风控时用户可直接在可见窗口操作，无需二次切换 | 需要本地桌面显示环境（Linux 无桌面服务器需配合显示服务或远端 CDP 附着） | **采纳** |
| B. 默认无头（Headless），仅异常时切换有头 | 后台静默运行 | 无头指纹更易触发风控；切换窗口会导致页面状态与上传进度丢失 | 否决 |

### 4.4 发布前确认闸门（Publish Gate）

| 方案 | 优点 | 缺点 | 结论 |
| :--- | :--- | :--- | :--- |
| **A. 登录有效且「发文助手」检测通过后自动点击「发布」，仅在风控或不可恢复失败时暂停人工介入** | 契合“用户只做授权”目标，实现真正的全链路自动发布 | 要求上游在调用前确定最终文案与视频参数，并依赖可靠的幂等防重机制 | **采纳** |
| B. 每次点击「发布」前强制执行二次 HITL 确认（如 `confirm_token`） | 人工兜底程度最高 | 每次发布都需要额外人工确认，打断全链路自动化体验 | 否决 |

### 4.5 工具调用模型（Sync vs Async Job）

| 方案 | 优点 | 缺点 | 结论 |
| :--- | :--- | :--- | :--- |
| **A. 异步任务模型（`douyin_publish_video` 返回 `job_id`，配合状态查询、MCP 进度通知与 `cancel`/`resume`）** | 避免 MCP 工具调用超时；天然支持长耗时上传、等待扫码与断点恢复 | 客户端需按异步任务模式轮询或监听进度通知 | **采纳** |
| B. 单次同步阻塞调用直到发布完成 | 调用链路简单 | 视频上传、转码与扫码等待极易超过 MCP 客户端默认超时并导致状态丢失 | 否决 |

---

## 5. 架构决策详情（Architectural Decision Details）

### 5.1 整体架构图

```mermaid
flowchart TB
    Client["上游 MCP 客户端 / LLM / CLI 用户<br/>（视频审阅、标题/文案/#话题 创作）"]
    Local["douyin-mcp-local<br/>（MCP Tools + CLI 子命令 + 异步任务调度器）"]
    Store[("本地持久化存储<br/>任务状态机 / 幂等键 / 诊断产物")]
    BrowserCrate["crates/douyin-mcp-browser<br/>（确定性、无 LLM 的发布引擎）"]
    Driver["BrowserDriver Trait<br/>默认：Rust 原生 CDP (chromiumoxide)<br/>可选：附着 --remote-debugging-port"]
    Chrome["本地 Chrome / Chromium（Headed 有头模式）<br/>独立 Profile：{data_dir}/profiles/{account_id}"]
    Creator["creator.douyin.com<br/>（抖音创作服务平台）"]
    OpenCLI["douyin-open-cli（可选、非阻塞）<br/>发布后 video list 回查验证"]

    Client -->|"结构化发布参数"| Local
    Local <--> Store
    Local --> BrowserCrate
    BrowserCrate --> Driver
    Driver --> Chrome
    Chrome <--> Creator
    Local -.->|"已登录时可选回查"| OpenCLI
```

### 5.2 决策 1：架构与集成形态

- 在 `douyin-mcp` 工作区中新增独立 crate `crates/douyin-mcp-browser`，封装浏览器驱动、页面动作原语、仿人工行为控制、创作服务平台发布流程与诊断采集，并由 `crates/douyin-mcp-local` 集成。
- 发布能力同时以**标准 MCP Tools**（供 Cursor、Claude Desktop、Cherry Studio、Orca、自定义 Agent 等任意 MCP 客户端调用）和 **CLI 子命令**（`douyin-mcp-local`）暴露，彻底解除对 Orca 宿主 Bot 与 Orca 浏览器 CLI 的耦合。
- **确定性与无 LLM 原则**：Rust 发布 Bot 仅执行确定性的浏览器自动化状态机，不内置任何 LLM 调用。视频内容审阅、标题/描述文案撰写、`#话题` 策划等创意决策全部保留在上游 MCP 客户端/LLM 侧，上游通过结构化发布参数传入 Bot。

### 5.3 决策 2：浏览器自动化引擎

- 定义 `BrowserDriver` Trait 抽象核心页面操作（导航、元素定位、点击、仿人工输入、文件上传、页面状态嗅探、截图与无障碍树/DOM 快照采集），便于单元测试（Mock Driver）与底层实现演进。
- 默认实现采用 **Rust 原生 CDP**（例如 `chromiumoxide`）直接驱动用户本机已安装的 Chrome/Chromium 可执行文件，实现零 Node.js / Python 运行时依赖，保持 `douyin-mcp` 的纯 Rust 单二进制交付优势。
- 同时支持通过 `--remote-debugging-port`（或配置化 CDP Endpoint）**附着到外部已启动的 Chrome DevTools Protocol 实例**，用于高级调试或自定义浏览器运行环境。

### 5.4 决策 3：浏览器模式、认证与风控处理（“用户只做授权”）

- **始终有头（Headed）+ 持久化隔离 Profile**：始终以可见浏览器窗口启动 Chrome，既最大程度减少无头浏览器自动化指纹暴露，又确保在需要扫码登录或遇到偶发风控（滑块验证、短信核验）时，用户可以直接在同一窗口内无缝完成操作。
- **自动登录态嗅探（Automatic Login Sniffing）**：打开 `creator.douyin.com` 后自动检测当前登录态；若未登录，任务进入 `awaiting_auth` 状态并持续轮询/嗅探登录完成信号。用户一旦扫码或完成验证，Bot 立即自动恢复后续发布链路，无需用户执行额外的手动确认步骤。
- **严格凭据卫生（Strict Credential Hygiene）**：浏览器 Cookie 与会话存储仅保留在操作系统权限保护的本地 Chrome `user-data-dir` 中；严禁在日志、错误堆栈、诊断产物或 MCP 工具返回值中打印、序列化或回传原始 Cookie / Token。
- **合规红线（Compliance Boundary）**：严禁尝试绕过、破解或自动求解验证码（CAPTCHA）、滑块验证或短信核验。一旦检测到风控挑战，立即暂停任务并转入 `needs_intervention` 状态，交由用户在可见浏览器窗口中人工处理。

### 5.5 决策 4：全链路自动发布与仿人工节奏

#### 全链路自动化编排

1. 打开抖音创作服务平台上传页（`creator.douyin.com`）。
2. 自动嗅探登录态（未登录则等待用户扫码并自动续跑）。
3. 检测并妥善处理/丢弃历史未发布草稿提示，避免脏数据污染本次发布。
4. 上传本地视频文件并等待上传与基础处理就绪。
5. 填写标题、正文描述与 `#话题` 标签（确保触发并正确选中话题胶囊/Pill，而非仅填入纯文本）。
6. 检查「发文助手」面板并自动修复可恢复问题——例如当提示「横/竖双封面缺失」时自动设置横版与竖版封面，随后点击「重新检测」，直至出现「作品未见异常」与「封面检测通过」。
7. 在登录态有效且「发文助手」检测全部通过后，**自动点击「发布」**，不设置强制的二次 HITL 确认闸门（仅在风控挑战或不可恢复的检测失败时暂停并交由人工介入）。
8. 校验提交结果（监听页面跳转至 `/creator-micro/content/manage` 或明确成功回执）。

#### 仿人工行为规范（避免机械特征）

- **随机化自然延迟与抖动（Jitter）**：动作之间采用带随机抖动的自然间隔分布，严禁使用固定毫秒步长。
- **类人节奏逐字输入**：对标题、正文与 `#话题` 采用变节奏逐字符输入并穿插微停顿，避免瞬间向 DOM 注入整段文本。
- **自然指针轨迹与交互前摇**：点击交互控件前先滚动至可视区域（scroll-into-view），采用平滑自然的鼠标移动轨迹并在目标控件上短暂悬停（hover）后再点击。
- **降低自动化指纹泄露**：避免暴露明显的 `navigator.webdriver` 等自动化特征，禁止机械式高并发突发操作。

### 5.6 决策 5：异步任务状态机、幂等防重与多账号隔离

#### 异步 MCP 工具模型

由于视频上传、转码、仿人工节奏控制及可选的等待扫码均为长耗时操作，MCP 工具采用异步任务模型：

- `douyin_publish_video`：校验参数、生成/接收 `idempotency_key`、创建任务并立即返回 `job_id` 与初始状态。
- `douyin_publish_status`：查询指定 `job_id` 的实时阶段、进度摘要、人工介入提示与诊断索引；同时在客户端支持时发送 MCP Progress Notifications。
- `douyin_publish_resume`：在用户于浏览器完成风控验证或人工修正后，恢复处于 `needs_intervention` 状态的任务。
- `douyin_publish_cancel`：取消尚未进入不可逆提交阶段的任务并安全清理会话上下文。

#### 持久化状态机

```mermaid
stateDiagram-v2
    [*] --> pending
    pending --> awaiting_auth : 未检测到有效登录态
    pending --> uploading : 已检测到有效登录态
    awaiting_auth --> uploading : 嗅探到登录完成
    uploading --> editing : 视频上传就绪
    editing --> checking : 标题/文案/#话题/封面填写完成
    checking --> checking : 自动修复（如补齐双封面）并重新检测
    checking --> publishing : 作品未见异常且封面检测通过
    publishing --> published : 跳转至作品管理页或确认发布成功

    awaiting_auth --> needs_intervention : 触发风控/验证超时
    uploading --> needs_intervention : 触发风控或可人工修复阻塞
    editing --> needs_intervention : 触发风控或控件异常
    checking --> needs_intervention : 发文助手存在不可自动恢复项
    publishing --> needs_intervention : 触发风控或提交结果不确定

    needs_intervention --> uploading : 用户处理后 resume
    needs_intervention --> editing : 用户处理后 resume
    needs_intervention --> checking : 用户处理后 resume
    needs_intervention --> publishing : 用户处理后 resume
    needs_intervention --> published : 回查管理页确认已发布

    pending --> cancelled : 用户取消
    awaiting_auth --> cancelled : 用户取消
    uploading --> cancelled : 用户取消
    editing --> cancelled : 用户取消
    checking --> cancelled : 用户取消
    needs_intervention --> cancelled : 用户取消

    pending --> failed : 参数/环境致命错误
    uploading --> failed : 上传不可恢复失败
    editing --> failed : 编辑不可恢复失败
    checking --> failed : 检测不可恢复失败
    publishing --> failed : 提交确认失败
```

完整状态枚举：`pending`、`awaiting_auth`、`uploading`、`editing`、`checking`、`publishing`、`published`、`needs_intervention`、`failed`、`cancelled`。所有状态变迁均持久化至本地存储，确保进程异常或客户端重连后状态可追溯。

#### 幂等性与防重复发布

- 每次发布任务必须携带或自动生成 `idempotency_key`（例如基于 `account_id` + 视频文件哈希 + 发布意图派生）。
- **不确定结果严禁盲目重试**：一旦点击「发布」后因网络抖动或页面跳转超时导致结果不确定，严禁自动重复点击「发布」；必须先检查 `/creator-micro/content/manage` 作品列表确认该视频是否已入库，防止重复发文。

#### 多账号隔离与串行锁

- 按 `account_id` 严格隔离 Chrome `user-data-dir`（例如 `<data_dir>/profiles/<account_id>`），不同账号的 Cookie、本地存储与缓存完全物理隔离。
- 为每个 `account_id` 强制施加**单账号串行执行锁**，确保同一账号的并发发布请求按序排队或明确拒绝，避免多个任务同时争抢同一浏览器 Profile 造成锁文件冲突或状态串扰。

### 5.7 决策 6：DOM 韧性、诊断能力与生态演进

- **分层选择器策略**：
  1. 优先采用语义化 ARIA / 无障碍角色（role）与可见文案匹配；
  2. 其次回退至结构化 CSS 选择器；
  3. 将选择器规则集外部化并进行版本化管理，以便抖音创作服务平台前端改版时能够快速热修复，无需大规模重构业务代码。
- **诊断产物采集**：当任务进入 `failed` 或 `needs_intervention` 状态时，自动在本地保存脱敏后的页面截图、无障碍树/DOM 摘要快照以及结构化步骤轨迹（Step Trace），用于事后排障与选择器维护。
- **与 `douyin-open-cli` 及 Orca Skill 的协作演进**：
  - `douyin-open-cli` 继续作为**可选、非阻塞**的发布后回查通道（当本地 OpenAPI 已登录时，可通过 `video list` 辅助验证新发布作品的线上可见性与指标）。
  - 现有的 Orca `douyin-video-publish` Skill 将演进为直接调用 `douyin-mcp-local` 原生发布的 MCP Tools，不再直接驱动 Orca 内置浏览器 CLI。

---

## 6. 安全、隐私与合规边界（Security, Privacy & Compliance Boundaries）

1. **本地凭据隔离**：浏览器会话目录（`<data_dir>/profiles/<account_id>`）仅存于本机用户数据目录（Unix 下强制限制权限为 `0700`），不随 MCP 响应或云端联邦请求向外传输任何 Cookie、LocalStorage、Token 或账号敏感信息。
2. **日志与诊断脱敏**：`tracing` 日志继续严格输出至 `stderr`（不污染 `stdout` stdio MCP 协议流），且日志与诊断快照中不得输出原始凭据、手机号或验证码内容。
3. **零反风控绕过**：禁止集成任何验证码识别、滑块轨迹破解或短信拦截自动填充能力；遇到人机校验一律进入 `needs_intervention` 由真实用户在有头浏览器窗口亲自完成。
4. **只读模式兼容**：当 `douyin-mcp-local` 以 `--read-only` 启动时，所有写操作类浏览器发布工具均应保持禁用或隐藏状态，延续现有安全默认约定。

---

## 7. 影响与后果（Consequences）

### 正面影响（Positive）

- **生态解耦**：任何支持标准 MCP 的客户端（Cursor、Claude Desktop、Cherry Studio、Orca 等）及 CLI 用户均可独立完成抖音全链路发布。
- **一致的工程基线**：统一了登录态嗅探、仿人工节奏、状态机持久化、幂等防重与多账号隔离，大幅降低误操作与重复发布风险。
- **纯 Rust 交付**：无需额外安装 Node.js 或 Python 环境，维持轻量分发体验。

### 负面影响与权衡（Negative / Trade-offs）

- **前端改版维护成本**：浏览器自动化本质上依赖 `creator.douyin.com` 的页面结构与文案，尽管有分层选择器与外部化规则集，仍需持续跟进平台 UI 变更。
- **桌面环境前提**：默认 Headed 模式需要本机具备图形显示环境；在无头 Linux 服务器上需通过 `--remote-debugging-port` 附着外部可见浏览器或配置虚拟显示环境。
- **本地 Chrome 依赖**：用户机器需安装兼容版本的 Chrome 或 Chromium 二进制程序。

### 风险与缓解措施（Risks & Mitigations）

| 风险 | 缓解措施 |
| :--- | :--- |
| 抖音创作服务平台前端 DOM/文案变更导致步骤失败 | 分层选择器（ARIA/文本优先 + CSS 回退）+ 外部化版本规则集 + 失败时自动采集截图与 DOM 摘要加速定位 |
| 网络抖动导致点击「发布」后回执丢失，引发重复发布 | 强制 `idempotency_key` + 不确定结果禁止盲目重试 + 先查 `/creator-micro/content/manage` 核验 |
| 自动化操作触发账号风控 | 始终有头模式 + 持久化 Profile + 仿人工节奏与自然指针轨迹 + 遇验证立即转 `needs_intervention` 交人工处理 |
| 同一账号并发发布导致 Profile 锁冲突 | 按 `account_id` 隔离 `user-data-dir` 并强制每账号串行执行锁 |

---

## 8. 分阶段实施路线图（Phased Implementation Roadmap）

### Phase 1：`BrowserDriver` 抽象、Profile 隔离与自动登录嗅探
- 新建 `crates/douyin-mcp-browser` 并接入 Workspace。
- 定义 `BrowserDriver` Trait，实现基于 Rust 原生 CDP（如 `chromiumoxide`）的本地 Chrome 启动（Headed）与 `--remote-debugging-port` 附着能力。
- 实现 `<data_dir>/profiles/<account_id>` 隔离、单账号串行锁及 `creator.douyin.com` 自动登录态嗅探。

### Phase 2：仿人工交互原语与全链路发布执行器
- 实现仿人工延迟/抖动、类人逐字输入、自然指针轨迹与滚动悬停原语。
- 实现分层选择器与外部化版本规则集。
- 打通草稿处理 -> 视频上传 -> 标题/文案/`#话题` 胶囊注册 -> 「发文助手」检查与横/竖双封面自动修复 -> 「重新检测」 -> 自动点击「发布」 -> `/creator-micro/content/manage` 结果校验全链路。

### Phase 3：异步任务状态机、幂等防重与 MCP/CLI 暴露
- 实现持久化状态机（10 态完整流转）、`idempotency_key` 防重机制与失败/介入诊断产物采集。
- 在 `douyin-mcp-local` 中注册异步发布 MCP Tools（`douyin_publish_video`、`douyin_publish_status`、`douyin_publish_resume`、`douyin_publish_cancel`）、进度通知及对应 CLI 子命令，并接入 `--read-only` 门控与可选 `douyin-open-cli` 发布后回查。

### Phase 4：Skill 迁移与生产加固
- 将 Orca `douyin-video-publish` Skill 迁移至调用 `douyin-mcp-local` 原生发布 MCP Tools。
- 补充离线 Mock Driver 集成测试、端到端状态机恢复测试与多平台（macOS / Linux / Windows）Chrome 自动探测加固。
