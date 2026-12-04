use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::cli::{CliError, CliRunner};

const DEFAULT_CONFIRM_TTL: Duration = Duration::from_secs(300);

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
                    log_id: out.log_id,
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
                        let code_str = out
                            .json
                            .as_ref()
                            .and_then(|j| j.get("code").or_else(|| j.get("status")))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_ascii_uppercase();
                        if is_uncertain_outcome_code(&code_str) {
                            return Ok(uncertain_outcome_response(
                                code_str,
                                out.log_id,
                                out.json,
                            ));
                        }
                        Ok(WriteGuardOutcome {
                            status: "executed".to_string(),
                            executed: true,
                            confirm_token: None,
                            expires_in_seconds: None,
                            arg_hash: Some(arg_hash),
                            result: out.json,
                            log_id: out.log_id,
                            read_back_suggestion: None,
                            message: Some("Write command executed once with --yes.".to_string()),
                        })
                    }
                    Err(CliError::Timeout { command, timeout_ms }) => Ok(WriteGuardOutcome {
                        status: "WRITE_OUTCOME_UNKNOWN".to_string(),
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
                                "WRITE_OUTCOME_UNKNOWN".to_string(),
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
                        "WRITE_OUTCOME_UNKNOWN".to_string(),
                        None,
                        Some(serde_json::json!({ "error": other.to_string() })),
                    )),
                }
            }
        }
    }
}

fn uncertain_outcome_response(
    status: String,
    log_id: Option<String>,
    result: Option<Value>,
) -> WriteGuardOutcome {
    WriteGuardOutcome {
        status,
        executed: false,
        confirm_token: None,
        expires_in_seconds: None,
        arg_hash: None,
        result,
        log_id,
        read_back_suggestion: Some(
            "Write outcome is uncertain. Read back state with douyin_video_list (or douyin_status) before taking further write action."
                .to_string(),
        ),
        message: Some(
            "Execution outcome uncertain (REQUEST_TIMEOUT / REQUEST_CANCELED / WRITE_OUTCOME_UNKNOWN); auto-retry is strictly disabled."
                .to_string(),
        ),
    }
}

fn is_uncertain_outcome_code(s: &str) -> bool {
    s.contains("REQUEST_TIMEOUT")
        || s.contains("REQUEST_CANCELED")
        || s.contains("WRITE_OUTCOME_UNKNOWN")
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
        assert_eq!(outcome.status, "WRITE_OUTCOME_UNKNOWN");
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
        assert_eq!(outcome2.status, "WRITE_OUTCOME_UNKNOWN");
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
}
