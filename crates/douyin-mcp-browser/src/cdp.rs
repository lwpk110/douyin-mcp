use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::accessibility::GetFullAxTreeParams;
use chromiumoxide::cdp::browser_protocol::dom::SetFileInputFilesParams;
use chromiumoxide::cdp::browser_protocol::input::{
    DispatchKeyEventParams, DispatchKeyEventType, DispatchMouseEventParams, DispatchMouseEventType,
    InsertTextParams, MouseButton,
};
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, CaptureScreenshotFormat,
};
use chromiumoxide::page::ScreenshotParams;
use chromiumoxide::Page;
use futures::StreamExt;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use url::Url;

use crate::diagnostics::{sanitize_diagnostic_text, sanitize_url};
use crate::driver::BrowserDriver;
use crate::error::{BrowserError, BrowserResult};
use crate::selectors::{order_candidates_layered, ResolvedElement, SelectorCandidate};

/// Default browser window size for headed Chrome launches.
pub const DEFAULT_WINDOW_SIZE: (u32, u32) = (1366, 900);

/// Default page navigation timeout.
pub const DEFAULT_NAVIGATION_TIMEOUT: Duration = Duration::from_secs(30);

/// Environment variable overrides for the Chrome/Chromium binary path.
///
/// Checked in order: `DOUYIN_CHROME_PATH` -> `DOUYIN_CHROME_BIN` -> `CHROME_PATH`.
pub const ENV_CHROME_PATH: &str = "DOUYIN_CHROME_PATH";
pub const ENV_CHROME_BIN: &str = "DOUYIN_CHROME_BIN";
pub const ENV_CHROME_PATH_FALLBACK: &str = "CHROME_PATH";

/// Target desktop platform used for cross-platform Chrome/Chromium discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPlatform {
    Linux,
    MacOs,
    Windows,
}

impl HostPlatform {
    /// Return the platform this binary was compiled for.
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Self::Linux
        }
    }
}

/// Minimal stealth script to suppress the `navigator.webdriver` automation marker.
const STEALTH_INIT_SCRIPT: &str =
    "Object.defineProperty(navigator, 'webdriver', { get: () => undefined });";

/// How [`CdpBrowserDriver`] connects to a Chrome/Chromium instance.
#[derive(Debug, Clone)]
pub enum BrowserLaunchMode {
    /// Launch a local Chrome/Chromium binary in **headed** (visible window) mode
    /// with an isolated persistent `user-data-dir`.
    LaunchLocal {
        /// Explicit Chrome/Chromium binary path. When `None`, auto-discovers via
        /// env vars (`DOUYIN_CHROME_BIN`, `CHROME_PATH`) and platform defaults.
        executable_path: Option<PathBuf>,
        /// Initial browser window `(width, height)` in pixels.
        window_size: (u32, u32),
        /// Extra Chromium CLI arguments (headless flags are strictly rejected).
        extra_args: Vec<String>,
    },
    /// Attach to an already-running Chrome/Chromium instance exposing a CDP
    /// endpoint (e.g. `http://127.0.0.1:9222` or `ws://127.0.0.1:9222/devtools/browser/...`).
    AttachEndpoint { endpoint: String },
}

/// Configuration for creating a [`CdpBrowserDriver`].
#[derive(Debug, Clone)]
pub struct CdpConfig {
    pub mode: BrowserLaunchMode,
    /// Persistent Chrome `user-data-dir` (required for `LaunchLocal`, optional/unused for `AttachEndpoint`).
    pub profile_dir: Option<PathBuf>,
    /// Timeout applied to navigation operations.
    pub navigation_timeout: Duration,
}

impl CdpConfig {
    /// Create a default headed local-launch configuration for the given profile directory.
    pub fn launch_local(profile_dir: impl Into<PathBuf>) -> Self {
        Self {
            mode: BrowserLaunchMode::LaunchLocal {
                executable_path: None,
                window_size: DEFAULT_WINDOW_SIZE,
                extra_args: Vec::new(),
            },
            profile_dir: Some(profile_dir.into()),
            navigation_timeout: DEFAULT_NAVIGATION_TIMEOUT,
        }
    }

    /// Create a configuration that attaches to an existing external CDP endpoint.
    pub fn attach_endpoint(endpoint: impl Into<String>) -> Self {
        Self {
            mode: BrowserLaunchMode::AttachEndpoint {
                endpoint: endpoint.into(),
            },
            profile_dir: None,
            navigation_timeout: DEFAULT_NAVIGATION_TIMEOUT,
        }
    }
}

/// Sanitize a CDP endpoint URL for safe logging and error messages.
///
/// Strips embedded userinfo (`user:pass@`), query parameters, and fragments so
/// auth tokens or credentials can never leak into logs, errors, or diagnostics.
pub fn sanitize_cdp_endpoint(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        return sanitize_diagnostic_text(parsed.as_str());
    }
    sanitize_url(trimmed)
}

/// Validate a CDP endpoint URL (`ws://`, `wss://`, `http://`, or `https://`).
pub fn validate_cdp_endpoint(raw: &str) -> BrowserResult<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BrowserError::InvalidEndpoint(
            "CDP endpoint must not be empty (expected e.g. http://127.0.0.1:9222 or ws://127.0.0.1:9222/devtools/browser/...)".to_string(),
        ));
    }

    let safe_display = sanitize_cdp_endpoint(trimmed);
    let url = Url::parse(trimmed).map_err(|e| {
        BrowserError::InvalidEndpoint(format!(
            "invalid CDP endpoint URL '{safe_display}': {e}. Expected http(s):// or ws(s):// (e.g. http://127.0.0.1:9222)"
        ))
    })?;

    match url.scheme() {
        "ws" | "wss" | "http" | "https" => {}
        other => {
            return Err(BrowserError::InvalidEndpoint(format!(
                "unsupported scheme '{other}' in CDP endpoint '{safe_display}'; expected ws, wss, http, or https"
            )));
        }
    }

    if url.host_str().is_none() {
        return Err(BrowserError::InvalidEndpoint(format!(
            "CDP endpoint '{safe_display}' is missing a host (expected e.g. http://127.0.0.1:9222)"
        )));
    }

    Ok(url)
}

/// Validate and build Chrome launch arguments for headed mode.
///
/// Enforces ADR-0001: headless flags (`--headless`, `--headless=new`, etc.) are
/// rejected so Chrome always launches in visible headed mode.
pub fn build_launch_args(
    window_size: (u32, u32),
    extra_args: &[String],
) -> BrowserResult<Vec<String>> {
    for arg in extra_args {
        let lower = arg.trim().to_ascii_lowercase();
        if lower == "--headless" || lower.starts_with("--headless=") {
            return Err(BrowserError::InvalidConfig(
                "headless mode is forbidden by ADR-0001; Chrome must launch in headed mode"
                    .to_string(),
            ));
        }
    }

    let width = window_size.0.max(320);
    let height = window_size.1.max(240);

    let mut args = vec![
        "--disable-blink-features=AutomationControlled".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        format!("--window-size={width},{height}"),
    ];
    args.extend(extra_args.iter().cloned());
    Ok(args)
}

/// Discover a locally installed Chrome or Chromium executable.
///
/// Search order:
/// 1. Explicit `override_path` parameter (errors immediately if provided but missing).
/// 2. `DOUYIN_CHROME_PATH`, `DOUYIN_CHROME_BIN`, or `CHROME_PATH` environment variables.
/// 3. Platform-standard installation paths and `PATH` lookup.
pub fn discover_chrome_binary(override_path: Option<&Path>) -> BrowserResult<PathBuf> {
    discover_chrome_binary_with_lookup(
        override_path,
        |key| env::var(key).ok(),
        env::var_os("PATH").as_deref(),
        HostPlatform::current(),
    )
}

/// Testable Chrome/Chromium binary discovery with injectable environment and platform.
pub fn discover_chrome_binary_with_lookup<F>(
    override_path: Option<&Path>,
    env_lookup: F,
    path_var: Option<&OsStr>,
    platform: HostPlatform,
) -> BrowserResult<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(explicit) = override_path {
        return validate_executable_file(explicit, "explicit executable_path");
    }

    for env_key in [ENV_CHROME_PATH, ENV_CHROME_BIN, ENV_CHROME_PATH_FALLBACK] {
        if let Some(val) = env_lookup(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return validate_executable_file(Path::new(trimmed), env_key);
            }
        }
    }

    let home_dir = env_lookup("HOME")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let program_files = env_lookup("PROGRAMFILES")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let program_files_x86 = env_lookup("PROGRAMFILES(X86)")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let local_app_data = env_lookup("LOCALAPPDATA")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);

    for candidate in chrome_candidate_paths_for(
        platform,
        home_dir.as_deref(),
        program_files.as_deref(),
        program_files_x86.as_deref(),
        local_app_data.as_deref(),
    ) {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Some(found) = find_in_path_var(path_var, chrome_binary_names_for(platform)) {
        return Ok(found);
    }

    Err(BrowserError::ChromeNotFound(format!(
        "could not locate Chrome or Chromium in standard paths or PATH. \
         Install Google Chrome or Chromium, set {ENV_CHROME_PATH} (or {ENV_CHROME_BIN}) to the browser executable, \
         or attach to an already-running Chrome instance via --cdp-endpoint (e.g. http://127.0.0.1:9222)"
    )))
}

fn validate_executable_file(path: &Path, source: &str) -> BrowserResult<PathBuf> {
    if path.is_file() {
        Ok(path.to_path_buf())
    } else {
        let safe_path = sanitize_diagnostic_text(&path.display().to_string());
        Err(BrowserError::ChromeNotFound(format!(
            "{source} '{safe_path}' does not exist or is not a file. \
             Verify the path or set {ENV_CHROME_PATH} to a valid Chrome/Chromium executable"
        )))
    }
}

/// Candidate Chrome/Chromium executable names searched on `PATH` for `platform`.
pub fn chrome_binary_names_for(platform: HostPlatform) -> &'static [&'static str] {
    match platform {
        HostPlatform::Windows => &["chrome.exe", "chromium.exe", "msedge.exe"],
        HostPlatform::MacOs => &["Google Chrome", "Chromium", "google-chrome", "chromium"],
        HostPlatform::Linux => &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ],
    }
}

/// Standard Chrome/Chromium installation paths for `platform`.
pub fn chrome_candidate_paths_for(
    platform: HostPlatform,
    home_dir: Option<&Path>,
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    match platform {
        HostPlatform::MacOs => {
            let mut out = vec![
                PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
                PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            ];
            if let Some(home) = home_dir {
                out.push(home.join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
                out.push(home.join("Applications/Chromium.app/Contents/MacOS/Chromium"));
            }
            out
        }
        HostPlatform::Windows => {
            let mut out = Vec::new();
            for base in [program_files, program_files_x86, local_app_data]
                .into_iter()
                .flatten()
            {
                out.push(
                    base.join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
                out.push(base.join("Chromium").join("Application").join("chrome.exe"));
                out.push(
                    base.join("Microsoft")
                        .join("Edge")
                        .join("Application")
                        .join("msedge.exe"),
                );
            }
            if out.is_empty() {
                out.push(PathBuf::from(
                    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                ));
                out.push(PathBuf::from(
                    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
                ));
            }
            out
        }
        HostPlatform::Linux => vec![
            PathBuf::from("/usr/bin/google-chrome"),
            PathBuf::from("/usr/bin/google-chrome-stable"),
            PathBuf::from("/usr/bin/chromium"),
            PathBuf::from("/usr/bin/chromium-browser"),
            PathBuf::from("/snap/bin/chromium"),
            PathBuf::from("/usr/local/bin/google-chrome"),
            PathBuf::from("/usr/local/bin/chromium"),
            PathBuf::from("/opt/google/chrome/chrome"),
            PathBuf::from("/opt/google/chrome/google-chrome"),
            PathBuf::from("/usr/bin/microsoft-edge"),
        ],
    }
}

fn find_in_path_var(path_var: Option<&OsStr>, names: &[&str]) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in env::split_paths(path_var) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

struct CdpSession {
    browser: Browser,
    page: Page,
    handler_task: JoinHandle<()>,
    owns_browser: bool,
}

/// Rust-native Chrome DevTools Protocol [`BrowserDriver`] backed by `chromiumoxide`.
pub struct CdpBrowserDriver {
    session: Mutex<Option<CdpSession>>,
    navigation_timeout: Duration,
    semantic_ref_counter: AtomicU64,
}

impl CdpBrowserDriver {
    /// Launch a headed local Chrome/Chromium instance or attach to an external CDP endpoint.
    pub async fn connect(config: CdpConfig) -> BrowserResult<Self> {
        let (browser, mut handler, owns_browser) = match config.mode {
            BrowserLaunchMode::LaunchLocal {
                executable_path,
                window_size,
                extra_args,
            } => {
                let profile_dir = config.profile_dir.ok_or_else(|| {
                    BrowserError::InvalidConfig(
                        "profile_dir is required for LaunchLocal mode".to_string(),
                    )
                })?;

                let chrome_bin = discover_chrome_binary(executable_path.as_deref())?;
                let args = build_launch_args(window_size, &extra_args)?;

                info!(
                    executable = %chrome_bin.display(),
                    profile_dir = %profile_dir.display(),
                    "launching local headed Chrome via CDP"
                );

                let browser_config = BrowserConfig::builder()
                    .with_head()
                    .chrome_executable(chrome_bin)
                    .user_data_dir(profile_dir)
                    .args(args)
                    .build()
                    .map_err(BrowserError::LaunchFailed)?;

                let (browser, handler) = Browser::launch(browser_config)
                    .await
                    .map_err(|e| {
                        BrowserError::LaunchFailed(format!(
                            "{}. Ensure a desktop display session is available for headed Chrome or attach to an existing browser via --cdp-endpoint",
                            sanitize_diagnostic_text(&e.to_string())
                        ))
                    })?;

                (browser, handler, true)
            }
            BrowserLaunchMode::AttachEndpoint { endpoint } => {
                // Ensure the pure-Rust `ring` CryptoProvider is installed before
                // `chromiumoxide::Browser::connect` constructs its internal `reqwest` client.
                #[allow(deprecated)]
                let _ = rustls::crypto::ring::default_provider().install_default();
                let url = validate_cdp_endpoint(&endpoint)?;
                let safe_endpoint = sanitize_cdp_endpoint(url.as_str());
                info!(endpoint = %safe_endpoint, "attaching to external CDP browser endpoint");

                let (browser, handler) = Browser::connect(url.as_str())
                    .await
                    .map_err(|e| {
                        let clean_err = sanitize_diagnostic_text(&e.to_string());
                        BrowserError::AttachFailed(format!(
                            "unable to reach CDP endpoint '{safe_endpoint}': {clean_err}. Ensure Chrome is running with --remote-debugging-port (e.g. google-chrome --remote-debugging-port=9222) and the endpoint is reachable"
                        ))
                    })?;

                (browser, handler, false)
            }
        };

        let handler_task = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if let Err(err) = event {
                    debug!(error = %err, "CDP handler stream error");
                }
            }
        });

        let existing_pages = browser.pages().await.unwrap_or_default();
        let page = if let Some(first) = existing_pages.into_iter().next() {
            first
        } else {
            browser
                .new_page("about:blank")
                .await
                .map_err(|e| BrowserError::LaunchFailed(format!("failed to open page: {e}")))?
        };

        // Best-effort stealth script for newly loaded documents.
        if let Err(err) = page
            .execute(AddScriptToEvaluateOnNewDocumentParams::new(
                STEALTH_INIT_SCRIPT,
            ))
            .await
        {
            warn!(error = %err, "failed to register stealth init script");
        }

        Ok(Self {
            session: Mutex::new(Some(CdpSession {
                browser,
                page,
                handler_task,
                owns_browser,
            })),
            navigation_timeout: config.navigation_timeout,
            semantic_ref_counter: AtomicU64::new(1),
        })
    }

    async fn active_page(&self) -> BrowserResult<Page> {
        let guard = self.session.lock().await;
        guard
            .as_ref()
            .map(|s| s.page.clone())
            .ok_or(BrowserError::Closed)
    }
}

#[async_trait]
impl BrowserDriver for CdpBrowserDriver {
    async fn goto(&self, url: &str) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let safe_target = sanitize_url(url);
        tokio::time::timeout(self.navigation_timeout, page.goto(url))
            .await
            .map_err(|_| BrowserError::NavigationFailed {
                url: safe_target.clone(),
                message: format!("timed out after {}s", self.navigation_timeout.as_secs()),
            })?
            .map_err(|e| BrowserError::NavigationFailed {
                url: safe_target,
                message: sanitize_diagnostic_text(&e.to_string()),
            })?;
        Ok(())
    }

    async fn current_url(&self) -> BrowserResult<String> {
        let page = self.active_page().await?;
        let url = page
            .url()
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        Ok(url.unwrap_or_else(|| "about:blank".to_string()))
    }

    async fn page_text(&self) -> BrowserResult<String> {
        let page = self.active_page().await?;
        let text: String = page
            .evaluate("document.body ? (document.body.innerText || '') : ''")
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?
            .into_value()
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        Ok(text)
    }

    async fn query_exists(&self, selector: &str) -> BrowserResult<bool> {
        let page = self.active_page().await?;
        let escaped = serde_json::to_string(selector)
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        let expr = format!("document.querySelector({escaped}) !== null");
        let exists: bool = page
            .evaluate(expr)
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?
            .into_value()
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        Ok(exists)
    }

    async fn evaluate_bool(&self, js_expression: &str) -> BrowserResult<bool> {
        let page = self.active_page().await?;
        let expr = format!("Boolean({js_expression})");
        let value: bool = page
            .evaluate(expr)
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?
            .into_value()
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        Ok(value)
    }

    async fn accessibility_snapshot(&self) -> BrowserResult<String> {
        let page = self.active_page().await?;
        let response = page
            .execute(GetFullAxTreeParams::default())
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;

        let mut lines = Vec::new();
        for node in response.result.nodes.iter().take(200) {
            if node.ignored {
                continue;
            }
            let role = node
                .role
                .as_ref()
                .and_then(|v| v.value.as_ref())
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let name = node
                .name
                .as_ref()
                .and_then(|v| v.value.as_ref())
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();

            if role.is_empty() && name.is_empty() {
                continue;
            }
            // Skip password/sensitive input values in accessibility diagnostics.
            if role.eq_ignore_ascii_case("textbox")
                && name.to_ascii_lowercase().contains("password")
            {
                lines.push(format!("[{role}] <redacted>"));
            } else if name.is_empty() {
                lines.push(format!("[{role}]"));
            } else {
                lines.push(format!("[{role}] {name}"));
            }
        }

        Ok(lines.join("\n"))
    }

    async fn accessibility_summary(&self) -> BrowserResult<String> {
        let snapshot = self.accessibility_snapshot().await?;
        Ok(sanitize_diagnostic_text(&snapshot))
    }

    async fn screenshot_png(&self) -> BrowserResult<Vec<u8>> {
        let page = self.active_page().await?;
        let params = ScreenshotParams::builder()
            .format(CaptureScreenshotFormat::Png)
            .build();
        page.screenshot(params)
            .await
            .map_err(|e| BrowserError::InteractionFailed(format!("screenshot failed: {e}")))
    }

    async fn click_selector(&self, selector: &str) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let element = page
            .find_element(selector)
            .await
            .map_err(|_| BrowserError::ElementNotFound(selector.to_string()))?;
        element.click().await.map_err(|e| {
            BrowserError::InteractionFailed(format!("click on '{selector}' failed: {e}"))
        })?;
        Ok(())
    }

    async fn upload_files(&self, selector: &str, files: &[PathBuf]) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let element = page
            .find_element(selector)
            .await
            .map_err(|_| BrowserError::ElementNotFound(selector.to_string()))?;

        let file_paths: Vec<String> = files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();

        let params = SetFileInputFilesParams::builder()
            .files(file_paths)
            .backend_node_id(element.backend_node_id)
            .build()
            .map_err(|e| BrowserError::InteractionFailed(e.to_string()))?;

        page.execute(params).await.map_err(|e| {
            BrowserError::InteractionFailed(format!("upload_files on '{selector}' failed: {e}"))
        })?;
        Ok(())
    }

    async fn scroll_into_view(&self, selector: &str) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let escaped = serde_json::to_string(selector)
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        let expr = format!(
            "(() => {{ const el = document.querySelector({escaped}); if (!el) return false; el.scrollIntoView({{ behavior: 'instant', block: 'center', inline: 'center' }}); return true; }})()"
        );
        let found: bool = page
            .evaluate(expr)
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?
            .into_value()
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        if !found {
            return Err(BrowserError::ElementNotFound(selector.to_string()));
        }
        Ok(())
    }

    async fn element_center(&self, selector: &str) -> BrowserResult<(f64, f64)> {
        let page = self.active_page().await?;
        let escaped = serde_json::to_string(selector)
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        let expr = format!(
            "(() => {{ const el = document.querySelector({escaped}); if (!el) return null; const r = el.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }})()"
        );
        let coords: Option<Vec<f64>> = page
            .evaluate(expr)
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?
            .into_value()
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        match coords {
            Some(pair) if pair.len() == 2 => Ok((pair[0], pair[1])),
            _ => Err(BrowserError::ElementNotFound(selector.to_string())),
        }
    }

    async fn move_mouse(&self, x: f64, y: f64) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let params = DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseMoved)
            .x(x)
            .y(y)
            .build()
            .map_err(|e| BrowserError::InteractionFailed(e.to_string()))?;
        page.execute(params)
            .await
            .map_err(|e| BrowserError::InteractionFailed(format!("move_mouse failed: {e}")))?;
        Ok(())
    }

    async fn click_at(&self, x: f64, y: f64) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let down = DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MousePressed)
            .x(x)
            .y(y)
            .button(MouseButton::Left)
            .click_count(1)
            .build()
            .map_err(|e| BrowserError::InteractionFailed(e.to_string()))?;
        page.execute(down)
            .await
            .map_err(|e| BrowserError::InteractionFailed(format!("mouse press failed: {e}")))?;

        let up = DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseReleased)
            .x(x)
            .y(y)
            .button(MouseButton::Left)
            .click_count(1)
            .build()
            .map_err(|e| BrowserError::InteractionFailed(e.to_string()))?;
        page.execute(up)
            .await
            .map_err(|e| BrowserError::InteractionFailed(format!("mouse release failed: {e}")))?;
        Ok(())
    }

    async fn type_char(&self, ch: &str) -> BrowserResult<()> {
        let page = self.active_page().await?;
        page.execute(InsertTextParams::new(ch.to_string()))
            .await
            .map_err(|e| BrowserError::InteractionFailed(format!("type_char failed: {e}")))?;
        Ok(())
    }

    async fn press_key(&self, key: &str) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let (key_name, code, vk) = map_named_key(key);

        let down = DispatchKeyEventParams::builder()
            .r#type(DispatchKeyEventType::KeyDown)
            .key(key_name)
            .code(code)
            .windows_virtual_key_code(vk)
            .native_virtual_key_code(vk)
            .build()
            .map_err(|e| BrowserError::InteractionFailed(e.to_string()))?;
        page.execute(down).await.map_err(|e| {
            BrowserError::InteractionFailed(format!("key down '{key}' failed: {e}"))
        })?;

        let up = DispatchKeyEventParams::builder()
            .r#type(DispatchKeyEventType::KeyUp)
            .key(key_name)
            .code(code)
            .windows_virtual_key_code(vk)
            .native_virtual_key_code(vk)
            .build()
            .map_err(|e| BrowserError::InteractionFailed(e.to_string()))?;
        page.execute(up)
            .await
            .map_err(|e| BrowserError::InteractionFailed(format!("key up '{key}' failed: {e}")))?;
        Ok(())
    }

    async fn clear_active_input(&self) -> BrowserResult<()> {
        let page = self.active_page().await?;
        let expr = r#"(() => {
            const el = document.activeElement;
            if (!el) return false;
            if (el.isContentEditable) {
                el.textContent = '';
                el.dispatchEvent(new InputEvent('input', { bubbles: true }));
                return true;
            }
            if ('value' in el) {
                const proto = Object.getPrototypeOf(el);
                const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
                if (setter) {
                    setter.call(el, '');
                } else {
                    el.value = '';
                }
                el.dispatchEvent(new Event('input', { bubbles: true }));
                el.dispatchEvent(new Event('change', { bubbles: true }));
                return true;
            }
            return false;
        })()"#;
        let _cleared: bool = page
            .evaluate(expr)
            .await
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?
            .into_value()
            .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
        Ok(())
    }

    async fn find_first_selector(
        &self,
        selectors: &[SelectorCandidate],
    ) -> BrowserResult<Option<ResolvedElement>> {
        let page = self.active_page().await?;
        for candidate in order_candidates_layered(selectors) {
            match candidate {
                SelectorCandidate::Semantic { role, text, exact } => {
                    let ref_id = self.semantic_ref_counter.fetch_add(1, Ordering::Relaxed);
                    let role_json = serde_json::to_string(role)
                        .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
                    let text_json = serde_json::to_string(text)
                        .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
                    let expr = format!(
                        r#"(() => {{
                            const targetRole = {role_json};
                            const targetText = {text_json}.trim();
                            const exact = {exact};
                            const roleSelectorMap = {{
                                button: 'button, [role="button"], a[role="button"]',
                                file_input: 'input[type="file"]',
                                textbox: 'input:not([type="hidden"]):not([type="file"]), textarea, [contenteditable="true"], [role="textbox"]',
                                tab: '[role="tab"], button',
                                option: '[role="option"], li',
                                listitem: '[role="listitem"], li'
                            }};
                            const query = targetRole && roleSelectorMap[targetRole]
                                ? roleSelectorMap[targetRole]
                                : (targetRole ? `[role="${{targetRole}}"]` : 'button, a, input, textarea, [contenteditable="true"], [role], span, div, li');
                            const nodes = Array.from(document.querySelectorAll(query));
                            for (const el of nodes) {{
                                const style = window.getComputedStyle(el);
                                if (style.display === 'none' || style.visibility === 'hidden') continue;
                                const candidates = [
                                    (el.getAttribute('aria-label') || '').trim(),
                                    (el.getAttribute('placeholder') || '').trim(),
                                    (el.getAttribute('data-placeholder') || '').trim(),
                                    (el.innerText || el.textContent || '').trim()
                                ].filter(Boolean);
                                const matched = candidates.some((c) => exact ? c === targetText : c.includes(targetText));
                                if (matched) {{
                                    el.setAttribute('data-douyin-mcp-ref', '{ref_id}');
                                    return '[data-douyin-mcp-ref="{ref_id}"]';
                                }}
                            }}
                            return null;
                        }})()"#
                    );
                    let handle: Option<String> = page
                        .evaluate(expr)
                        .await
                        .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?
                        .into_value()
                        .map_err(|e| BrowserError::EvaluationFailed(e.to_string()))?;
                    if let Some(handle) = handle {
                        return Ok(Some(ResolvedElement {
                            candidate: candidate.clone(),
                            handle,
                        }));
                    }
                }
                SelectorCandidate::Css { selector } => {
                    if self.query_exists(selector).await? {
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
        let mut guard = self.session.lock().await;
        if let Some(mut session) = guard.take() {
            if session.owns_browser {
                let _ = session.browser.close().await;
            }
            session.handler_task.abort();
        }
        Ok(())
    }
}

fn map_named_key(key: &str) -> (&str, &str, i64) {
    match key {
        "Enter" => ("Enter", "Enter", 13),
        "Escape" => ("Escape", "Escape", 27),
        "Backspace" => ("Backspace", "Backspace", 8),
        "Tab" => ("Tab", "Tab", 9),
        "Space" | " " => (" ", "Space", 32),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38),
        other => (other, other, 0),
    }
}
