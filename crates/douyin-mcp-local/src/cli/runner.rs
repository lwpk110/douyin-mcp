use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::process::Command;

use crate::cli::CliError;

/// Raw captured result from executing `douyin-open-cli`.
#[derive(Debug, Clone)]
pub struct CliCommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stderr_warnings: Vec<String>,
    pub json: Option<Value>,
    pub log_id: Option<String>,
}

/// Subprocess runner encapsulating credential isolation, stderr upgrade warning separation,
/// BOM-free UTF-8 `--data @FILE` serialization, and timeouts.
#[derive(Debug, Clone)]
pub struct CliRunner {
    cli_path: PathBuf,
    cli_source: &'static str,
    profile: Option<String>,
    auth_dir: Option<PathBuf>,
    profile_warning: Option<String>,
    timeout: Duration,
}

impl CliRunner {
    /// Construct a `CliRunner`.
    ///
    /// By default (`profile == None`), `DOUYIN_OPEN_CLI_AUTH_DIR` is NEVER set so
    /// `douyin-open-cli` uses the OS native encrypted credential store.
    /// Only when `--profile <name>` is explicitly provided does the runner create
    /// an isolated profile directory and emit a plaintext credential warning.
    pub fn new(
        cli_path: PathBuf,
        cli_source: &'static str,
        profile: Option<String>,
        data_dir: &Path,
        timeout: Duration,
    ) -> Result<Self, CliError> {
        let (auth_dir, profile_warning) = match profile.as_deref() {
            Some(name) => {
                validate_profile_name(name)?;
                let dir = data_dir.join("profiles").join(name).join("auth");
                ensure_private_dir(&dir)?;
                let warning = format!(
                    "Profile '{name}' overrides DOUYIN_OPEN_CLI_AUTH_DIR='{}'; credentials may be stored in plaintext on disk instead of OS native encrypted storage.",
                    dir.display()
                );
                (Some(dir), Some(warning))
            }
            None => (None, None),
        };

        Ok(Self {
            cli_path,
            cli_source,
            profile,
            auth_dir,
            profile_warning,
            timeout,
        })
    }

    pub fn cli_path(&self) -> &Path {
        &self.cli_path
    }

    pub fn cli_source(&self) -> &'static str {
        self.cli_source
    }

    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    pub fn auth_dir(&self) -> Option<&Path> {
        self.auth_dir.as_deref()
    }

    pub fn profile_warning(&self) -> Option<&str> {
        self.profile_warning.as_deref()
    }

    /// Execute CLI arguments and capture raw stdout/stderr + parsed JSON if present.
    pub async fn run_raw<I, S>(&self, args: I) -> Result<CliCommandOutput, CliError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let args_vec: Vec<std::ffi::OsString> = args
            .into_iter()
            .map(|s| s.as_ref().to_os_string())
            .collect();
        let command_label = args_vec
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");

        let mut cmd = Command::new(&self.cli_path);
        cmd.args(&args_vec)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Some(auth_dir) = &self.auth_dir {
            cmd.env("DOUYIN_OPEN_CLI_AUTH_DIR", auth_dir);
        }

        let child = cmd.spawn().map_err(|e| {
            CliError::ExecutionFailed(format!(
                "failed to spawn '{}': {e}",
                self.cli_path.display()
            ))
        })?;

        let output = match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                return Err(CliError::ExecutionFailed(format!(
                    "failed waiting for CLI '{command_label}': {e}"
                )));
            }
            Err(_) => {
                return Err(CliError::Timeout {
                    command: command_label,
                    timeout_ms: self.timeout.as_millis() as u64,
                });
            }
        };

        let exit_code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stderr_warnings = extract_stderr_warnings(&stderr);
        let json = parse_stdout_json(&stdout);
        let log_id = json.as_ref().and_then(extract_log_id);

        Ok(CliCommandOutput {
            exit_code,
            stdout,
            stderr,
            stderr_warnings,
            json,
            log_id,
        })
    }

    /// Execute CLI command expecting JSON output; ignores non-fatal upgrade warnings on stderr.
    pub async fn run_json<I, S>(&self, args: I) -> Result<CliCommandOutput, CliError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let out = self.run_raw(args).await?;
        if let Some(json) = &out.json {
            // If CLI exited cleanly with valid JSON, ignore stderr upgrade warnings.
            if out.exit_code == 0 {
                return Ok(out);
            }
            // Some CLI commands return structured JSON with err_no + exit_code != 0.
            // Let higher-level handlers inspect err_no when JSON is valid.
            if json.get("err_no").is_some() || json.get("status").is_some() {
                return Ok(out);
            }
        }

        if out.exit_code != 0 {
            let reason = non_upgrade_stderr(&out.stderr)
                .or_else(|| (!out.stdout.is_empty()).then_some(out.stdout.clone()))
                .unwrap_or_else(|| format!("exit code {}", out.exit_code));
            return Err(CliError::NonZeroExit {
                exit_code: out.exit_code,
                message: reason,
                log_id: out.log_id,
            });
        }

        Err(CliError::InvalidJson {
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    /// Execute a CLI command passing a JSON payload via a BOM-free UTF-8 `--data @FILE`.
    pub async fn run_json_with_data_file(
        &self,
        base_args: &[&str],
        payload: &Value,
    ) -> Result<CliCommandOutput, CliError> {
        let temp_file = write_bom_free_utf8_json(payload)?;
        let data_arg = format!("@{}", temp_file.path().display());
        let mut full_args: Vec<String> = base_args.iter().map(|s| (*s).to_string()).collect();
        full_args.push("--data".to_string());
        full_args.push(data_arg);
        self.run_json(full_args).await
    }
}

/// Write JSON payload as strict BOM-free UTF-8 temporary file for `--data @FILE`.
pub fn write_bom_free_utf8_json(payload: &Value) -> Result<NamedTempFile, CliError> {
    use std::io::Write as _;

    let bytes = serde_json::to_vec(payload)
        .map_err(|e| CliError::ExecutionFailed(format!("failed to serialize --data JSON: {e}")))?;
    debug_assert!(
        !bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "UTF-8 JSON must never contain a BOM"
    );
    let mut temp = tempfile::Builder::new()
        .prefix("douyin-cli-data-")
        .suffix(".json")
        .tempfile()
        .map_err(|e| CliError::ExecutionFailed(format!("failed to create temp file: {e}")))?;
    temp.write_all(&bytes)
        .and_then(|_| temp.flush())
        .map_err(|e| CliError::ExecutionFailed(format!("failed to write temp JSON file: {e}")))?;
    Ok(temp)
}

fn validate_profile_name(name: &str) -> Result<(), CliError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CliError::InvalidProfile(format!(
            "profile name '{name}' must match [A-Za-z0-9_-]+"
        )));
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<(), CliError> {
    std::fs::create_dir_all(path).map_err(|e| {
        CliError::ExecutionFailed(format!(
            "failed to create profile auth dir '{}': {e}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
            CliError::ExecutionFailed(format!(
                "failed to set 0700 permissions on '{}': {e}",
                path.display()
            ))
        })?;
    }
    Ok(())
}

fn parse_stdout_json(stdout: &str) -> Option<Value> {
    if stdout.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(stdout) {
        return Some(val);
    }
    // Fallback: locate the last JSON object line if stdout had banner text.
    for line in stdout.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                return Some(val);
            }
        }
    }
    None
}

pub fn extract_log_id(value: &Value) -> Option<String> {
    value
        .get("log_id")
        .or_else(|| value.pointer("/data/log_id"))
        .or_else(|| value.pointer("/extra/log_id"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

fn is_upgrade_warning(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("upgrade")
        || lower.contains("update available")
        || lower.contains("new version")
        || line.contains("升级")
        || line.contains("新版本")
}

fn extract_stderr_warnings(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && is_upgrade_warning(line))
        .map(ToString::to_string)
        .collect()
}

fn non_upgrade_stderr(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_upgrade_warning(line))
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(lines.join(" | "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bom_free_utf8_json_has_no_bom() {
        let payload = serde_json::json!({"title": "测试标题", "tags": ["效率"]});
        let file = write_bom_free_utf8_json(&payload).unwrap();
        let bytes = std::fs::read(file.path()).unwrap();
        assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed["title"], "测试标题");
    }

    #[test]
    fn upgrade_warnings_are_separated() {
        let stderr = "WARN: new version 1.0.13 available, please upgrade\n";
        let warnings = extract_stderr_warnings(stderr);
        assert_eq!(warnings.len(), 1);
        assert!(non_upgrade_stderr(stderr).is_none());
    }
}
