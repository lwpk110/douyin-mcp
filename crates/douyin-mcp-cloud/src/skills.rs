use douyin_mcp_common::{SkillDocument, SkillSummary, SubscriptionTier};
use rmcp::model::{Prompt, PromptArgument};

/// Internal definition of a cloud-hosted Douyin Skill SOP.
#[derive(Debug, Clone)]
pub struct SkillDefinition {
    pub id: &'static str,
    pub title: &'static str,
    pub tier: SubscriptionTier,
    pub summary: &'static str,
    pub tags: &'static [&'static str],
    pub sop_markdown: &'static str,
    pub checklist: &'static [&'static str],
}

static BUILTIN_SKILLS: &[SkillDefinition] = &[
    SkillDefinition {
        id: "viral_breakdown_sop",
        title: "爆款视频五步拆解 SOP",
        tier: SubscriptionTier::Free,
        summary: "拆解黄金前3秒钩子、节奏留存、价值交付、情绪转折与评论区CTA，输出可复用脚本模板。",
        tags: &["breakdown", "hooks", "content"],
        sop_markdown: "# 爆款视频五步拆解 SOP\n\n\
1. **数据与原文对齐**：先通过 `douyin_video_breakdown` 获取清洗后的口播文本与有效字数，排查 `28001007` 无文本情况。\n\
2. **前3秒钩子识别**：定位首句反常识、痛点提问或结果前置句式，评估好奇心缺口强度。\n\
3. **中段留存结构**：检查每隔 8-12 秒是否有观点递进、案例转折或视觉/画面提示。\n\
4. **价值密度与情绪锚点**：核对具体数字、方法步骤或对比案例是否足够具体。\n\
5. **互动与转化收口**：调用 `pro_analyze_breakdown` 生成结构化拆解及 3 条可直接复拍的开头钩子。",
        checklist: &[
            "先完成本地链接解析与口播文本清洗",
            "确认有效字数与预估口播时长匹配节奏目标",
            "提炼至少 3 条可迁移至自身垂类的开头钩子",
        ],
    },
    SkillDefinition {
        id: "account_review_sop",
        title: "账号周期复盘与涨粉诊断 SOP",
        tier: SubscriptionTier::Pro,
        summary: "结合周期内视频列表与快照增量对比，定位异动作品与选题杠杆，生成下阶段发布策略。",
        tags: &["review", "snapshot", "growth"],
        sop_markdown: "# 账号周期复盘与涨粉诊断 SOP (Pro)\n\n\
1. **拉取周期作品**：调用 `douyin_video_list` 获取最近 7-14 天作品与互动基础数据。\n\
2. **对比快照增量**：调用 `douyin_snapshot_capture` 与 `douyin_snapshot_diff` 识别赞评藏转增速最快的飙升作品。\n\
3. **提炼共性因子**：对 Top 2 飙升作品执行 `douyin_video_breakdown` + `pro_analyze_breakdown`。\n\
4. **输出下阶段执行计划**：仅将脱敏统计摘要传入 `pro_get_custom_plan`，禁止向云端传递任何凭据或原始 Token。",
        checklist: &[
            "完成基线与当前两期快照差值计算",
            "按点赞/收藏比与转发/点赞比识别高价值选题",
            "使用脱敏指标生成未来 14 天排期计划",
        ],
    },
    SkillDefinition {
        id: "favorites_curation_sop",
        title: "收藏夹灵感库选题萃取 SOP",
        tier: SubscriptionTier::Pro,
        summary: "从个人公开收藏夹中筛选高互动参考样本，自动剔除不可用作品并提炼翻拍选题矩阵。",
        tags: &["favorites", "curation", "ideation"],
        sop_markdown: "# 收藏夹灵感库选题萃取 SOP (Pro)\n\n\
1. **获取收藏列表**：调用 `douyin_user_favorites` 并统计被过滤条目 (`filtered_count`) 与原因。\n\
2. **按互动比初筛**：优先选取收藏数或转发数占比最高的 3 条样本。\n\
3. **批量口播拆解**：使用 `douyin_video_breakdown` 提取纯净口播文稿并调用 `pro_analyze_breakdown`。\n\
4. **融合垂类差异化**：通过 `pro_get_custom_plan` 将高潜力结构改写为适配账号人设的选题。",
        checklist: &[
            "检查并记录收藏夹中的失效/过滤条目",
            "重点保留高收藏与高转发样本而非单纯高点赞样本",
            "改写钩子时保留结构而非照搬原文案",
        ],
    },
    SkillDefinition {
        id: "enterprise_matrix_sop",
        title: "多号矩阵协同与合规发布 SOP",
        tier: SubscriptionTier::Enterprise,
        summary: "面向矩阵运营团队的批量选题分发、AB钩子测试与写操作双阶段预览确认规范。",
        tags: &["enterprise", "matrix", "governance"],
        sop_markdown: "# 多号矩阵协同与合规发布 SOP (Enterprise)\n\n\
1. **差异化人设隔离**：每个子账号本地使用独立 profile/加密凭据隔离，不跨号混合指纹。\n\
2. **AB 钩子矩阵测试**：同一核心价值脚本配 3 组不同痛点开头分发至不同矩阵测试。\n\
3. **严格写操作安全护栏**：所有写入指令必须先经过 `--dry-run` preview 获取单次 `confirm_token` 再人工确认执行。",
        checklist: &[
            "核对每个子账号本地隔离状态",
            "同一脚本设置差异化前 3 秒钩子测试",
            "写操作严格执行 Preview -> Confirm Token -> Execute",
        ],
    },
];

/// Return catalog summaries without dumping full SOP bodies.
pub fn list_summaries(
    subscriber_tier: SubscriptionTier,
    tier_filter: Option<SubscriptionTier>,
) -> Vec<SkillSummary> {
    BUILTIN_SKILLS
        .iter()
        .filter(|s| tier_filter.is_none_or(|wanted| s.tier == wanted))
        .map(|s| SkillSummary {
            id: s.id.to_string(),
            title: s.title.to_string(),
            tier: s.tier,
            summary: s.summary.to_string(),
            tags: s.tags.iter().map(|t| (*t).to_string()).collect(),
            accessible: subscriber_tier.has_access(s.tier),
        })
        .collect()
}

pub fn find_skill(skill_id: &str) -> Option<&'static SkillDefinition> {
    BUILTIN_SKILLS.iter().find(|s| s.id == skill_id)
}

pub fn to_skill_document(
    skill: &SkillDefinition,
    remaining_quota: u32,
    quota_limit: u32,
) -> SkillDocument {
    SkillDocument {
        id: skill.id.to_string(),
        title: skill.title.to_string(),
        tier: skill.tier,
        summary: skill.summary.to_string(),
        sop_markdown: skill.sop_markdown.to_string(),
        checklist: skill.checklist.iter().map(|c| (*c).to_string()).collect(),
        remaining_quota,
        quota_limit,
    }
}

/// Expose all cloud skills as MCP Prompt descriptors as well.
pub fn build_mcp_prompts() -> Vec<Prompt> {
    BUILTIN_SKILLS
        .iter()
        .map(|skill| {
            Prompt::new(
                skill.id,
                Some(format!("[tier:{}] {}", skill.tier, skill.summary)),
                Some(vec![PromptArgument::new("topic")
                    .with_description("Optional niche or topic to tailor this SOP")
                    .with_required(false)]),
            )
            .with_title(skill.title)
        })
        .collect()
}
