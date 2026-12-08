use std::path::PathBuf;

use async_trait::async_trait;

use crate::error::BrowserResult;
use crate::selectors::{ResolvedElement, SelectorCandidate};

/// Abstraction over a browser automation session.
///
/// Phase 1 established navigation, page inspection, and baseline interaction hooks.
/// Phase 2 extends the trait with low-level pointer, keyboard, scrolling, and
/// layered semantic/CSS lookup primitives required for human-like interaction
/// and resilient Creator Center publishing.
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

    /// Capture a concise, sanitized accessibility & interactive element summary
    /// for diagnostics and semantic lookup.
    async fn accessibility_summary(&self) -> BrowserResult<String>;

    /// Capture a PNG screenshot of the active viewport.
    async fn screenshot_png(&self) -> BrowserResult<Vec<u8>>;

    /// Click the first element matching `selector`.
    async fn click_selector(&self, selector: &str) -> BrowserResult<()>;

    /// Attach local `files` to a file input element matching `selector`.
    async fn upload_files(&self, selector: &str, files: &[PathBuf]) -> BrowserResult<()>;

    /// Scroll the first element matching `selector` into the visible viewport.
    async fn scroll_into_view(&self, selector: &str) -> BrowserResult<()>;

    /// Return the viewport-relative center `(x, y)` coordinates of the element matching `selector`.
    async fn element_center(&self, selector: &str) -> BrowserResult<(f64, f64)>;

    /// Move the virtual mouse pointer to viewport coordinates `(x, y)`.
    async fn move_mouse(&self, x: f64, y: f64) -> BrowserResult<()>;

    /// Dispatch a primary mouse click at viewport coordinates `(x, y)`.
    async fn click_at(&self, x: f64, y: f64) -> BrowserResult<()>;

    /// Type a single character (or grapheme) into the currently focused element.
    async fn type_char(&self, ch: &str) -> BrowserResult<()>;

    /// Press a named key (e.g. `"Enter"`, `"Escape"`, `"Backspace"`, `"Space"`).
    async fn press_key(&self, key: &str) -> BrowserResult<()>;

    /// Clear the currently focused input or contenteditable element.
    async fn clear_active_input(&self) -> BrowserResult<()>;

    /// Resolve the first matching element from `selectors`, strictly prioritizing
    /// semantic ARIA/role/text candidates before CSS selector fallbacks.
    async fn find_first_selector(
        &self,
        selectors: &[SelectorCandidate],
    ) -> BrowserResult<Option<ResolvedElement>>;

    /// Close or detach the underlying browser session cleanly.
    async fn close(&self) -> BrowserResult<()>;
}
