use std::collections::BTreeSet;

use douyin_mcp_common::CapabilityMatrix;

use crate::cli::{CliError, CliRunner};

/// Probe `<cli> --version`, `<cli> --help`, and subcommand `--help` to build
/// the runtime capability matrix without hardcoding command assumptions.
pub async fn probe_capabilities(runner: &CliRunner) -> Result<CapabilityMatrix, CliError> {
    let version_out = runner.run_raw(["--version"]).await?;
    if version_out.exit_code != 0 && version_out.stdout.is_empty() {
        return Err(CliError::ProbeFailed(format!(
            "--version exited with {}: {}",
            version_out.exit_code, version_out.stderr
        )));
    }
    let cli_version = parse_version_string(&version_out.stdout, &version_out.stderr);

    let root_help = runner.run_raw(["--help"]).await?;
    let root_text = format!("{}\n{}", root_help.stdout, root_help.stderr);

    let mut discovered = BTreeSet::new();
    let candidate_groups = ["auth", "video", "user", "publish"];
    let mut active_groups = Vec::new();
    for group in candidate_groups {
        if help_mentions_token(&root_text, group) {
            discovered.insert(group.to_string());
            active_groups.push(group);
        }
    }

    // Also probe core groups if help formatting omitted a token.
    for core in ["auth", "video", "user"] {
        if !active_groups.contains(&core) {
            active_groups.push(core);
        }
    }

    let mut auth_login = false;
    let mut auth_status = false;
    let mut auth_logout = false;
    let mut video_list = false;
    let mut video_text = false;
    let mut user_favorites = false;
    let mut supports_write_commands = false;

    for group in active_groups {
        let out = runner.run_raw([group, "--help"]).await?;
        let text = format!("{}\n{}", out.stdout, out.stderr);
        match group {
            "auth" => {
                if help_mentions_token(&text, "login") {
                    auth_login = true;
                    discovered.insert("auth login".to_string());
                }
                if help_mentions_token(&text, "status") {
                    auth_status = true;
                    discovered.insert("auth status".to_string());
                }
                if help_mentions_token(&text, "logout") {
                    auth_logout = true;
                    discovered.insert("auth logout".to_string());
                }
            }
            "video" => {
                if help_mentions_token(&text, "list") {
                    video_list = true;
                    discovered.insert("video list".to_string());
                }
                if help_mentions_token(&text, "text") {
                    video_text = true;
                    discovered.insert("video text".to_string());
                }
            }
            "user" => {
                if help_mentions_token(&text, "favorites") {
                    user_favorites = true;
                    discovered.insert("user favorites".to_string());
                }
            }
            "publish" => {
                if out.exit_code == 0 && help_mentions_token(&text, "create") {
                    supports_write_commands = true;
                    discovered.insert("publish create".to_string());
                }
            }
            _ => {}
        }
    }

    Ok(CapabilityMatrix {
        cli_version,
        cli_path: runner.cli_path().display().to_string(),
        auth_login,
        auth_status,
        auth_logout,
        video_list,
        video_text,
        user_favorites,
        supports_write_commands,
        discovered_commands: discovered.into_iter().collect(),
    })
}

fn parse_version_string(stdout: &str, stderr: &str) -> String {
    let combined = if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    combined
        .split_whitespace()
        .find(|tok| tok.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or(combined)
        .to_string()
}

fn help_mentions_token(help_text: &str, token: &str) -> bool {
    help_text.lines().any(|line| {
        line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .any(|word| word == token)
    })
}
