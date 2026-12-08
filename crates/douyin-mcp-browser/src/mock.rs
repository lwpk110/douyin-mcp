use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::diagnostics::sanitize_diagnostic_text;
use crate::driver::BrowserDriver;
use crate::error::{BrowserError, BrowserResult};
use crate::selectors::{order_candidates_layered, ResolvedElement, SelectorCandidate};

/// A semantic interactive element registered on a [`MockPageState`].
#[derive(Debug, Clone, PartialEq)]
pub struct MockSemanticElement {
    pub role: Option<String>,
    pub text: String,
    pub handle: String,
    pub center: (f64, f64),
}

impl MockSemanticElement {
    pub fn new(
        role: Option<String>,
        text: impl Into<String>,
        handle: impl Into<String>,
        center: (f64, f64),
    ) -> Self {
        Self {
            role,
            text: text.into(),
            handle: handle.into(),
            center,
        }
    }

    fn matches(&self, role: Option<&str>, text: &str, exact: bool) -> bool {
        if let Some(expected_role) = role {
            match self.role.as_deref() {
                Some(actual) if actual.eq_ignore_ascii_case(expected_role) => {}
                _ => return false,
            }
        }
        if exact {
            self.text.trim() == text.trim()
        } else {
            self.text.contains(text)
        }
    }
}

/// A scripted page observation returned by [`MockBrowserDriver`].
#[derive(Debug, Clone)]
pub struct MockPageState {
    pub url: String,
    pub page_text: String,
    pub existing_selectors: Vec<String>,
    pub semantic_elements: Vec<MockSemanticElement>,
    pub element_centers: HashMap<String, (f64, f64)>,
    pub accessibility_snapshot: String,
    pub screenshot_png: Vec<u8>,
}

impl MockPageState {
    pub fn new(url: impl Into<String>, page_text: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            page_text: page_text.into(),
            existing_selectors: Vec::new(),
            semantic_elements: Vec::new(),
            element_centers: HashMap::new(),
            accessibility_snapshot: String::new(),
            screenshot_png: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
        }
    }

    pub fn with_selector(mut self, selector: impl Into<String>) -> Self {
        self.existing_selectors.push(selector.into());
        self
    }

    pub fn with_selector_at(mut self, selector: impl Into<String>, x: f64, y: f64) -> Self {
        let sel = selector.into();
        self.element_centers.insert(sel.clone(), (x, y));
        self.existing_selectors.push(sel);
        self
    }

    pub fn with_semantic(
        mut self,
        role: impl Into<String>,
        text: impl Into<String>,
        handle: impl Into<String>,
    ) -> Self {
        let h = handle.into();
        self.semantic_elements.push(MockSemanticElement::new(
            Some(role.into()),
            text,
            h.clone(),
            (320.0, 240.0),
        ));
        if !self.existing_selectors.contains(&h) {
            self.existing_selectors.push(h);
        }
        self
    }

    pub fn with_semantic_at(
        mut self,
        role: impl Into<String>,
        text: impl Into<String>,
        handle: impl Into<String>,
        x: f64,
        y: f64,
    ) -> Self {
        let h = handle.into();
        self.element_centers.insert(h.clone(), (x, y));
        self.semantic_elements.push(MockSemanticElement::new(
            Some(role.into()),
            text,
            h.clone(),
            (x, y),
        ));
        if !self.existing_selectors.contains(&h) {
            self.existing_selectors.push(h);
        }
        self
    }

    pub fn with_accessibility_snapshot(mut self, snapshot: impl Into<String>) -> Self {
        self.accessibility_snapshot = snapshot.into();
        self
    }

    fn has_handle(&self, handle: &str) -> bool {
        self.existing_selectors.iter().any(|sel| sel == handle)
            || self.semantic_elements.iter().any(|el| el.handle == handle)
    }

    fn center_for(&self, handle: &str) -> Option<(f64, f64)> {
        if let Some(pt) = self.element_centers.get(handle) {
            return Some(*pt);
        }
        if let Some(el) = self.semantic_elements.iter().find(|el| el.handle == handle) {
            return Some(el.center);
        }
        if self.existing_selectors.iter().any(|sel| sel == handle) {
            return Some((320.0, 240.0));
        }
        None
    }
}

#[derive(Debug, Default)]
struct MockInner {
    /// Scripted sequence of states. Each call to `current_url()` advances to
    /// the next state if more than one remains; the last state is sticky.
    states: VecDeque<MockPageState>,
    current: Option<MockPageState>,
    eval_results: HashMap<String, bool>,
    /// Action-triggered transitions for full-chain publish tests.
    click_transitions: HashMap<String, VecDeque<MockPageState>>,
    upload_transitions: VecDeque<MockPageState>,
    goto_transitions: Vec<(String, MockPageState)>,
    last_target_handle: Option<String>,

    // Recorded observations for assertions.
    visited_urls: Vec<String>,
    clicked_selectors: Vec<String>,
    clicked_points: Vec<(f64, f64)>,
    scrolled_selectors: Vec<String>,
    mouse_moves: Vec<(f64, f64)>,
    typed_chars: Vec<String>,
    pressed_keys: Vec<String>,
    clear_input_count: usize,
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

    /// Register a page state transition triggered when `handle` is clicked
    /// (via either `click_selector` or human `scroll_into_view` + `click_at`).
    pub fn on_click_transition(&self, handle: impl Into<String>, next_state: MockPageState) {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        inner
            .click_transitions
            .entry(handle.into())
            .or_default()
            .push_back(next_state);
    }

    /// Register a page state transition triggered when `upload_files` is called.
    pub fn on_upload_transition(&self, next_state: MockPageState) {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        inner.upload_transitions.push_back(next_state);
    }

    /// Register a page state transition triggered when `goto(url)` matches `url_substring`.
    pub fn on_goto_transition(&self, url_substring: impl Into<String>, next_state: MockPageState) {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        inner
            .goto_transitions
            .push((url_substring.into(), next_state));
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

    pub fn clicked_points(&self) -> Vec<(f64, f64)> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .clicked_points
            .clone()
    }

    pub fn scrolled_selectors(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .scrolled_selectors
            .clone()
    }

    pub fn mouse_moves(&self) -> Vec<(f64, f64)> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .mouse_moves
            .clone()
    }

    pub fn typed_chars(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .typed_chars
            .clone()
    }

    pub fn pressed_keys(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .pressed_keys
            .clone()
    }

    pub fn clear_input_count(&self) -> usize {
        self.inner
            .lock()
            .expect("mock lock poisoned")
            .clear_input_count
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

fn apply_click_transition(inner: &mut MockInner, handle: &str) {
    if let Some(queue) = inner.click_transitions.get_mut(handle) {
        if let Some(next_state) = queue.pop_front() {
            inner.states.clear();
            inner.current = Some(next_state);
        }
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
        if let Some((_, next_state)) = inner
            .goto_transitions
            .iter()
            .find(|(substr, _)| url.contains(substr.as_str()))
            .cloned()
        {
            inner.states.clear();
            inner.current = Some(next_state);
        }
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
            .is_some_and(|s| s.has_handle(selector)))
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

    async fn accessibility_summary(&self) -> BrowserResult<String> {
        let snapshot = self.accessibility_snapshot().await?;
        Ok(sanitize_diagnostic_text(&snapshot))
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
            .is_some_and(|s| s.has_handle(selector));
        if !exists {
            return Err(BrowserError::ElementNotFound(selector.to_string()));
        }
        inner.clicked_selectors.push(selector.to_string());
        apply_click_transition(&mut inner, selector);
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
            .is_some_and(|s| s.has_handle(selector));
        if !exists {
            return Err(BrowserError::ElementNotFound(selector.to_string()));
        }
        inner
            .uploaded_files
            .push((selector.to_string(), files.to_vec()));
        if let Some(next_state) = inner.upload_transitions.pop_front() {
            inner.states.clear();
            inner.current = Some(next_state);
        }
        Ok(())
    }

    async fn scroll_into_view(&self, selector: &str) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        let exists = inner
            .current
            .as_ref()
            .is_some_and(|s| s.has_handle(selector));
        if !exists {
            return Err(BrowserError::ElementNotFound(selector.to_string()));
        }
        inner.scrolled_selectors.push(selector.to_string());
        inner.last_target_handle = Some(selector.to_string());
        Ok(())
    }

    async fn element_center(&self, selector: &str) -> BrowserResult<(f64, f64)> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        let center = inner
            .current
            .as_ref()
            .and_then(|s| s.center_for(selector))
            .ok_or_else(|| BrowserError::ElementNotFound(selector.to_string()))?;
        inner.last_target_handle = Some(selector.to_string());
        Ok(center)
    }

    async fn move_mouse(&self, x: f64, y: f64) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        inner.mouse_moves.push((x, y));
        Ok(())
    }

    async fn click_at(&self, x: f64, y: f64) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        inner.clicked_points.push((x, y));
        if let Some(handle) = inner.last_target_handle.take() {
            inner.clicked_selectors.push(handle.clone());
            apply_click_transition(&mut inner, &handle);
        }
        Ok(())
    }

    async fn type_char(&self, ch: &str) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        inner.typed_chars.push(ch.to_string());
        Ok(())
    }

    async fn press_key(&self, key: &str) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        inner.pressed_keys.push(key.to_string());
        Ok(())
    }

    async fn clear_active_input(&self) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        inner.clear_input_count += 1;
        Ok(())
    }

    async fn find_first_selector(
        &self,
        selectors: &[SelectorCandidate],
    ) -> BrowserResult<Option<ResolvedElement>> {
        let inner = self.inner.lock().expect("mock lock poisoned");
        if inner.closed {
            return Err(BrowserError::Closed);
        }
        let Some(state) = inner.current.as_ref() else {
            return Ok(None);
        };

        for candidate in order_candidates_layered(selectors) {
            match candidate {
                SelectorCandidate::Semantic { role, text, exact } => {
                    if let Some(el) = state
                        .semantic_elements
                        .iter()
                        .find(|el| el.matches(role.as_deref(), text, *exact))
                    {
                        return Ok(Some(ResolvedElement {
                            candidate: candidate.clone(),
                            handle: el.handle.clone(),
                        }));
                    }
                }
                SelectorCandidate::Css { selector } => {
                    if state.existing_selectors.iter().any(|s| s == selector) {
                        return Ok(Some(ResolvedElement {
                            candidate: candidate.clone(),
                            handle: selector.clone(),
                        }));
                    }
                }
            }
        }

        Ok(None)
    }

    async fn close(&self) -> BrowserResult<()> {
        let mut inner = self.inner.lock().expect("mock lock poisoned");
        inner.closed = true;
        Ok(())
    }
}
