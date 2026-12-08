use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::driver::BrowserDriver;
use crate::error::{BrowserError, BrowserResult};

/// A scripted page observation returned by [`MockBrowserDriver`].
#[derive(Debug, Clone)]
pub struct MockPageState {
    pub url: String,
    pub page_text: String,
    pub existing_selectors: Vec<String>,
    pub accessibility_snapshot: String,
    pub screenshot_png: Vec<u8>,
}

impl MockPageState {
    pub fn new(url: impl Into<String>, page_text: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            page_text: page_text.into(),
            existing_selectors: Vec::new(),
            accessibility_snapshot: String::new(),
            screenshot_png: vec![0x89, b'P', b'N', b'G'],
        }
    }

    pub fn with_selector(mut self, selector: impl Into<String>) -> Self {
        self.existing_selectors.push(selector.into());
        self
    }

    pub fn with_accessibility_snapshot(mut self, snapshot: impl Into<String>) -> Self {
        self.accessibility_snapshot = snapshot.into();
        self
    }
}

#[derive(Debug, Default)]
struct MockInner {
    /// Scripted sequence of states. Each call to `current_url()` advances to
    /// the next state if more than one remains; the last state is sticky.
    states: VecDeque<MockPageState>,
    current: Option<MockPageState>,
    eval_results: HashMap<String, bool>,
    visited_urls: Vec<String>,
    clicked_selectors: Vec<String>,
    uploaded_files: Vec<(String, Vec<PathBuf>)>,
    closed: bool,
}

/// Deterministic in-memory [`BrowserDriver`] for unit and state-machine tests.
#[derive(Debug, Default)]
pub struct MockBrowserDriver {
    inner: Mutex<MockInner>,
}

impl MockBrowserDriver {
    /// Create a mock driver with a single static page state.
    pub fn with_state(state: MockPageState) -> Self {
        Self::with_states(vec![state])
    }

    /// Create a mock driver with a scripted sequence of page states.
    ///
    /// Each `current_url()` call consumes the next queued state until only the
    /// final state remains, which then repeats for subsequent inspections.
    pub fn with_states(states: impl IntoIterator<Item = MockPageState>) -> Self {
        let queue: VecDeque<MockPageState> = states.into_iter().collect();
        let initial = queue.front().cloned();
        Self {
            inner: Mutex::new(MockInner {
                states: queue,
                current: initial,
                ..MockInner::default()
            }),
        }
    }

    /// Register a fixed boolean return value for a specific JS expression.
    pub fn set_eval_result(&self, js_expression: impl Into<String>, value: bool) {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        inner.eval_results.insert(js_expression.into(), value);
    }

    pub fn visited_urls(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .visited_urls
            .clone()
    }

    pub fn clicked_selectors(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .clicked_selectors
            .clone()
    }

    pub fn uploaded_files(&self) -> Vec<(String, Vec<PathBuf>)> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .uploaded_files
            .clone()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.lock().expect("mock lock poisoned").closed
    }
}

#[async_trait]
impl BrowserDriver for MockBrowserDriver {
    async fn goto(&self, url: &str) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        inner.visited_urls.push(url.to_string());
        Ok(())
    }

    async fn current_url(&self) -> BrowserResult<String> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        if let Some(next) = inner.states.pop_front() {
            inner.current = Some(next);
        }
        Ok(inner
            .current
            .as_ref()
            .map(|s| s.url.clone())
            .unwrap_or_else(|| "about:blank".to_string()))
    }

    async fn page_text(&self) -> BrowserResult<String> {
        let inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        Ok(inner
            .current
            .as_ref()
            .map(|s| s.page_text.clone())
            .unwrap_or_default())
    }

    async fn query_exists(&self, selector: &str) -> BrowserResult<bool> {
        let inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        Ok(inner
            .current
            .as_ref()
            .is_some_and(|s| s.existing_selectors.iter().any(|sel| sel == selector)))
    }

    async fn evaluate_bool(&self, js_expression: &str) -> BrowserResult<bool> {
        let inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        Ok(inner
            .eval_results
            .get(js_expression)
            .copied()
            .unwrap_or(false))
    }

    async fn accessibility_snapshot(&self) -> BrowserResult<String> {
        let inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        Ok(inner
            .current
            .as_ref()
            .map(|s| s.accessibility_snapshot.clone())
            .unwrap_or_default())
    }

    async fn screenshot_png(&self) -> BrowserResult<Vec<u8>> {
        let inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        Ok(inner
            .current
            .as_ref()
            .map(|s| s.screenshot_png.clone())
            .unwrap_or_default())
    }

    async fn click_selector(&self, selector: &str) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        let exists = inner
            .current
            .as_ref()
            .is_some_and(|s| s.existing_selectors.iter().any(|sel| sel == selector));
        if !exists {
            return Err(BrowserError::ElementNotFound(selector.to_string()));
        }
        inner.clicked_selectors.push(selector.to_string());
        Ok(())
    }

    async fn upload_files(&self, selector: &str, files: &[PathBuf]) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        let exists = inner
            .current
            .as_ref()
            .is_some_and(|s| s.existing_selectors.iter().any(|sel| sel == selector));
        if !exists {
            return Err(BrowserError::ElementNotFound(selector.to_string()));
        }
        inner
            .uploaded_files
            .push((selector.to_string(), files.to_vec()));
        Ok(())
    }

    async fn close(&self) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        inner.closed = true;
        Ok(())
    }
}
