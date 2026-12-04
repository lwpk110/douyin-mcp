use std::path::{Path, PathBuf};

use crate::cli::CliError;

/// Locate `douyin-open-cli` in order:
/// 1. `--cli-path`
/// 2. `DOUYIN_OPEN_CLI_BIN`
/// 3. `PATH`
/// 4. OS default location (`%LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe` on Windows,
///    `~/.local/bin/douyin-open-cli` on macOS/Linux)
pub fn resolve_cli_path(cli_path_arg: Option<&Path>) -> Result<(PathBuf, &'static str), CliError> {
    if let Some(explicit) = cli_path_arg {
        if explicit.is_file() {
            return Ok((explicit.to_path_buf(), "flag:--cli-path"));
        }
        return Err(CliError::BinaryNotFound(format!(
            "--cli-path '{}' does not exist or is not a file",
            explicit.display()
        )));
    }

    if let Some(env_bin) = std::env::var_os("DOUYIN_OPEN_CLI_BIN") {
        if !env_bin.is_empty() {
            let candidate = PathBuf::from(&env_bin);
            if candidate.is_file() {
                return Ok((candidate, "env:DOUYIN_OPEN_CLI_BIN"));
            }
            return Err(CliError::BinaryNotFound(format!(
                "DOUYIN_OPEN_CLI_BIN='{}' does not exist or is not a file",
                candidate.display()
            )));
        }
    }

    if let Some(in_path) = find_in_path("douyin-open-cli") {
        return Ok((in_path, "PATH"));
    }

    if let Some(default_path) = os_default_cli_path() {
        if default_path.is_file() {
            return Ok((default_path, "os-default"));
        }
    }

    let hint = os_default_cli_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "OS default bin dir".to_string());
    Err(CliError::BinaryNotFound(format!(
        "douyin-open-cli binary not found in --cli-path, DOUYIN_OPEN_CLI_BIN, PATH, or default location ({hint})"
    )))
}

fn find_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        #[cfg(windows)]
        {
            for ext in ["", ".exe", ".cmd", ".bat"] {
                let candidate = dir.join(format!("{binary_name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let candidate = dir.join(binary_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn os_default_cli_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|local_app_data| {
            PathBuf::from(local_app_data)
                .join("douyin-open-cli")
                .join("bin")
                .join("douyin-open-cli.exe")
        })
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("bin")
                .join("douyin-open-cli")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_cli_path_takes_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("douyin-open-cli-custom");
        std::fs::write(&bin, b"stub").unwrap();
        let (resolved, source) = resolve_cli_path(Some(&bin)).unwrap();
        assert_eq!(resolved, bin);
        assert_eq!(source, "flag:--cli-path");
    }

    #[test]
    fn explicit_missing_path_returns_error() {
        let missing = PathBuf::from("Z:/definitely/does/not/exist/douyin-open-cli");
        let err = resolve_cli_path(Some(&missing)).unwrap_err();
        assert!(matches!(err, CliError::BinaryNotFound(_)));
    }
}
