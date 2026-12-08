use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{BrowserError, BrowserResult};

/// Default version tag for the built-in Douyin Creator Center selector ruleset.
pub const DEFAULT_RULESET_VERSION: &str = "v1";

/// Default Douyin Creator Center content management page URL.
pub const CREATOR_MANAGE_URL: &str = "https://creator.douyin.com/creator-micro/content/manage";

/// Default URL path marker indicating the Creator Center content management page.
pub const CREATOR_MANAGE_URL_MARKER: &str = "/creator-micro/content/manage";

/// A single layered element locator candidate.
///
/// Resolution always prioritizes [`SelectorCandidate::Semantic`] (ARIA role +
/// visible text / accessible label) before falling back to
/// [`SelectorCandidate::Css`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "strategy", rename_all = "snake_case")]
pub enum SelectorCandidate {
    /// Layer 1: Semantic ARIA role and/or visible text match.
    Semantic {
        /// Optional ARIA role or semantic element type (e.g. `"button"`, `"textbox"`, `"option"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        /// Visible text, `aria-label`, or `placeholder` substring (or exact match when `exact` is true).
        text: String,
        /// When `true`, requires an exact trimmed text match rather than substring containment.
        #[serde(default)]
        exact: bool,
    },
    /// Layer 2: Structural CSS selector fallback.
    Css { selector: String },
}

impl SelectorCandidate {
    /// Construct a substring-matching semantic candidate with an optional ARIA role.
    pub fn semantic(role: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Semantic {
            role: Some(role.into()),
            text: text.into(),
            exact: false,
        }
    }

    /// Construct an exact-matching semantic candidate with an ARIA role.
    pub fn semantic_exact(role: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Semantic {
            role: Some(role.into()),
            text: text.into(),
            exact: true,
        }
    }

    /// Construct a role-agnostic visible text semantic candidate.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Semantic {
            role: None,
            text: text.into(),
            exact: false,
        }
    }

    /// Construct a CSS fallback candidate.
    pub fn css(selector: impl Into<String>) -> Self {
        Self::Css {
            selector: selector.into(),
        }
    }

    /// Returns `true` if this candidate uses the semantic (layer 1) strategy.
    pub fn is_semantic(&self) -> bool {
        matches!(self, Self::Semantic { .. })
    }

    /// Human-readable description for step traces and diagnostics.
    pub fn describe(&self) -> String {
        match self {
            Self::Semantic {
                role: Some(role),
                text,
                exact: true,
            } => format!("semantic(role={role}, exact={text:?})"),
            Self::Semantic {
                role: Some(role),
                text,
                exact: false,
            } => format!("semantic(role={role}, text={text:?})"),
            Self::Semantic {
                role: None,
                text,
                exact: true,
            } => format!("semantic(exact={text:?})"),
            Self::Semantic {
                role: None,
                text,
                exact: false,
            } => format!("semantic(text={text:?})"),
            Self::Css { selector } => format!("css({selector})"),
        }
    }
}

/// Return candidates ordered strictly by layer: all [`SelectorCandidate::Semantic`]
/// candidates first (preserving relative order), followed by all
/// [`SelectorCandidate::Css`] fallback candidates.
pub fn order_candidates_layered(candidates: &[SelectorCandidate]) -> Vec<&SelectorCandidate> {
    let mut ordered = Vec::with_capacity(candidates.len());
    ordered.extend(candidates.iter().filter(|c| c.is_semantic()));
    ordered.extend(candidates.iter().filter(|c| !c.is_semantic()));
    ordered
}

/// Result of resolving a candidate list against the active browser page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedElement {
    /// The winning candidate (semantic preferred over CSS).
    pub candidate: SelectorCandidate,
    /// Concrete handle/selector usable with driver interaction primitives
    /// (`scroll_into_view`, `element_center`, `click_selector`, `upload_files`).
    pub handle: String,
}

/// Externalizable, versioned selector & page-marker ruleset for `creator.douyin.com`.
///
/// Can be serialized to/from JSON so UI changes on Douyin Creator Center can be
/// hot-fixed via an external override file without recompiling the binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectorRuleset {
    /// Ruleset schema/content version (e.g. `"v1"`).
    pub version: String,

    // --- Stage 1: Stale draft prompt ---
    /// Page text markers indicating an unpublished stale draft dialog.
    pub stale_draft_prompt_markers: Vec<String>,
    /// Button to discard a stale unpublished draft (e.g. `放弃`).
    pub stale_draft_discard_button: Vec<SelectorCandidate>,

    // --- Stage 2: Video file upload & editor readiness ---
    /// File input element for uploading the local video file.
    pub upload_file_input: Vec<SelectorCandidate>,
    /// Page text markers confirming the publish editor form is ready after upload.
    pub editor_ready_markers: Vec<String>,

    // --- Stage 3: Title, caption & hashtag pills ---
    /// Title input control.
    pub title_input: Vec<SelectorCandidate>,
    /// Contenteditable caption / description editor.
    pub caption_editor: Vec<SelectorCandidate>,
    /// Topic / hashtag autocomplete suggestion pill item in dropdown.
    pub hashtag_dropdown_item: Vec<SelectorCandidate>,

    // --- Stage 4: Publish Assistant (「发文助手」) & dual-cover remediation ---
    /// Publish Assistant panel container/header.
    pub publish_assistant_panel: Vec<SelectorCandidate>,
    /// Markers indicating missing horizontal/vertical dual cover (`横/竖双封面缺失`).
    pub dual_cover_missing_markers: Vec<String>,
    /// Button to open cover selection modal (`选择封面`).
    pub select_cover_button: Vec<SelectorCandidate>,
    /// Control inside cover modal to set horizontal cover (`设置横封面`).
    pub set_horizontal_cover_button: Vec<SelectorCandidate>,
    /// Control inside cover modal to set vertical cover (`设置竖封面`).
    pub set_vertical_cover_button: Vec<SelectorCandidate>,
    /// Confirmation button inside cover modal (`完成`).
    pub cover_modal_done_button: Vec<SelectorCandidate>,
    /// Button to re-run Publish Assistant inspection (`重新检测`).
    pub recheck_button: Vec<SelectorCandidate>,
    /// All markers that MUST be present for Publish Assistant to pass.
    pub assistant_pass_markers: Vec<String>,
    /// Markers indicating an unrecoverable Publish Assistant issue that requires human intervention.
    pub assistant_unrecoverable_markers: Vec<String>,

    // --- Stage 5: Publish & verification ---
    /// Primary publish submission button (`发布`).
    pub publish_button: Vec<SelectorCandidate>,
    /// Full URL of the Creator Center content management page.
    pub manage_page_url: String,
    /// URL substring identifying the Creator Center content management page.
    pub manage_page_url_marker: String,
    /// Text markers confirming successful publication.
    pub publish_success_markers: Vec<String>,

    // --- Risk control / CAPTCHA / SMS challenge markers ---
    /// Page text markers indicating risk-control, CAPTCHA, slider, or SMS verification.
    pub risk_control_text_markers: Vec<String>,
    /// URL markers indicating risk-control or verification challenge pages.
    pub risk_control_url_markers: Vec<String>,
}

impl Default for SelectorRuleset {
    fn default() -> Self {
        Self::default_v1()
    }
}

impl SelectorRuleset {
    /// Built-in default `v1` selector ruleset for `creator.douyin.com`.
    pub fn default_v1() -> Self {
        Self {
            version: DEFAULT_RULESET_VERSION.to_string(),

            stale_draft_prompt_markers: vec![
                "继续编辑".to_string(),
                "未发布草稿".to_string(),
                "有未发布的草稿".to_string(),
                "发现未发布草稿".to_string(),
            ],
            stale_draft_discard_button: vec![
                SelectorCandidate::semantic_exact("button", "放弃"),
                SelectorCandidate::semantic("button", "放弃草稿"),
                SelectorCandidate::semantic("button", "丢弃"),
                SelectorCandidate::css("button[data-testid='discard-draft']"),
                SelectorCandidate::css(".semi-modal-footer button:not(.semi-button-primary)"),
            ],

            upload_file_input: vec![
                SelectorCandidate::semantic("file_input", "选择文件"),
                SelectorCandidate::css("input[type='file'][accept*='video']"),
                SelectorCandidate::css("input[type='file']"),
            ],
            editor_ready_markers: vec![
                "作品标题".to_string(),
                "填写作品标题".to_string(),
                "添加作品简介".to_string(),
                "作品描述".to_string(),
                "发文助手".to_string(),
            ],

            title_input: vec![
                SelectorCandidate::semantic("textbox", "填写作品标题"),
                SelectorCandidate::semantic("textbox", "作品标题"),
                SelectorCandidate::semantic("textbox", "标题"),
                SelectorCandidate::css("input[placeholder*='作品标题']"),
                SelectorCandidate::css("input[placeholder*='标题']"),
                SelectorCandidate::css("input[maxlength='30']"),
            ],
            caption_editor: vec![
                SelectorCandidate::semantic("textbox", "添加作品简介"),
                SelectorCandidate::semantic("textbox", "作品简介"),
                SelectorCandidate::semantic("textbox", "作品描述"),
                SelectorCandidate::css(".zone-container[contenteditable='true']"),
                SelectorCandidate::css("[data-placeholder*='作品简介'][contenteditable='true']"),
                SelectorCandidate::css("[contenteditable='true']"),
            ],
            hashtag_dropdown_item: vec![
                SelectorCandidate::semantic("option", "#"),
                SelectorCandidate::semantic("listitem", "#"),
                SelectorCandidate::css("[role='option']"),
                SelectorCandidate::css(".mention-suggest-item"),
                SelectorCandidate::css("[class*='topic'] [class*='item']"),
            ],

            publish_assistant_panel: vec![
                SelectorCandidate::text("发文助手"),
                SelectorCandidate::css("[data-testid='publish-assistant']"),
                SelectorCandidate::css("[class*='assistant']"),
            ],
            dual_cover_missing_markers: vec![
                "横/竖双封面缺失".to_string(),
                "双封面缺失".to_string(),
                "缺少横封面".to_string(),
                "缺少竖封面".to_string(),
            ],
            select_cover_button: vec![
                SelectorCandidate::semantic("button", "选择封面"),
                SelectorCandidate::semantic("button", "设置封面"),
                SelectorCandidate::css("button[data-testid='select-cover']"),
                SelectorCandidate::css("[class*='cover'] button"),
            ],
            set_horizontal_cover_button: vec![
                SelectorCandidate::semantic("button", "设置横封面"),
                SelectorCandidate::semantic("tab", "设置横封面"),
                SelectorCandidate::text("设置横封面"),
                SelectorCandidate::css("[data-testid='set-horizontal-cover']"),
                SelectorCandidate::css("[class*='horizontal'][class*='cover']"),
            ],
            set_vertical_cover_button: vec![
                SelectorCandidate::semantic("button", "设置竖封面"),
                SelectorCandidate::semantic("tab", "设置竖封面"),
                SelectorCandidate::text("设置竖封面"),
                SelectorCandidate::css("[data-testid='set-vertical-cover']"),
                SelectorCandidate::css("[class*='vertical'][class*='cover']"),
            ],
            cover_modal_done_button: vec![
                SelectorCandidate::semantic_exact("button", "完成"),
                SelectorCandidate::semantic_exact("button", "确定"),
                SelectorCandidate::css("button[data-testid='cover-done']"),
                SelectorCandidate::css(".semi-modal-footer button.semi-button-primary"),
            ],
            recheck_button: vec![
                SelectorCandidate::semantic("button", "重新检测"),
                SelectorCandidate::text("重新检测"),
                SelectorCandidate::css("button[data-testid='recheck']"),
                SelectorCandidate::css("[class*='recheck']"),
            ],
            assistant_pass_markers: vec!["作品未见异常".to_string(), "封面检测通过".to_string()],
            assistant_unrecoverable_markers: vec![
                "作品存在异常".to_string(),
                "检测到异常".to_string(),
                "违规".to_string(),
                "违反社区自律公约".to_string(),
                "版权风险".to_string(),
                "涉嫌侵权".to_string(),
                "无法发布".to_string(),
                "不支持发布".to_string(),
                "审核不通过".to_string(),
            ],

            publish_button: vec![
                SelectorCandidate::semantic_exact("button", "发布"),
                SelectorCandidate::semantic("button", "高清发布"),
                SelectorCandidate::css("button[data-testid='publish-btn']"),
                SelectorCandidate::css(".content-confirm-container button.semi-button-primary"),
                SelectorCandidate::css("button[class*='publish']"),
            ],
            manage_page_url: CREATOR_MANAGE_URL.to_string(),
            manage_page_url_marker: CREATOR_MANAGE_URL_MARKER.to_string(),
            publish_success_markers: vec![
                "发布成功".to_string(),
                "作品管理".to_string(),
                "已发布".to_string(),
            ],

            risk_control_text_markers: vec![
                "安全验证".to_string(),
                "滑块".to_string(),
                "滑动验证".to_string(),
                "拖动滑块".to_string(),
                "请完成以下验证".to_string(),
                "请完成安全验证".to_string(),
                "请完成验证".to_string(),
                "人机验证".to_string(),
                "图形验证".to_string(),
                "图形验证码".to_string(),
                "短信验证".to_string(),
                "二次验证".to_string(),
                "身份验证".to_string(),
                "账号存在安全风险".to_string(),
                "账号异常".to_string(),
                "访问受限".to_string(),
                "访问频繁".to_string(),
                "操作过于频繁".to_string(),
                "风控".to_string(),
                "verify you are human".to_string(),
                "captcha".to_string(),
            ],
            risk_control_url_markers: vec![
                "verifycenter".to_string(),
                "captcha".to_string(),
                "security-check".to_string(),
                "risk-control".to_string(),
                "/verify/".to_string(),
            ],
        }
    }

    /// Deserialize a [`SelectorRuleset`] from a JSON string and validate required fields.
    pub fn from_json_str(raw: &str) -> BrowserResult<Self> {
        let ruleset: Self = serde_json::from_str(raw)
            .map_err(|e| BrowserError::InvalidSelectorRuleset(format!("invalid JSON: {e}")))?;
        ruleset.validate()?;
        Ok(ruleset)
    }

    /// Load and validate an external [`SelectorRuleset`] from a JSON file.
    pub fn load_from_file(path: &Path) -> BrowserResult<Self> {
        let content = fs::read_to_string(path).map_err(|e| {
            BrowserError::InvalidSelectorRuleset(format!(
                "failed to read ruleset '{}': {e}",
                path.display()
            ))
        })?;
        Self::from_json_str(&content)
    }

    /// Serialize this ruleset to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> BrowserResult<String> {
        serde_json::to_string_pretty(self).map_err(|e| {
            BrowserError::InvalidSelectorRuleset(format!("failed to serialize ruleset: {e}"))
        })
    }

    /// Validate that core ruleset fields are non-empty.
    pub fn validate(&self) -> BrowserResult<()> {
        if self.version.trim().is_empty() {
            return Err(BrowserError::InvalidSelectorRuleset(
                "version must not be empty".to_string(),
            ));
        }
        if self.upload_file_input.is_empty() {
            return Err(BrowserError::InvalidSelectorRuleset(
                "upload_file_input must contain at least one candidate".to_string(),
            ));
        }
        if self.publish_button.is_empty() {
            return Err(BrowserError::InvalidSelectorRuleset(
                "publish_button must contain at least one candidate".to_string(),
            ));
        }
        if self.manage_page_url_marker.trim().is_empty() {
            return Err(BrowserError::InvalidSelectorRuleset(
                "manage_page_url_marker must not be empty".to_string(),
            ));
        }
        Ok(())
    }

    /// Check whether a URL or visible page text contains any risk-control / CAPTCHA marker.
    ///
    /// Returns the matched marker string when detected.
    pub fn detect_risk_control(&self, url: &str, page_text: &str) -> Option<String> {
        let url_lower = url.to_ascii_lowercase();
        if let Some(marker) = self
            .risk_control_url_markers
            .iter()
            .find(|m| url_lower.contains(&m.to_ascii_lowercase()))
        {
            return Some(format!("risk-control URL marker: {marker}"));
        }

        let text_lower = page_text.to_ascii_lowercase();
        if let Some(marker) = self.risk_control_text_markers.iter().find(|m| {
            page_text.contains(m.as_str()) || text_lower.contains(&m.to_ascii_lowercase())
        }) {
            return Some(format!("risk-control text marker: {marker}"));
        }

        None
    }
}
