use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::driver::BrowserDriver;
use crate::error::{BrowserError, BrowserResult};

/// Maximum UTF-8 byte length kept for text diagnostic snapshots.
const MAX_DIAGNOSTIC_TEXT_BYTES: usize = 16 * 1024;

/// A single structured step recorded during publish execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTraceEntry {
    pub timestamp: String,
    pub stage: String,
    pub action: String,
    pub status: String,
    pub detail: String,
}

impl StepTraceEntry {
    pub fn new(
        stage: impl Into<String>,
        action: impl Into<String>,
        status: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            timestamp: Utc::now().to_rfc3339(),
            stage: stage.into(),
            action: action.into(),
            status: status.into(),
            detail: sanitize_diagnostic_text(&detail.into()),
        }
    }
}

/// Sanitized metadata written alongside each diagnostic bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticMetadata {
    pub run_id: String,
    pub captured_at: String,
    pub stage: String,
    pub outcome: String,
    pub reason: String,
    pub current_url: Option<String>,
}

/// Paths to the sanitized diagnostic artifacts captured on `Failed` or `NeedsIntervention`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticBundle {
    pub run_id: String,
    pub dir: PathBuf,
    pub screenshot_path: Option<PathBuf>,
    pub accessibility_path: Option<PathBuf>,
    pub trace_path: PathBuf,
    pub metadata_path: PathBuf,
}

/// Sensitive key prefixes whose values must NEVER appear in logs or diagnostics.
const SENSITIVE_KV_PREFIXES: &[&str] = &[
    "set-cookie:",
    "cookie:",
    "cookie=",
    "authorization:",
    "x-tt-token:",
    "bearer ",
    "sessionid=",
    "session_id=",
    "sid_tt=",
    "odin_tt=",
    "ttwid=",
    "passport_csrf_token=",
    "csrf_token=",
    "access_token=",
    "refresh_token=",
    "token=",
    "password=",
    "passwd=",
];

/// Keywords indicating a nearby verification/SMS/CAPTCHA code should be redacted.
const CODE_CONTEXT_KEYWORDS: &[&str] = &[
    "验证码",
    "校验码",
    "动态码",
    "安全码",
    "captcha",
    "otp",
    "sms_code",
    "verify_code",
];

/// Sanitize arbitrary diagnostic text to enforce ADR-0001 credential hygiene.
///
/// Redacts:
/// - Cookie / Authorization / Bearer / session / token / password key-value values
/// - 11-digit mainland China phone numbers (`1[3-9]xxxxxxxxx`)
/// - 4–8 digit verification/SMS/CAPTCHA codes near code keywords
/// - Caps output length to keep diagnostic files bounded
pub fn sanitize_diagnostic_text(raw: &str) -> String {
    let mut text = redact_url_userinfo(raw);
    text = redact_sensitive_kv(&text);
    text = redact_phone_numbers(&text);
    text = redact_verification_codes(&text);
    truncate_utf8(&text, MAX_DIAGNOSTIC_TEXT_BYTES)
}

/// Redact embedded URL credentials (`scheme://user:pass@host` -> `scheme://<redacted>@host`).
fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let after_scheme = pos + 3;
        out.push_str(&rest[..after_scheme]);
        let tail = &rest[after_scheme..];
        // Find the authority boundary (first '/', '?', '#', or whitespace).
        let auth_end = tail
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .unwrap_or(tail.len());
        let authority = &tail[..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("<redacted>@");
            out.push_str(&authority[at_pos + 1..]);
            rest = &tail[auth_end..];
        } else {
            out.push_str(authority);
            rest = &tail[auth_end..];
        }
    }
    out.push_str(rest);
    out
}

/// Sanitize a URL by stripping query parameters and fragments that may carry tokens.
pub fn sanitize_url(raw_url: &str) -> String {
    let base = raw_url.split(['?', '#']).next().unwrap_or(raw_url);
    sanitize_diagnostic_text(base)
}

/// Capture a sanitized diagnostic bundle into `<data_dir>/diagnostics/<run_id>/`.
///
/// Best-effort captures viewport screenshot and accessibility/DOM summary when
/// `driver` is provided and open; always writes `step_trace.json` and `metadata.json`.
pub async fn capture_diagnostic_bundle(
    data_dir: &Path,
    run_id: &str,
    driver: Option<&dyn BrowserDriver>,
    stage: &str,
    outcome: &str,
    reason: &str,
    trace: &[StepTraceEntry],
) -> BrowserResult<DiagnosticBundle> {
    let safe_run_id: String = run_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_run_id = if safe_run_id.is_empty() {
        "unknown_run".to_string()
    } else {
        safe_run_id
    };

    let diagnostics_root = data_dir.join("diagnostics");
    create_private_dir(&diagnostics_root)?;

    let dir = diagnostics_root.join(&safe_run_id);
    create_private_dir(&dir)?;

    let mut current_url: Option<String> = None;
    let mut screenshot_path: Option<PathBuf> = None;
    let mut accessibility_path: Option<PathBuf> = None;

    if let Some(drv) = driver {
        if let Ok(url) = drv.current_url().await {
            current_url = Some(sanitize_url(&url));
        }

        match drv.screenshot_png().await {
            Ok(bytes) if !bytes.is_empty() => {
                let path = dir.join("screenshot.png");
                write_private_file(&path, &bytes)?;
                screenshot_path = Some(path);
            }
            Ok(_) => {}
            Err(err) => {
                warn!(error = %err, "failed to capture diagnostic screenshot");
            }
        }

        let mut summary_sections = Vec::new();
        if let Some(ref url) = current_url {
            summary_sections.push(format!("URL: {url}"));
        }
        if let Ok(a11y) = drv.accessibility_summary().await {
            if !a11y.trim().is_empty() {
                summary_sections.push(format!("--- Accessibility Summary ---\n{a11y}"));
            }
        }
        if let Ok(page_text) = drv.page_text().await {
            if !page_text.trim().is_empty() {
                summary_sections.push(format!("--- Visible Text ---\n{page_text}"));
            }
        }

        if !summary_sections.is_empty() {
            let sanitized = sanitize_diagnostic_text(&summary_sections.join("\n\n"));
            let path = dir.join("accessibility_summary.txt");
            write_private_file(&path, sanitized.as_bytes())?;
            accessibility_path = Some(path);
        }
    }

    let sanitized_trace: Vec<StepTraceEntry> = trace
        .iter()
        .map(|entry| StepTraceEntry {
            timestamp: entry.timestamp.clone(),
            stage: entry.stage.clone(),
            action: entry.action.clone(),
            status: entry.status.clone(),
            detail: sanitize_diagnostic_text(&entry.detail),
        })
        .collect();

    let trace_path = dir.join("step_trace.json");
    let trace_json = serde_json::to_string_pretty(&sanitized_trace)
        .map_err(|e| BrowserError::ProfileError(format!("failed to serialize trace: {e}")))?;
    write_private_file(&trace_path, trace_json.as_bytes())?;

    let metadata = DiagnosticMetadata {
        run_id: safe_run_id.clone(),
        captured_at: Utc::now().to_rfc3339(),
        stage: stage.to_string(),
        outcome: outcome.to_string(),
        reason: sanitize_diagnostic_text(reason),
        current_url,
    };
    let metadata_path = dir.join("metadata.json");
    let metadata_json = serde_json::to_string_pretty(&metadata)
        .map_err(|e| BrowserError::ProfileError(format!("failed to serialize metadata: {e}")))?;
    write_private_file(&metadata_path, metadata_json.as_bytes())?;

    Ok(DiagnosticBundle {
        run_id: safe_run_id,
        dir,
        screenshot_path,
        accessibility_path,
        trace_path,
        metadata_path,
    })
}

fn redact_sensitive_kv(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < input.len() {
        let matched_prefix = SENSITIVE_KV_PREFIXES
            .iter()
            .find(|prefix| lower[i..].starts_with(**prefix));

        if let Some(prefix) = matched_prefix {
            let prefix_end = i + prefix.len();
            out.push_str(&input[i..prefix_end]);
            // Skip optional horizontal whitespace after ':' before the secret value.
            let mut val_start = prefix_end;
            while val_start < bytes.len() && (bytes[val_start] == b' ' || bytes[val_start] == b'\t')
            {
                out.push(bytes[val_start] as char);
                val_start += 1;
            }
            // Consume secret value until delimiter.
            let mut val_end = val_start;
            let is_header = prefix.ends_with(':');
            while val_end < bytes.len() {
                let b = bytes[val_end];
                if b == b'\n' || b == b'\r' {
                    break;
                }
                if !is_header
                    && (b == b';'
                        || b == b'&'
                        || b == b' '
                        || b == b'\t'
                        || b == b'"'
                        || b == b'\''
                        || b == b','
                        || b == b')'
                        || b == b']'
                        || b == b'}')
                {
                    break;
                }
                val_end += 1;
            }
            out.push_str("<redacted>");
            i = val_end;
        } else {
            let ch = input[i..].chars().next().expect("valid UTF-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

fn redact_phone_numbers(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if i + 11 <= bytes.len()
            && bytes[i] == b'1'
            && (b'3'..=b'9').contains(&bytes[i + 1])
            && bytes[i + 2..i + 11].iter().all(|b| b.is_ascii_digit())
        {
            let prev_is_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_is_digit = i + 11 < bytes.len() && bytes[i + 11].is_ascii_digit();
            if !prev_is_digit && !next_is_digit {
                out.push_str("<redacted_phone>");
                i += 11;
                continue;
            }
        }

        let ch = input[i..].chars().next().expect("valid UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_verification_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for line in input.split_inclusive('\n') {
        let lower = line.to_ascii_lowercase();
        let has_code_ctx = CODE_CONTEXT_KEYWORDS
            .iter()
            .any(|kw| line.contains(kw) || lower.contains(kw));
        if !has_code_ctx {
            out.push_str(line);
            continue;
        }

        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit() {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let len = i - start;
                if (4..=8).contains(&len) {
                    out.push_str("<redacted_code>");
                } else {
                    out.push_str(&line[start..i]);
                }
            } else {
                let ch = line[i..].chars().next().expect("valid UTF-8 boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n...<truncated>", &s[..end])
}

fn create_private_dir(path: &Path) -> BrowserResult<()> {
    fs::create_dir_all(path).map_err(|e| {
        BrowserError::ProfileError(format!(
            "failed to create diagnostics directory '{}': {e}",
            path.display()
        ))
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| {
            BrowserError::ProfileError(format!(
                "failed to set 0700 permissions on '{}': {e}",
                path.display()
            ))
        })?;
    }

    Ok(())
}

fn write_private_file(path: &Path, data: &[u8]) -> BrowserResult<()> {
    fs::write(path, data)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            BrowserError::ProfileError(format!(
                "failed to set 0600 permissions on '{}': {e}",
                path.display()
            ))
        })?;
    }

    Ok(())
}
