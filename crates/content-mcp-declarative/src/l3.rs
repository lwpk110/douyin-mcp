use async_trait::async_trait;
use content_mcp_core::{CoreError, CoreResult};
use serde_json::{Map, Value};

use crate::manifest::DomStepDef;
use crate::template::TemplateContext;

/// Driver abstraction for executing L3 declarative DOM fallback steps.
///
/// Implementations may wrap a real CDP browser session or a deterministic test mock.
#[async_trait]
pub trait DomDriver: Send + Sync {
    async fn goto(&self, url: &str) -> CoreResult<()>;
    async fn wait_selector(&self, selector: &str, timeout_ms: u64) -> CoreResult<()>;
    async fn fill(&self, selector: &str, value: &str) -> CoreResult<()>;
    async fn click(&self, selector: &str) -> CoreResult<()>;
    async fn upload_file(&self, selector: &str, file_path: &str) -> CoreResult<()>;
    async fn extract_text(&self, selector: &str) -> CoreResult<String>;
    async fn detect_captcha_or_risk(
        &self,
        selectors: &[String],
        keywords: &[String],
    ) -> CoreResult<Option<String>>;
}

/// Executes L3 declarative DOM steps.
///
/// Hard compliance rule: whenever `DetectCaptchaOrRisk` reports a hit, execution
/// immediately stops with [`CoreError::InterventionRequired`] (no bypass/retry).
pub struct L3DomRunner;

impl L3DomRunner {
    pub async fn execute_steps(
        driver: &dyn DomDriver,
        steps: &[DomStepDef],
        ctx: &mut TemplateContext,
    ) -> CoreResult<Map<String, Value>> {
        if steps.is_empty() {
            return Err(CoreError::TierUnavailable(
                "no L3 DOM fallback steps defined".into(),
            ));
        }
        let mut extracted = Map::new();
        for step in steps {
            match step {
                DomStepDef::Goto { url } => {
                    let rendered = ctx.render_str(url)?;
                    driver.goto(&rendered).await?;
                }
                DomStepDef::WaitSelector {
                    selector,
                    timeout_ms,
                } => {
                    let rendered = ctx.render_str(selector)?;
                    driver.wait_selector(&rendered, *timeout_ms).await?;
                }
                DomStepDef::Fill { selector, value } => {
                    let sel = ctx.render_str(selector)?;
                    let val = ctx.render_str(value)?;
                    driver.fill(&sel, &val).await?;
                }
                DomStepDef::Click { selector } => {
                    let sel = ctx.render_str(selector)?;
                    driver.click(&sel).await?;
                }
                DomStepDef::UploadFile {
                    selector,
                    file_path,
                } => {
                    let sel = ctx.render_str(selector)?;
                    let path = ctx.render_str(file_path)?;
                    driver.upload_file(&sel, &path).await?;
                }
                DomStepDef::ExtractText { selector, save_as } => {
                    let sel = ctx.render_str(selector)?;
                    let text = driver.extract_text(&sel).await?;
                    extracted.insert(save_as.clone(), Value::String(text));
                }
                DomStepDef::DetectCaptchaOrRisk {
                    selectors,
                    keywords,
                } => {
                    if let Some(reason) = driver.detect_captcha_or_risk(selectors, keywords).await?
                    {
                        return Err(CoreError::InterventionRequired(format!(
                            "captcha or risk-control detected: {reason}; suspended for manual takeover"
                        )));
                    }
                }
            }
        }
        ctx.set_step_outputs("dom", extracted.clone());
        Ok(extracted)
    }
}
