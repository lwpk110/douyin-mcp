use douyin_mcp_common::{
    AnalyzeBreakdownRequest, BreakdownStep, CustomPlanPhase, CustomPlanRequest, CustomPlanResponse,
    SubscriptionTier, ViralBreakdownAnalysis,
};

/// Deterministic server-side generator for Douyin execution plans.
/// Operates exclusively on sanitized niche/goal/metrics inputs.
pub fn generate_custom_plan(
    req: &CustomPlanRequest,
    subscriber_tier: SubscriptionTier,
) -> CustomPlanResponse {
    let niche = req.niche.trim();
    let goal = req.goal.trim();
    let horizon_days = req.horizon_days.unwrap_or(14).clamp(7, 90);

    let mut baseline_diagnosis = Vec::new();
    let mut focus_lever = "前3秒钩子与收藏转发率双优化";

    if let Some(summary) = &req.account_summary {
        baseline_diagnosis.push(format!(
            "近周期统计样本 {} 条，平均点赞 {:.1}、评论 {:.1}、转发 {:.1}、收藏 {:.1}。",
            summary.video_count,
            summary.avg_digg_count,
            summary.avg_comment_count,
            summary.avg_share_count,
            summary.avg_collect_count
        ));
        if summary.avg_digg_count > 0.0 {
            let collect_ratio = summary.avg_collect_count / summary.avg_digg_count;
            let share_ratio = summary.avg_share_count / summary.avg_digg_count;
            if collect_ratio < 0.15 {
                baseline_diagnosis.push(
                    "收藏/点赞比偏低（<15%），说明干货密度或可保存清单结构仍有明显提升空间。"
                        .to_string(),
                );
                focus_lever = "增强可收藏清单、对比表格与步骤模板交付";
            } else {
                baseline_diagnosis.push(format!(
                    "收藏转化表现稳健（收藏/点赞比 {:.1}%），可放大同类实战拆解。",
                    collect_ratio * 100.0
                ));
            }
            if share_ratio < 0.08 {
                baseline_diagnosis.push(
                    "转发/点赞比偏低（<8%），建议在中后段增加社交货币金句与同伴提醒指令。"
                        .to_string(),
                );
            }
        }
        if !summary.top_themes.is_empty() {
            baseline_diagnosis.push(format!(
                "近期高表现主题：{}。",
                summary.top_themes.join(" / ")
            ));
        }
    } else {
        baseline_diagnosis
            .push("未传入历史互动基线，按冷启动/标准验证周期建立首轮数据基线。".to_string());
    }

    let phase1_end = (horizon_days / 3).max(3);
    let phase2_end = ((horizon_days * 2) / 3).max(phase1_end + 2);

    let phases = vec![
        CustomPlanPhase {
            phase_name: "阶段一：爆款模型校准与基线快照".to_string(),
            day_range: format!("Day 1 - Day {phase1_end}"),
            focus: format!("围绕「{niche}」拆解 3 条标杆样本并锁定 2 套开头钩子"),
            cadence: "每 2 天发布 1 条验证视频 + 每次发布后 24h 捕获快照".to_string(),
            deliverables: vec![
                "通过 douyin_video_breakdown + pro_analyze_breakdown 完成 3 条同垂类拆解"
                    .to_string(),
                format!("产出 3 条紧扣「{goal}」目标的强钩子脚本（35-50 秒节奏）"),
            ],
            target_kpis: vec![
                "5 秒完播留存 >= 45%".to_string(),
                "建立首份基线快照 (douyin_snapshot_capture)".to_string(),
            ],
        },
        CustomPlanPhase {
            phase_name: "阶段二：AB 钩子迭代与互动杠杆放大".to_string(),
            day_range: format!("Day {} - Day {phase2_end}", phase1_end + 1),
            focus: focus_lever.to_string(),
            cadence: "周更 3-4 条，同一主题测试不同前 3 秒开场".to_string(),
            deliverables: vec![
                "使用 douyin_snapshot_diff 识别赞评藏转飙升作品".to_string(),
                "将评论区高频疑问直接转为下一条选题的开场痛点".to_string(),
            ],
            target_kpis: vec![
                "收藏/点赞比提升至 >= 18%".to_string(),
                "评论区有效提问占比 >= 25%".to_string(),
            ],
        },
        CustomPlanPhase {
            phase_name: "阶段三：系列化专栏固化与转化收口".to_string(),
            day_range: format!("Day {} - Day {horizon_days}", phase2_end + 1),
            focus: format!("把验证有效的「{niche}」母题固化为连续系列内容"),
            cadence: "周更 3 条（2 条系列正片 + 1 条热点/答疑加餐）".to_string(),
            deliverables: vec![
                "固化系列合集命名与统一封面视觉标识".to_string(),
                "在结尾置顶引导自然过渡到「".to_string() + goal + "」",
            ],
            target_kpis: vec![
                "系列作品平均互动较基线提升 >= 30%".to_string(),
                "形成可复制的单周生产 SOP".to_string(),
            ],
        },
    ];

    let hook_formulas = vec![
        format!("反常识冲突：「做{niche}别再一上来就拼时长了，真正决定「{goal}」的其实只有前 3 秒这一个动作。」"),
        format!("结果前置法：「花 40 秒讲清楚，我们如何把「{niche}」单条收藏率拉高 2 倍，第三步直接抄走。」"),
        format!("避坑警告法：「90% 做{niche}卡在瓶颈的人，都在第一步犯了同一个隐形错误。」"),
    ];

    let next_actions = vec![
        "先调用 douyin_video_list 与 douyin_snapshot_capture 保存当前数据基线。".to_string(),
        "挑选 1 条高表现样本执行 douyin_video_breakdown，并用 pro_analyze_breakdown 拆解结构。"
            .to_string(),
        format!("按阶段一模板录制并验证首条「{niche}」测试脚本。"),
    ];

    CustomPlanResponse {
        subscriber_tier,
        niche: niche.to_string(),
        goal: goal.to_string(),
        horizon_days,
        positioning_angle: format!("以「{niche}」真实实操场景切入，用结构化模板达成「{goal}」"),
        baseline_diagnosis,
        phases,
        hook_formulas,
        next_actions,
    }
}

/// Deterministic 5-step viral video breakdown engine running fully offline.
pub fn analyze_viral_breakdown(
    req: &AnalyzeBreakdownRequest,
    subscriber_tier: SubscriptionTier,
) -> ViralBreakdownAnalysis {
    let text = req.transcript_text.trim();
    let effective_char_count = text.chars().filter(|c| !c.is_whitespace()).count();
    // Typical Chinese short-video speech pace ~4.2 chars/sec, minimum 5s.
    let estimated_duration_seconds = ((effective_char_count as f64) / 4.2).round().max(5.0) as u64;

    let sentences = split_sentences(text);
    let opening = sentences
        .first()
        .cloned()
        .unwrap_or_else(|| text.chars().take(36).collect());
    let middle = if sentences.len() > 2 {
        sentences[1..sentences.len() - 1].join("；")
    } else {
        sentences.get(1).cloned().unwrap_or_else(|| opening.clone())
    };
    let closing = sentences.last().cloned().unwrap_or_else(|| opening.clone());

    let mut hook_score: i32 = 62;
    let mut hook_signals = Vec::new();
    if contains_any(
        &opening,
        &[
            "别",
            "不要",
            "90%",
            "大多数",
            "误区",
            "秘密",
            "为什么",
            "千万",
            "真相",
            "竟",
            "?",
            "？",
        ],
    ) {
        hook_score += 18;
        hook_signals.push("首句包含反常识/痛点/疑问触发词");
    }
    if opening.chars().any(|c| c.is_ascii_digit()) {
        hook_score += 10;
        hook_signals.push("开头出现量化数字增强可信度");
    }
    if opening.chars().count() <= 38 {
        hook_score += 6;
        hook_signals.push("首句短促紧凑，适合 3 秒内说完");
    } else {
        hook_score -= 4;
        hook_signals.push("首句偏长，建议压缩至 25 字以内");
    }
    let hook_score = hook_score.clamp(35, 98) as u8;

    let mut engagement_signals = Vec::new();
    if let Some(stats) = &req.stats {
        engagement_signals.push(format!(
            "样本表现：点赞 {} / 评论 {} / 转发 {} / 收藏 {}",
            stats.digg_count, stats.comment_count, stats.share_count, stats.collect_count
        ));
        if stats.digg_count > 0 {
            let collect_rate = (stats.collect_count as f64) / (stats.digg_count as f64);
            let share_rate = (stats.share_count as f64) / (stats.digg_count as f64);
            if collect_rate >= 0.20 {
                engagement_signals
                    .push("高收藏驱动型（收藏/点赞 >= 20%），干货实用价值突出。".to_string());
            }
            if share_rate >= 0.12 {
                engagement_signals.push(
                    "高转发传播型（转发/点赞 >= 12%），具备社交共鸣或工具分享属性。".to_string(),
                );
            }
        }
    } else {
        engagement_signals.push("未附带公开互动指标，以下结构评估基于纯口播语义信号。".to_string());
    }

    let has_steps = contains_any(
        text,
        &[
            "第一", "第二", "第三", "首先", "其次", "最后", "步骤", "方法", "1.", "2.",
        ],
    );
    let has_cta = contains_any(
        &closing,
        &[
            "评论",
            "关注",
            "收藏",
            "点赞",
            "私信",
            "领",
            "打在公屏",
            "下期",
            "转发",
        ],
    );

    let niche_hint = req
        .niche
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("你的核心垂类");

    let five_step_breakdown = vec![
        BreakdownStep {
            step_number: 1,
            stage: "黄金前3秒钩子 (Hook)".to_string(),
            observation: format!(
                "开场语句：「{opening}」（信号：{}）",
                hook_signals.join("；")
            ),
            why_it_works: "在前 3 秒直接抛出冲突认知或具体收益，迫使观众暂停滑走。".to_string(),
            replication_tip: "翻拍时保留痛点/反差结构，将主语替换为目标受众最焦虑的当下场景。".to_string(),
        },
        BreakdownStep {
            step_number: 2,
            stage: "中段留存推进 (Retention)".to_string(),
            observation: if middle.is_empty() {
                "文本较短，开场后直接进入收口。".to_string()
            } else {
                format!(
                    "中段约 {} 字，结构化递进信号：{}。",
                    middle.chars().count(),
                    if has_steps { "明确分点推进" } else { "叙事连续推进" }
                )
            },
            why_it_works: "通过节奏切换与信息增量阻止观众在中段产生审美疲劳。".to_string(),
            replication_tip: "每 10 秒插入一句转折提示（如「但真正关键的是下一步」）配合画面景别变化。".to_string(),
        },
        BreakdownStep {
            step_number: 3,
            stage: "核心价值交付 (Value Delivery)".to_string(),
            observation: format!(
                "全篇有效口播 {effective_char_count} 字（预估 {estimated_duration_seconds} 秒），信息密度偏{}。",
                if effective_char_count >= 120 { "扎实" } else { "轻量" }
            ),
            why_it_works: "给出可执行方法或具体结果，直接驱动观众点击收藏以便复看。".to_string(),
            replication_tip: "提炼 1 个 3 步记忆口诀，并在画面 1/3 处同步打出关键词字幕卡。".to_string(),
        },
        BreakdownStep {
            step_number: 4,
            stage: "节奏与情绪锚点 (Pacing & Emotion)".to_string(),
            observation: "句子平均长度紧凑，具备口语化停顿与明确情绪落点。".to_string(),
            why_it_works: "口语短句降低了理解门槛，让刷视频状态下的大脑无需费力解码。".to_string(),
            replication_tip: "写稿后先大声通读一遍，把超过 18 个字的长句拆成两句并删去书面连接词。".to_string(),
        },
        BreakdownStep {
            step_number: 5,
            stage: "收口与互动引导 (CTA & Conversion)".to_string(),
            observation: format!(
                "结尾语句：「{closing}」（{}显性互动指令）",
                if has_cta { "包含" } else { "暂未发现强" }
            ),
            why_it_works: "在价值交付后的情绪高点给出单一明确动作，有效撬动评论与转发权重。".to_string(),
            replication_tip: "每次只放 1 个核心 CTA（二选一提问评论或收藏备用），避免多指令分散转化。".to_string(),
        },
    ];

    let reusable_opening_hooks = vec![
        format!("「做{niche_hint}千万别再盲目堆量了，今天这条把真正拉高转化的底层步骤拆给你看。」"),
        format!(
            "「同样做{niche_hint}，为什么有人一条收藏破千，有人发十条没水花？差距就在开头这句。」"
        ),
        format!("「建议先收藏！围绕{niche_hint}最容易踩坑的 3 个细节，1 分钟一次讲透。」"),
    ];

    let cta_templates = vec![
        "「你现在最卡哪一步？把关键词打在评论区，我按高频问题出下期拆解。」".to_string(),
        "「先点个收藏防走丢，下次拍同款前对照检查一遍。」".to_string(),
        "「把这条转给正在做同类内容的朋友，少踩一次坑。」".to_string(),
    ];

    ViralBreakdownAnalysis {
        subscriber_tier,
        effective_char_count,
        estimated_duration_seconds,
        hook_score,
        engagement_signals,
        five_step_breakdown,
        reusable_opening_hooks,
        cta_templates,
    }
}

fn split_sentences(text: &str) -> Vec<String> {
    text.split(['。', '！', '？', '!', '?', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}
