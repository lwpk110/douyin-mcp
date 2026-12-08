use std::path::PathBuf;

use async_trait::async_trait;

use crate::error::BrowserResult;

/// Abstraction over a browser automation session.
///
/// Phase 1 provides navigation, page inspection, and baseline interaction hooks
/// so downstream phases (Phase 2 human-like publisher, Phase 3 async job state
/// machine & MCP tools) can compose cleanly and unit tests can run against
/// [`crate::MockBrowserDriver`].
#[async_trait]
pub trait BrowserDriver: Send + Sync {
    /// Navigate the active page to `url`.
    async fn goto(&self, url: &str) -> BrowserResult<()>;

    /// Return the current URL of the active page.
    async fn current_url(&self) -> BrowserResult<String>;

    /// Return the visible body text of the active page (`document.body.innerText`).
    async fn page_text(&self) -> BrowserResult<String>;

    /// Return `true` if at least one element matches the CSS `selector`.
    async fn query_exists(&self, selector: &str) -> BrowserResult<bool>;

    /// Evaluate a JavaScript expression and coerce its result to `bool`.
    async fn evaluate_bool(&self, js_expression: &str) -> BrowserResult<bool>;

    /// Capture a sanitized accessibility / DOM summary snapshot of the active page.
    ///
    /// Implementations must never include raw cookies, session storage, or tokens.
    async fn accessibility_snapshot(&self) -> BrowserResult<String>;

    /// Capture a PNG screenshot of the active viewport.
    async fn screenshot_png(&self) -> BrowserResult<Vec<u8>>;

    /// Click the first element matching `selector`.
    async fn click_selector(&self, selector: &str) -> BrowserResult<()>;

    /// Attach local `files` to a file input element matching `selector`.
    async fn upload_files(&self, selector: &str, files: &[PathBuf]) -> BrowserResult<()>;

    /// Close or detach the underlying browser session cleanly.
    async fn close(&self) -> BrowserResult<()>;
}
