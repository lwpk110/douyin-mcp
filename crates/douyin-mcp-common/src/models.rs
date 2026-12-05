use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::CommonError;

/// Subscription tiers supported by `douyin-mcp-cloud`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum SubscriptionTier {
    Free,
    Pro,
    Enterprise,
}

impl SubscriptionTier {
    /// Returns `true` when `self` satisfies `required`.
    pub fn has_access(self, required: SubscriptionTier) -> bool {
        self >= required
    }

    /// Lowercase wire identifier for this tier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Pro => "pro",
            Self::Enterprise => "enterprise",
        }
    }
}

impl fmt::Display for SubscriptionTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SubscriptionTier {
    type Err = CommonError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "free" => Ok(Self::Free),
            "pro" => Ok(Self::Pro),
            "enterprise" => Ok(Self::Enterprise),
            other => Err(CommonError::Validation(format!(
                "unknown subscription tier '{other}'"
            ))),
        }
    }
}

/// Catalog metadata for a cloud Skill (never includes full SOP body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillSummary {
    pub id: String,
    pub title: String,
    pub tier: SubscriptionTier,
    pub summary: String,
    pub tags: Vec<String>,
    pub accessible: bool,
}

/// Response returned by `pro_list_skills`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillCatalogResponse {
    pub subscriber_tier: SubscriptionTier,
    pub remaining_quota: u32,
    pub quota_limit: u32,
    pub skills: Vec<SkillSummary>,
}

/// Full cloud Skill SOP document returned by `pro_load_skill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillDocument {
    pub id: String,
    pub title: String,
    pub tier: SubscriptionTier,
    pub summary: String,
    pub sop_markdown: String,
    pub checklist: Vec<String>,
    pub remaining_quota: u32,
    pub quota_limit: u32,
}

/// Strictly sanitized account metrics safe for cloud transfer (zero tokens/PII).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SanitizedAccountSummary {
    pub video_count: u64,
    pub avg_digg_count: f64,
    pub avg_comment_count: f64,
    pub avg_share_count: f64,
    pub avg_collect_count: f64,
    pub top_themes: Vec<String>,
}

/// Input parameters for generating a tailored Douyin content/growth plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CustomPlanRequest {
    /// Content niche or vertical (e.g., "AI效率工具", "本地探店", "知识科普").
    pub niche: String,
    /// Primary creator/business goal (e.g., "提升完播率与收藏转化", "涨粉获客").
    pub goal: String,
    /// Optional sanitized metrics summary from recent local videos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_summary: Option<SanitizedAccountSummary>,
    /// Optional planning horizon in days (default: 14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizon_days: Option<u32>,
}

/// One phased execution block in a generated Douyin growth plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CustomPlanPhase {
    pub phase_name: String,
    pub day_range: String,
    pub focus: String,
    pub cadence: String,
    pub deliverables: Vec<String>,
    pub target_kpis: Vec<String>,
}

/// Structured server-generated Douyin execution plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CustomPlanResponse {
    pub subscriber_tier: SubscriptionTier,
    pub niche: String,
    pub goal: String,
    pub horizon_days: u32,
    pub positioning_angle: String,
    pub baseline_diagnosis: Vec<String>,
    pub phases: Vec<CustomPlanPhase>,
    pub hook_formulas: Vec<String>,
    pub next_actions: Vec<String>,
}

/// Public engagement counters safe for cloud analysis transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublicVideoStats {
    #[serde(default)]
    pub play_count: Option<u64>,
    #[serde(default)]
    pub digg_count: u64,
    #[serde(default)]
    pub comment_count: u64,
    #[serde(default)]
    pub share_count: u64,
    #[serde(default)]
    pub collect_count: u64,
}

/// Request payload for `pro_analyze_breakdown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnalyzeBreakdownRequest {
    /// Clean spoken transcript text (never raw credentials/PII).
    pub transcript_text: String,
    /// Optional video title / description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional public engagement counters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<PublicVideoStats>,
    /// Optional niche context for hook adaptation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub niche: Option<String>,
}

/// Single step in the 5-step viral breakdown structure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BreakdownStep {
    pub step_number: u8,
    pub stage: String,
    pub observation: String,
    pub why_it_works: String,
    pub replication_tip: String,
}

/// Structured viral video breakdown output from `pro_analyze_breakdown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViralBreakdownAnalysis {
    pub subscriber_tier: SubscriptionTier,
    pub effective_char_count: usize,
    pub estimated_duration_seconds: u64,
    pub hook_score: u8,
    pub engagement_signals: Vec<String>,
    pub five_step_breakdown: Vec<BreakdownStep>,
    pub reusable_opening_hooks: Vec<String>,
    pub cta_templates: Vec<String>,
}

/// Standardized public video stats returned by local CLI wrappers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VideoStats {
    #[serde(default)]
    pub play_count: Option<u64>,
    #[serde(default)]
    pub digg_count: u64,
    #[serde(default)]
    pub comment_count: u64,
    #[serde(default)]
    pub share_count: u64,
    #[serde(default)]
    pub collect_count: u64,
}

/// Normalized Douyin video metadata item (zero auth credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VideoItem {
    pub aweme_id: String,
    pub desc: String,
    pub create_time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_reason: Option<String>,
    #[serde(default)]
    pub stats: VideoStats,
}

/// Normalized paginated video list response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VideoListResult {
    pub items: Vec<VideoItem>,
    pub cursor: Option<String>,
    pub has_more: bool,
    pub filtered_count: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub filtered_reasons: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
}

/// Availability status for a video transcript query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptStatus {
    Available,
    Missing,
    Restricted,
    Empty,
}

/// Normalized video text/transcript result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TranscriptResult {
    pub item_id: String,
    pub transcript_status: TranscriptStatus,
    pub raw_high_quality_text: String,
    pub spoken_text: String,
    pub frame_urls: Vec<String>,
    pub effective_char_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err_no: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err_msg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
}

/// Runtime capability matrix probed from `douyin-open-cli`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityMatrix {
    pub cli_version: String,
    pub cli_path: String,
    pub auth_login: bool,
    pub auth_status: bool,
    pub auth_logout: bool,
    pub video_list: bool,
    pub video_text: bool,
    pub user_favorites: bool,
    pub supports_write_commands: bool,
    pub discovered_commands: Vec<String>,
}

/// Sanitized snapshot persisted locally for engagement delta tracking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotRecord {
    pub snapshot_id: String,
    pub captured_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub video_count: usize,
    pub videos: Vec<VideoItem>,
}

/// Lightweight summary metadata for `douyin://snapshots/latest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotMeta {
    pub snapshot_id: String,
    pub captured_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub video_count: usize,
    pub total_digg: u64,
    pub total_comment: u64,
    pub total_share: u64,
    pub total_collect: u64,
}

/// Per-video engagement delta between two snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VideoDelta {
    pub aweme_id: String,
    pub desc: String,
    pub is_new: bool,
    pub is_surging: bool,
    pub digg_delta: i64,
    pub comment_delta: i64,
    pub share_delta: i64,
    pub collect_delta: i64,
    pub current_stats: VideoStats,
}

/// Diff report returned by `douyin_snapshot_diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotDiff {
    pub baseline_snapshot_id: String,
    pub current_snapshot_id: String,
    pub baseline_captured_at: DateTime<Utc>,
    pub current_captured_at: DateTime<Utc>,
    pub new_video_count: usize,
    pub surging_video_count: usize,
    pub total_digg_delta: i64,
    pub total_comment_delta: i64,
    pub total_share_delta: i64,
    pub total_collect_delta: i64,
    pub deltas: Vec<VideoDelta>,
}
