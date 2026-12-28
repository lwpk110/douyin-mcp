# Architecture Decision Records (ADRs)

This directory stores the Architecture Decision Records (ADRs) for `douyin-mcp`. ADRs capture significant architectural and design decisions, their context, trade-offs, and consequences so that human contributors and AI agents can understand *why* the system is designed the way it is.

本目录存放 `douyin-mcp` 的架构决策记录（ADR），用于记录重要架构与设计决策的背景、权衡取舍与后续影响，帮助人类贡献者与 AI Agent 准确理解系统设计初衷。

---

## Conventions / 规范说明

### Numbering & Bilingual Naming / 编号与双语命名

- Sequential 4-digit prefix: `NNNN-short-kebab-title.md` (English) and `NNNN-short-kebab-title.zh-CN.md` (简体中文).
- Follow the repository's bilingual documentation convention (`docs/*.md` + `docs/*.zh-CN.md`). Both versions must stay aligned in technical facts, status, and terminology.
- Never delete historical ADRs; when a decision changes, add a new ADR and update the older ADR's status to `Superseded by ADR-NNNN`.

### Status Lifecycle / 状态流转

```text
Proposed -> Accepted -> Deprecated | Superseded
```

| Status | Meaning / 含义 |
| :--- | :--- |
| `Proposed` | Drafted and under review; not yet approved for implementation. / 提案讨论中，尚未批准实施。 |
| `Accepted` | Approved by project deciders and serves as the active architectural baseline. / 已批准生效，作为当前架构基线。 |
| `Deprecated` | No longer recommended, though not directly replaced by a single new ADR. / 已废弃，不再推荐采用。 |
| `Superseded` | Replaced by a newer ADR (must link to the superseding record). / 已被更新的 ADR 替代（需注明替代编号）。 |

---

## ADR Index / 决策索引

| ID | Title / 标题 | Status | Date | Docs |
| :--- | :--- | :--- | :--- | :--- |
| ADR-0001 | Self-Hosted Browser Publish Bot / 自托管抖音浏览器发布 Bot 架构设计 | `Accepted` | 2026-12-08 | [简体中文](0001-self-hosted-browser-publish-bot.zh-CN.md) \| [English](0001-self-hosted-browser-publish-bot.md) |
| ADR-0002 | Multi-Platform Content MCP & Web-to-MCP Framework / 多平台内容 MCP 与通用 Web-to-MCP 插件化框架 | `Accepted` | 2026-12-28 | [简体中文](0002-multi-platform-content-mcp-and-web-to-mcp.zh-CN.md) |
