use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::cli::{extract_log_id, CliCommandOutput, CliError, CliRunner};

const DEFAULT_CONFIRM_TTL: Duration = Duration::from_secs(300);

/// Explicit allowlist of supported `douyin-open-cli` write subcommands.
pub const ALLOWED_WRITE_COMMANDS: &[&[&str]] = &[&["publish", "create"]];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WriteMode {
    Preview,
    Execute,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteGuardOutcome {
    pub status: String,
    pub executed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arg_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_back_suggestion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingToken {
    arg_hash: String,
    expires_at: Instant,
}

#[derive(Debug, thiserror::Error)]
pub enum WriteGuardError {
    #[error("server is running in --read-only mode; write actions are disabled")]
    ReadOnlyMode,

    #[error("confirm_token is required when mode='execute'")]
    MissingConfirmToken,

    #[error("invalid or unknown confirm_token")]
    InvalidConfirmToken,

    #[error("confirm_token has expired; re-run with mode='preview'")]
    ExpiredConfirmToken,

    #[error("confirm_token does not match the normalized command/arguments")]
    ArgumentMismatch,

    #[error("write preview failed: {0}")]
    PreviewFailed(String),

    #[error("invalid write command: {0}")]
    InvalidCommand(String),
}

/// Validate write command tokens against `ALLOWED_WRITE_COMMANDS`, rejecting
/// empty tokens, whitespace, and any flag-like `-` prefix injection.
pub fn validate_write_command(command_parts: &[&str]) -> Result<(), WriteGuardError> {
    if command_parts.is_empty() {
        return Err(WriteGuardError::InvalidCommand(
            "command must not be empty".to_string(),
        ));
    }
    for part in command_parts {
        if part.is_empty() {
            return Err(WriteGuardError::InvalidCommand(
                "command tokens must not be empty".to_string(),
            ));
        }
        if part.chars().any(char::is_whitespace) {
            return Err(WriteGuardError::InvalidCommand(format!(
                "command token '{part}' must not contain whitespace"
            )));
        }
        if part.starts_with('-') {
            return Err(WriteGuardError::InvalidCommand(format!(
                "flag-like token '{part}' is not permitted in command"
            )));
        }
    }
    if !ALLOWED_WRITE_COMMANDS.contains(&command_parts) {
        return Err(WriteGuardError::InvalidCommand(format!(
            "unsupported write subcommand '{}'; allowed: publish create",
            command_parts.join(" ")
        )));
    }
    Ok(())
}

/// Two-phase write safety guard implementing `--dry-run` preview tokens,
/// canonical SHA-256 argument binding, single-use consumption, and strict
/// no-auto-retry on uncertain write outcomes (`REQUEST_TIMEOUT`, `REQUEST_CANCELED`,
/// `WRITE_OUTCOME_UNKNOWN`).
pub struct WriteGuard {
    runner: Arc<CliRunner>,
    read_only: bool,
    ttl: Duration,
    tokens: Arc<Mutex<HashMap<String, PendingToken>>>,
}

impl WriteGuard {
    pub fn new(runner: Arc<CliRunner>, read_only: bool) -> Self {
        Self::with_ttl(runner, read_only, DEFAULT_CONFIRM_TTL)
    }

    pub fn with_ttl(runner: Arc<CliRunner>, read_only: bool, ttl: Duration) -> Self {
        Self {
            runner,
            read_only,
            ttl,
            tokens: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Execute either `Preview` (`--dry-run`, mints short-lived `confirm_token`)
    /// or `Execute` (atomically consumes `confirm_token` and runs `--yes` ONCE).
    pub async fn handle_write_command(
        &self,
        command_parts: &[&str],
        payload: &Value,
        mode: WriteMode,
        confirm_token: Option<&str>,
    ) -> Result<WriteGuardOutcome, WriteGuardError> {
        if self.read_only {
            return Err(WriteGuardError::ReadOnlyMode);
        }
        validate_write_command(command_parts)?;

        let arg_hash = compute_arg_hash(self.runner.profile(), command_parts, payload);

        match mode {
            WriteMode::Preview => {
                let mut args: Vec<&str> = command_parts.to_vec();
                args.push("--dry-run");
                let out = self
                    .runner
                    .run_json_with_data_file(&args, payload)
                    .await
                    .map_err(|e| WriteGuardError::PreviewFailed(e.to_string()))?;

                let log_id = out
                    .log_id
                    .clone()
                    .or_else(|| out.json.as_ref().and_then(extract_log_id));
                if let Some(code) = out.json.as_ref().and_then(extract_uncertain_code) {
                    let suffix = log_id
                        .as_deref()
                        .map(|id| format!(" (log_id={id})"))
                        .unwrap_or_default();
                    return Err(WriteGuardError::PreviewFailed(format!(
                        "dry-run returned uncertain outcome '{code}'{suffix}"
                    )));
                }
                if let Some(err_detail) = detect_cli_error(&out) {
                    let suffix = log_id
                        .as_deref()
                        .map(|id| format!(" (log_id={id})"))
                        .unwrap_or_default();
                    return Err(WriteGuardError::PreviewFailed(format!(
                        "{}{suffix}",
                        err_detail.summary
                    )));
                }

                let token = format!("wct_{}", Uuid::new_v4().simple());
                {
                    let mut store = self.tokens.lock().await;
                    let now = Instant::now();
                    store.retain(|_, v| v.expires_at > now);
                    store.insert(
                        token.clone(),
                        PendingToken {
                            arg_hash: arg_hash.clone(),
                            expires_at: now + self.ttl,
                        },
                    );
                }

                Ok(WriteGuardOutcome {
                    status: "preview".to_string(),
                    executed: false,
                    confirm_token: Some(token),
                    expires_in_seconds: Some(self.ttl.as_secs()),
                    arg_hash: Some(arg_hash),
                    result: out.json,
                    log_id,
                    read_back_suggestion: None,
                    message: Some(
                        "Dry-run preview succeeded. Pass confirm_token with mode='execute' and identical arguments within 5 minutes to execute once."
                            .to_string(),
                    ),
                })
            }
            WriteMode::Execute => {
                let token_key = confirm_token
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or(WriteGuardError::MissingConfirmToken)?;

                {
                    let mut store = self.tokens.lock().await;
                    let now = Instant::now();
                    let entry = store
                        .remove(token_key)
                        .ok_or(WriteGuardError::InvalidConfirmToken)?;
                    if entry.expires_at <= now {
                        return Err(WriteGuardError::ExpiredConfirmToken);
                    }
                    if entry.arg_hash != arg_hash {
                        // Do not re-insert: compromised/mismatched attempt invalidates token.
                        return Err(WriteGuardError::ArgumentMismatch);
                    }
                }

                // Single-attempt execution: NEVER auto-retry on timeout/uncertain outcomes.
                let mut args: Vec<&str> = command_parts.to_vec();
                args.push("--yes");
                match self.runner.run_json_with_data_file(&args, payload).await {
                    Ok(out) => {
                        let log_id = out
                            .log_id
                            .clone()
                            .or_else(|| out.json.as_ref().and_then(extract_log_id));
                        if let Some(code) = out.json.as_ref().and_then(extract_uncertain_code) {
                            return Ok(uncertain_outcome_response(
                                &code,
                                Some(arg_hash),
                                log_id,
                                out.json,
                            ));
                        }
                        if let Some(err_detail) = detect_cli_error(&out) {
                            let mut result_obj = serde_json::Map::new();
                            result_obj
                                .insert("exit_code".to_string(), serde_json::json!(out.exit_code));
                            if let Some(code) = err_detail.code {
                                result_obj.insert("code".to_string(), Value::String(code));
                            }
                            if let Some(err_no) = err_detail.err_no {
                                result_obj
                                    .insert("err_no".to_string(), serde_json::json!(err_no));
                            }
                            result_obj.insert(
                                "error".to_string(),
                                Value::String(err_detail.summary.clone()),
                            );
                            if let Some(raw) = out.json {
                                result_obj.insert("raw".to_string(), raw);
                            }
                            return Ok(WriteGuardOutcome {
                                status: "failed".to_string(),
                                executed: false,
                                confirm_token: None,
                                expires_in_seconds: None,
                                arg_hash: Some(arg_hash),
                                result: Some(Value::Object(result_obj)),
                                log_id,
                                read_back_suggestion: Some(
                                    "Inspect the CLI error and run douyin_video_list to confirm current account state."
                                        .to_string(),
                                ),
                                message: Some(format!(
                                    "Write command failed ({}); not retried automatically.",
                                    err_detail.summary
                                )),
                            });
                        }
                        Ok(WriteGuardOutcome {
                            status: "executed".to_string(),
                            executed: true,
                            confirm_token: None,
                            expires_in_seconds: None,
                            arg_hash: Some(arg_hash),
                            result: out.json,
                            log_id,
                            read_back_suggestion: None,
                            message: Some("Write command executed once with --yes.".to_string()),
                        })
                    }
                    Err(CliError::Timeout { command, timeout_ms }) => Ok(WriteGuardOutcome {
                        status: "unknown".to_string(),
                        executed: false,
                        confirm_token: None,
                        expires_in_seconds: None,
                        arg_hash: Some(arg_hash),
                        result: None,
                        log_id: None,
                        read_back_suggestion: Some(
                            "Call douyin_video_list to verify whether the write took effect before creating a new preview."
                                .to_string(),
                        ),
                        message: Some(format!(
                            "REQUEST_TIMEOUT after {timeout_ms}ms on '{command}'. Auto-retry suppressed to prevent duplicate writes."
                        )),
                    }),
                    Err(CliError::NonZeroExit {
                        exit_code,
                        message,
                        log_id,
                    }) => {
                        let upper = message.to_ascii_uppercase();
                        if is_uncertain_outcome_code(&upper) {
                            return Ok(uncertain_outcome_response(
                                "WRITE_OUTCOME_UNKNOWN",
                                Some(arg_hash),
                                log_id,
                                Some(serde_json::json!({ "exit_code": exit_code, "message": message })),
                            ));
                        }
                        Ok(WriteGuardOutcome {
                            status: "failed".to_string(),
                            executed: false,
                            confirm_token: None,
                            expires_in_seconds: None,
                            arg_hash: Some(arg_hash),
                            result: Some(serde_json::json!({
                                "exit_code": exit_code,
                                "error": message,
                            })),
                            log_id,
                            read_back_suggestion: Some(
                                "Inspect the CLI error and run douyin_video_list to confirm current account state."
                                    .to_string(),
                            ),
                            message: Some("Write command failed; not retried automatically.".to_string()),
                        })
                    }
                    Err(other) => Ok(uncertain_outcome_response(
                        "WRITE_OUTCOME_UNKNOWN",
                        Some(arg_hash),
                        None,
                        Some(serde_json::json!({ "error": other.to_string() })),
                    )),
                }
            }
        }
    }
}

fn uncertain_outcome_response(
    code: &str,
    arg_hash: Option<String>,
    log_id: Option<String>,
    result: Option<Value>,
) -> WriteGuardOutcome {
    WriteGuardOutcome {
        status: "unknown".to_string(),
        executed: false,
        confirm_token: None,
        expires_in_seconds: None,
        arg_hash,
        result,
        log_id,
        read_back_suggestion: Some(
            "Write outcome is uncertain. Read back state with douyin_video_list (or douyin_status) before taking further write action."
                .to_string(),
        ),
        message: Some(format!(
            "Execution outcome uncertain ({code}); auto-retry is strictly disabled."
        )),
    }
}

fn is_uncertain_outcome_code(s: &str) -> bool {
    s.contains("REQUEST_TIMEOUT")
        || s.contains("REQUEST_CANCELED")
        || s.contains("WRITE_OUTCOME_UNKNOWN")
}

struct CliErrorDetail {
    code: Option<String>,
    err_no: Option<i64>,
    summary: String,
}

fn value_to_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn non_empty_str(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_nonzero_err_no(json: &Value) -> Option<i64> {
    ["/data/err_no", "/err_no"]
        .into_iter()
        .find_map(|ptr| json.pointer(ptr).and_then(value_to_i64).filter(|n| *n != 0))
}

fn has_error_field(json: &Value) -> bool {
    match json.get("error") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(_) => true,
    }
}

fn extract_uncertain_code(json: &Value) -> Option<String> {
    [
        "/error/code",
        "/data/code",
        "/data/status",
        "/code",
        "/status",
    ]
    .into_iter()
    .filter_map(|ptr| json.pointer(ptr).and_then(non_empty_str))
    .map(|s| s.to_ascii_uppercase())
    .find(|s| is_uncertain_outcome_code(s))
}

fn detect_cli_error(out: &CliCommandOutput) -> Option<CliErrorDetail> {
    let json = out.json.as_ref().unwrap_or(&Value::Null);
    let ok_false = json.get("ok").and_then(|v| v.as_bool()) == Some(false);
    let err_no = extract_nonzero_err_no(json);
    let has_error = has_error_field(json);

    if out.exit_code == 0 && !ok_false && err_no.is_none() && !has_error {
        return None;
    }

    let code = ["/error/code", "/data/code", "/code"]
        .into_iter()
        .find_map(|ptr| json.pointer(ptr).and_then(non_empty_str));
    let msg = [
        "/error/message",
        "/data/err_msg",
        "/err_msg",
        "/message",
        "/error",
    ]
    .into_iter()
    .find_map(|ptr| json.pointer(ptr).and_then(non_empty_str));

    let mut prefixes = Vec::new();
    if let Some(ref c) = code {
        prefixes.push(c.clone());
    }
    if let Some(n) = err_no {
        prefixes.push(format!("err_no={n}"));
    }

    let summary = match (prefixes.is_empty(), msg) {
        (false, Some(m)) => format!("{}: {m}", prefixes.join(", ")),
        (false, None) => prefixes.join(", "),
        (true, Some(m)) => m,
        (true, None) if ok_false => "CLI returned ok=false".to_string(),
        (true, None) if has_error => "CLI returned an error".to_string(),
        (true, None) => format!("CLI exited with code {}", out.exit_code),
    };

    Some(CliErrorDetail {
        code,
        err_no,
        summary,
    })
}

/// Deterministic SHA-256 over `(profile, command_parts, canonical_sorted_json_args)`.
pub fn compute_arg_hash(profile: Option<&str>, command_parts: &[&str], payload: &Value) -> String {
    let canonical = canonicalize_json(payload);
    let envelope = serde_json::json!({
        "profile": profile.unwrap_or(""),
        "command": command_parts,
        "args": canonical,
    });
    let serialized = serde_json::to_string(&envelope).unwrap_or_default();
    let digest = Sha256::digest(serialized.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write_behavior_script(
        dir: &std::path::Path,
        name: &str,
        counter_file: &std::path::Path,
        behavior: &str,
    ) -> PathBuf {
        #[cfg(windows)]
        {
            let script = dir.join(format!("{name}.cmd"));
            let counter_str = counter_file.display().to_string();
            let yes_body = match behavior {
                "timeout" => format!(
                    "echo x>>\"{counter_str}\"\r\n\
                     ping -n 4 127.0.0.1 >nul\r\n\
                     exit /b 0"
                ),
                "unknown" => format!(
                    "echo x>>\"{counter_str}\"\r\n\
                     echo {{\"err_no\":0,\"code\":\"WRITE_OUTCOME_UNKNOWN\",\"log_id\":\"log_uncertain_99\"}}\r\n\
                     exit /b 0"
                ),
                _ => format!(
                    "echo x>>\"{counter_str}\"\r\n\
                     echo {{\"err_no\":0,\"log_id\":\"log_exec_1\",\"data\":{{\"published\":true}}}}\r\n\
                     exit /b 0"
                ),
            };
            let content = format!(
                "@echo off\r\n\
                setlocal enabledelayedexpansion\r\n\
                set MODE=unknown\r\n\
                for %%A in (%*) do (\r\n\
                  if \"%%~A\"==\"--dry-run\" set MODE=dryrun\r\n\
                  if \"%%~A\"==\"--yes\" set MODE=yes\r\n\
                )\r\n\
                if \"!MODE!\"==\"dryrun\" (\r\n\
                  echo {{\"err_no\":0,\"log_id\":\"log_preview_1\",\"data\":{{\"dry_run\":true}}}}\r\n\
                  exit /b 0\r\n\
                )\r\n\
                if \"!MODE!\"==\"yes\" (\r\n\
                  {yes_body}\r\n\
                )\r\n\
                exit /b 2\r\n"
            );
            std::fs::write(&script, content).unwrap();
            script
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join(format!("{name}.sh"));
            let counter_str = counter_file.display().to_string();
            let yes_body = match behavior {
                "timeout" => format!("echo x >> \"{counter_str}\"\nsleep 2\nexit 0"),
                "unknown" => format!(
                    "echo x >> \"{counter_str}\"\necho '{{\"err_no\":0,\"code\":\"WRITE_OUTCOME_UNKNOWN\",\"log_id\":\"log_uncertain_99\"}}'\nexit 0"
                ),
                _ => format!(
                    "echo x >> \"{counter_str}\"\necho '{{\"err_no\":0,\"log_id\":\"log_exec_1\",\"data\":{{\"published\":true}}}}'\nexit 0"
                ),
            };
            let content = format!(
                "#!/bin/sh\n\
                MODE=unknown\n\
                for arg in \"$@\"; do\n\
                  if [ \"$arg\" = \"--dry-run\" ]; then MODE=dryrun; fi\n\
                  if [ \"$arg\" = \"--yes\" ]; then MODE=yes; fi\n\
                done\n\
                if [ \"$MODE\" = \"dryrun\" ]; then\n\
                  echo '{{\"err_no\":0,\"log_id\":\"log_preview_1\",\"data\":{{\"dry_run\":true}}}}'\n\
                  exit 0\n\
                fi\n\
                if [ \"$MODE\" = \"yes\" ]; then\n\
                  {yes_body}\n\
                fi\n\
                exit 2\n"
            );
            std::fs::write(&script, content).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            script
        }
    }

    fn write_test_script(dir: &std::path::Path, counter_file: &std::path::Path) -> PathBuf {
        write_behavior_script(dir, "mock_write_cli", counter_file, "ok")
    }

    #[test]
    fn canonical_hash_is_order_independent() {
        let a = serde_json::json!({"b": 2, "a": 1, "nested": {"y": true, "x": false}});
        let b = serde_json::json!({"nested": {"x": false, "y": true}, "a": 1, "b": 2});
        assert_eq!(
            compute_arg_hash(Some("p1"), &["publish", "create"], &a),
            compute_arg_hash(Some("p1"), &["publish", "create"], &b)
        );
        assert_ne!(
            compute_arg_hash(Some("p1"), &["publish", "create"], &a),
            compute_arg_hash(Some("p2"), &["publish", "create"], &a)
        );
    }

    #[tokio::test]
    async fn preview_then_execute_succeeds_and_rejects_replay_mutated_expired_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("exec_count.txt");
        let script = write_test_script(dir.path(), &counter);
        let runner = Arc::new(
            CliRunner::new(
                script,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );

        let guard = WriteGuard::new(runner.clone(), false);
        let payload = serde_json::json!({"title": "demo", "visibility": "private"});

        // 1. Preview -> Execute succeeds.
        let preview = guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap();
        assert_eq!(preview.status, "preview");
        let token = preview.confirm_token.clone().unwrap();

        let executed = guard
            .handle_write_command(
                &["publish", "create"],
                &payload,
                WriteMode::Execute,
                Some(&token),
            )
            .await
            .unwrap();
        assert!(executed.executed);
        assert_eq!(executed.status, "executed");

        // 2. Replay rejected.
        let replay = guard
            .handle_write_command(
                &["publish", "create"],
                &payload,
                WriteMode::Execute,
                Some(&token),
            )
            .await
            .unwrap_err();
        assert!(matches!(replay, WriteGuardError::InvalidConfirmToken));

        // 3. Mutated args rejected.
        let preview2 = guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap();
        let token2 = preview2.confirm_token.unwrap();
        let mutated_payload = serde_json::json!({"title": "mutated", "visibility": "public"});
        let mismatch = guard
            .handle_write_command(
                &["publish", "create"],
                &mutated_payload,
                WriteMode::Execute,
                Some(&token2),
            )
            .await
            .unwrap_err();
        assert!(matches!(mismatch, WriteGuardError::ArgumentMismatch));

        // 4. Expired token rejected.
        let short_guard = WriteGuard::with_ttl(runner.clone(), false, Duration::from_millis(20));
        let preview3 = short_guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap();
        let token3 = preview3.confirm_token.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let expired = short_guard
            .handle_write_command(
                &["publish", "create"],
                &payload,
                WriteMode::Execute,
                Some(&token3),
            )
            .await
            .unwrap_err();
        assert!(matches!(expired, WriteGuardError::ExpiredConfirmToken));

        // 5. Read-only mode rejected.
        let ro_guard = WriteGuard::new(runner, true);
        let ro_err = ro_guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap_err();
        assert!(matches!(ro_err, WriteGuardError::ReadOnlyMode));

        // Only 1 real --yes execution occurred across all checks.
        let lines = std::fs::read_to_string(&counter).unwrap();
        assert_eq!(lines.lines().count(), 1);
    }

    #[tokio::test]
    async fn timeout_and_uncertain_outcome_never_auto_retry() {
        let dir = tempfile::tempdir().unwrap();

        // Case A: timeout returns WRITE_OUTCOME_UNKNOWN and executes --yes strictly once.
        let timeout_counter = dir.path().join("timeout_count.txt");
        let timeout_script =
            write_behavior_script(dir.path(), "mock_timeout", &timeout_counter, "timeout");
        let timeout_runner = Arc::new(
            CliRunner::new(
                timeout_script,
                "test",
                None,
                dir.path(),
                Duration::from_millis(500),
            )
            .unwrap(),
        );
        let timeout_guard = WriteGuard::new(timeout_runner, false);
        let payload = serde_json::json!({"title": "timeout-case"});
        let preview = timeout_guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap();
        let token = preview.confirm_token.unwrap();
        let outcome = timeout_guard
            .handle_write_command(
                &["publish", "create"],
                &payload,
                WriteMode::Execute,
                Some(&token),
            )
            .await
            .unwrap();
        assert!(!outcome.executed);
        assert_eq!(outcome.status, "unknown");
        assert!(outcome
            .message
            .as_deref()
            .unwrap()
            .contains("REQUEST_TIMEOUT"));
        assert!(outcome.read_back_suggestion.is_some());
        assert_eq!(
            std::fs::read_to_string(&timeout_counter)
                .unwrap()
                .lines()
                .count(),
            1
        );

        // Case B: CLI returns WRITE_OUTCOME_UNKNOWN -> preserves log_id, no retry.
        let unknown_counter = dir.path().join("unknown_count.txt");
        let unknown_script =
            write_behavior_script(dir.path(), "mock_unknown", &unknown_counter, "unknown");
        let unknown_runner = Arc::new(
            CliRunner::new(
                unknown_script,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let unknown_guard = WriteGuard::new(unknown_runner, false);
        let preview2 = unknown_guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap();
        let token2 = preview2.confirm_token.unwrap();
        let outcome2 = unknown_guard
            .handle_write_command(
                &["publish", "create"],
                &payload,
                WriteMode::Execute,
                Some(&token2),
            )
            .await
            .unwrap();
        assert!(!outcome2.executed);
        assert_eq!(outcome2.status, "unknown");
        assert!(outcome2
            .message
            .as_deref()
            .unwrap()
            .contains("WRITE_OUTCOME_UNKNOWN"));
        assert_eq!(outcome2.log_id.as_deref(), Some("log_uncertain_99"));
        assert!(outcome2.read_back_suggestion.is_some());
        assert_eq!(
            std::fs::read_to_string(&unknown_counter)
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    fn write_envelope_script(
        dir: &std::path::Path,
        name: &str,
        counter_file: &std::path::Path,
        preview_payload: &str,
        preview_exit: i32,
        yes_payload: &str,
        yes_exit: i32,
    ) -> PathBuf {
        let preview_path = dir.join(format!("{name}_preview.json"));
        let yes_path = dir.join(format!("{name}_yes.json"));
        std::fs::write(&preview_path, preview_payload.as_bytes()).unwrap();
        std::fs::write(&yes_path, yes_payload.as_bytes()).unwrap();

        #[cfg(windows)]
        {
            let script = dir.join(format!("{name}.cmd"));
            let content = format!(
                "@echo off\r\n\
                setlocal enabledelayedexpansion\r\n\
                set MODE=unknown\r\n\
                for %%A in (%*) do (\r\n\
                  if \"%%~A\"==\"--dry-run\" set MODE=dryrun\r\n\
                  if \"%%~A\"==\"--yes\" set MODE=yes\r\n\
                )\r\n\
                if \"!MODE!\"==\"dryrun\" (\r\n\
                  type \"{}\"\r\n\
                  exit /b {preview_exit}\r\n\
                )\r\n\
                if \"!MODE!\"==\"yes\" (\r\n\
                  echo x>>\"{}\"\r\n\
                  type \"{}\"\r\n\
                  exit /b {yes_exit}\r\n\
                )\r\n\
                exit /b 2\r\n",
                preview_path.display(),
                counter_file.display(),
                yes_path.display()
            );
            std::fs::write(&script, content).unwrap();
            script
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join(format!("{name}.sh"));
            let content = format!(
                "#!/bin/sh\n\
                MODE=unknown\n\
                for arg in \"$@\"; do\n\
                  if [ \"$arg\" = \"--dry-run\" ]; then MODE=dryrun; fi\n\
                  if [ \"$arg\" = \"--yes\" ]; then MODE=yes; fi\n\
                done\n\
                if [ \"$MODE\" = \"dryrun\" ]; then\n\
                  cat \"{}\"\n\
                  exit {preview_exit}\n\
                fi\n\
                if [ \"$MODE\" = \"yes\" ]; then\n\
                  echo x >> \"{}\"\n\
                  cat \"{}\"\n\
                  exit {yes_exit}\n\
                fi\n\
                exit 2\n",
                preview_path.display(),
                counter_file.display(),
                yes_path.display()
            );
            std::fs::write(&script, content).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            script
        }
    }

    #[tokio::test]
    async fn live_1_0_12_uncertain_and_failed_execute_envelopes() {
        let dir = tempfile::tempdir().unwrap();
        let preview_ok = r#"{"ok":true,"data":{"dry_run":true},"meta":{"schema_version":"1"}}"#;
        let payload = serde_json::json!({"title": "1.0.12-test"});

        for (name, error_code, expected_log_id) in [
            ("unknown_1012", "WRITE_OUTCOME_UNKNOWN", "log_unknown_1012"),
            ("timeout_1012", "REQUEST_TIMEOUT", "log_timeout_1012"),
            ("canceled_1012", "REQUEST_CANCELED", "log_canceled_1012"),
        ] {
            let counter = dir.path().join(format!("{name}_count.txt"));
            let yes_json = format!(
                r#"{{"ok":false,"error":{{"code":"{error_code}","message":"uncertain write outcome","retryable":false,"log_id":"{expected_log_id}"}},"meta":{{"schema_version":"1"}}}}"#
            );
            let script =
                write_envelope_script(dir.path(), name, &counter, preview_ok, 0, &yes_json, 1);
            let runner = Arc::new(
                CliRunner::new(
                    script,
                    "test",
                    None,
                    dir.path(),
                    Duration::from_millis(5000),
                )
                .unwrap(),
            );
            let guard = WriteGuard::new(runner, false);
            let preview = guard
                .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
                .await
                .unwrap();
            let token = preview.confirm_token.unwrap();

            let outcome = guard
                .handle_write_command(
                    &["publish", "create"],
                    &payload,
                    WriteMode::Execute,
                    Some(&token),
                )
                .await
                .unwrap();
            assert!(!outcome.executed, "{name} must never mark executed=true");
            assert_eq!(outcome.status, "unknown");
            assert!(outcome.read_back_suggestion.is_some());
            assert_eq!(outcome.log_id.as_deref(), Some(expected_log_id));
            assert!(outcome.message.as_deref().unwrap().contains(error_code));
            assert_eq!(
                std::fs::read_to_string(&counter).unwrap().lines().count(),
                1
            );
        }

        // Definite failure: ok=false, exit_code=1, OPENAPI_ERROR + data.err_no
        let fail_counter = dir.path().join("openapi_fail_count.txt");
        let fail_yes = r#"{"ok":false,"data":{"err_no":28001001,"err_msg":"invalid content","log_id":"log_openapi_fail_1"},"error":{"code":"OPENAPI_ERROR","message":"invalid content","retryable":false,"http_status":400,"log_id":"log_openapi_fail_1"},"meta":{"schema_version":"1"}}"#;
        let fail_script = write_envelope_script(
            dir.path(),
            "openapi_fail",
            &fail_counter,
            preview_ok,
            0,
            fail_yes,
            1,
        );
        let fail_runner = Arc::new(
            CliRunner::new(
                fail_script,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let fail_guard = WriteGuard::new(fail_runner, false);
        let preview = fail_guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap();
        let token = preview.confirm_token.unwrap();
        let outcome = fail_guard
            .handle_write_command(
                &["publish", "create"],
                &payload,
                WriteMode::Execute,
                Some(&token),
            )
            .await
            .unwrap();
        assert!(!outcome.executed);
        assert_eq!(outcome.status, "failed");
        assert_eq!(outcome.log_id.as_deref(), Some("log_openapi_fail_1"));
        assert!(outcome.read_back_suggestion.is_some());
        let result = outcome.result.unwrap();
        assert_eq!(result["exit_code"], 1);
        assert_eq!(result["code"], "OPENAPI_ERROR");
        assert_eq!(result["err_no"], 28001001);
        assert!(result["error"]
            .as_str()
            .unwrap()
            .contains("invalid content"));
        assert_eq!(
            std::fs::read_to_string(&fail_counter)
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn live_1_0_12_failed_preview_does_not_mint_confirm_token() {
        let dir = tempfile::tempdir().unwrap();
        let payload = serde_json::json!({"title": "bad-preview"});
        let yes_unused = r#"{"ok":true}"#;

        // Case 1: ok=false + exit 1 + OPENAPI_ERROR during --dry-run
        let counter1 = dir.path().join("preview_fail_1.txt");
        let preview_err = r#"{"ok":false,"error":{"code":"OPENAPI_ERROR","message":"dry-run rejected","log_id":"log_preview_err_1"}}"#;
        let script1 = write_envelope_script(
            dir.path(),
            "preview_err_1",
            &counter1,
            preview_err,
            1,
            yes_unused,
            0,
        );
        let runner1 = Arc::new(
            CliRunner::new(
                script1,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let guard1 = WriteGuard::new(runner1, false);
        let err1 = guard1
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap_err();
        match err1 {
            WriteGuardError::PreviewFailed(msg) => {
                assert!(msg.contains("OPENAPI_ERROR"));
                assert!(msg.contains("dry-run rejected"));
                assert!(msg.contains("log_preview_err_1"));
            }
            other => panic!("expected PreviewFailed, got {other:?}"),
        }
        assert!(guard1.tokens.lock().await.is_empty());

        // Case 2: exit 0 or 1 with nested /data/err_no != 0 during --dry-run
        let counter2 = dir.path().join("preview_fail_2.txt");
        let preview_errno = r#"{"data":{"err_no":28001009,"err_msg":"quota exceeded","log_id":"log_preview_err_2"}}"#;
        let script2 = write_envelope_script(
            dir.path(),
            "preview_err_2",
            &counter2,
            preview_errno,
            1,
            yes_unused,
            0,
        );
        let runner2 = Arc::new(
            CliRunner::new(
                script2,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let guard2 = WriteGuard::new(runner2, false);
        let err2 = guard2
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap_err();
        assert!(matches!(err2, WriteGuardError::PreviewFailed(_)));
        assert!(guard2.tokens.lock().await.is_empty());
    }

    #[tokio::test]
    async fn disallowed_and_flag_injected_commands_are_rejected_in_preview_and_execute() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("allowlist_exec.txt");
        let script = write_test_script(dir.path(), &counter);
        let runner = Arc::new(
            CliRunner::new(
                script,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let guard = WriteGuard::new(runner, false);
        let payload = serde_json::json!({"title": "allowlist-check"});

        // Mint a real token for valid command to ensure execute validation runs too.
        let valid_preview = guard
            .handle_write_command(&["publish", "create"], &payload, WriteMode::Preview, None)
            .await
            .unwrap();
        let valid_token = valid_preview.confirm_token.unwrap();

        let bad_commands: &[&[&str]] = &[
            &["publish", "create", "--debug-unsafe"],
            &["publish", "create", "--yes"],
            &["auth", "logout"],
            &[],
            &["publish", ""],
            &["publish ", "create"],
        ];

        for cmd in bad_commands {
            let preview_err = guard
                .handle_write_command(cmd, &payload, WriteMode::Preview, None)
                .await
                .unwrap_err();
            assert!(
                matches!(preview_err, WriteGuardError::InvalidCommand(_)),
                "preview should reject {cmd:?}, got {preview_err:?}"
            );

            let exec_err = guard
                .handle_write_command(cmd, &payload, WriteMode::Execute, Some(&valid_token))
                .await
                .unwrap_err();
            assert!(
                matches!(exec_err, WriteGuardError::InvalidCommand(_)),
                "execute should reject {cmd:?}, got {exec_err:?}"
            );
        }

        assert!(!counter.exists());
    }
}
