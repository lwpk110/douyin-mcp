use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use chrono::Utc;
use douyin_mcp_browser::{
    AccountId, PostPublishReadback, PostPublishReadbackProvider, PublishJobManager, PublishRequest,
    PublishVisibility, PublisherConfig,
};
use tracing::{debug, warn};

use crate::{
    auth::AuthManager,
    cli::{resolve_cli_path, CliRunner},
    config::{LocalConfig, PublishCliAction, PublishVisibilityArg},
    services::video::fetch_video_list,
};

/// Default timeout when waiting for a CLI `publish start` / `publish resume` job to settle.
const DEFAULT_CLI_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

/// Optional, non-blocking post-publish readback provider backed by `douyin-open-cli`.
///
/// Silently checks `auth status` first (NEVER invokes `auth login` or prompts).
/// When authenticated, queries `video list --count 10` and attempts to match the
/// newly published video title. Any auth miss or CLI failure is recorded cleanly
/// without ever affecting the `published` job status.
pub struct OpenCliReadbackProvider {
    auth: Arc<AuthManager>,
    runner: Arc<CliRunner>,
}

impl OpenCliReadbackProvider {
    pub fn new(auth: Arc<AuthManager>, runner: Arc<CliRunner>) -> Self {
        Self { auth, runner }
    }
}

#[async_trait]
impl PostPublishReadbackProvider for OpenCliReadbackProvider {
    async fn readback(&self, request: &PublishRequest) -> PostPublishReadback {
        let checked_at = Utc::now().to_rfc3339();

        // Silent auth check — NEVER triggers QR login or blocks on interactive auth.
        let auth_summary = match self.auth.status().await {
            Ok(summary) => summary,
            Err(err) => {
                debug!(error = %err, "skipping post-publish open-cli readback: status check failed");
                return PostPublishReadback {
                    status: "skipped_unavailable".to_string(),
                    checked_at,
                    aweme_id: None,
                    desc: None,
                    share_url: None,
                    message: Some(
                        "douyin-open-cli auth status unavailable; skipped readback".to_string(),
                    ),
                };
            }
        };

        if !auth_summary.authenticated {
            debug!("skipping post-publish open-cli readback: CLI not logged in");
            return PostPublishReadback {
                status: "skipped_unauthenticated".to_string(),
                checked_at,
                aweme_id: None,
                desc: None,
                share_url: None,
                message: Some(
                    "douyin-open-cli is not logged in; skipped optional post-publish readback"
                        .to_string(),
                ),
            };
        }

        let list = match fetch_video_list(&self.runner, None, None, None, Some(10)).await {
            Ok(res) => res,
            Err(err) => {
                warn!(error = %err, "optional post-publish open-cli video list readback failed");
                return PostPublishReadback {
                    status: "error".to_string(),
                    checked_at,
                    aweme_id: None,
                    desc: None,
                    share_url: None,
                    message: Some(format!(
                        "optional open-cli video list readback failed: {err}"
                    )),
                };
            }
        };

        let probe: String = request.title.trim().chars().take(16).collect();
        if !probe.is_empty() {
            if let Some(matched) = list
                .items
                .into_iter()
                .find(|item| item.desc.contains(&probe))
            {
                return PostPublishReadback {
                    status: "matched".to_string(),
                    checked_at,
                    aweme_id: Some(matched.aweme_id),
                    desc: Some(matched.desc),
                    share_url: matched.share_url,
                    message: Some(
                        "matched newly published video via douyin-open-cli video list".to_string(),
                    ),
                };
            }
        }

        PostPublishReadback {
            status: "not_found_yet".to_string(),
            checked_at,
            aweme_id: None,
            desc: None,
            share_url: None,
            message: Some(
                "video not yet indexed in douyin-open-cli video list (publish already confirmed via Creator Center)"
                    .to_string(),
            ),
        }
    }
}

/// Build a production [`PublishJobManager`] using `CdpBrowserDriverFactory` and
/// an optional [`OpenCliReadbackProvider`].
pub fn build_publish_manager(
    data_dir: &Path,
    readback_provider: Option<Arc<dyn PostPublishReadbackProvider>>,
) -> anyhow::Result<PublishJobManager> {
    PublishJobManager::with_cdp(data_dir, PublisherConfig::default(), readback_provider)
        .context("failed to initialize browser publish job manager")
}

/// Build an optional [`OpenCliReadbackProvider`] on a best-effort basis for CLI subcommands.
/// If `douyin-open-cli` is not installed, returns `None` so browser publishing still works.
fn try_build_readback_provider(
    config: &LocalConfig,
) -> Option<Arc<dyn PostPublishReadbackProvider>> {
    let (cli_path, cli_source) = resolve_cli_path(config.cli_path.as_deref()).ok()?;
    let runner = Arc::new(
        CliRunner::new(
            cli_path,
            cli_source,
            config.profile.clone(),
            &config.data_dir,
            config.cli_timeout,
        )
        .ok()?,
    );
    let auth = Arc::new(AuthManager::new(runner.clone(), config.no_browser));
    Some(Arc::new(OpenCliReadbackProvider::new(auth, runner)))
}

/// Execute `douyin-mcp-local publish <start|status|resume|cancel>` from the local CLI.
pub async fn run_publish_cli(config: LocalConfig, action: PublishCliAction) -> anyhow::Result<()> {
    let is_write = !matches!(action, PublishCliAction::Status { .. });
    if config.read_only && is_write {
        anyhow::bail!("cannot execute write publish subcommand when --read-only is enabled");
    }

    let readback = try_build_readback_provider(&config);
    let manager = build_publish_manager(&config.data_dir, readback)?;

    let record = match action {
        PublishCliAction::Start(start) => {
            let account_id = AccountId::new(start.account_id).context("invalid --account-id")?;
            let visibility = start.visibility.map(map_visibility_arg);
            let request = PublishRequest {
                account_id,
                video_path: start.video,
                title: start.title,
                caption: start.caption.unwrap_or_default(),
                hashtags: start.hashtags,
                visibility,
                idempotency_key: start.idempotency_key,
            };
            let submitted = manager
                .submit_job(request, start.cdp_endpoint)
                .await
                .context("failed to submit publish job")?;
            if start.no_wait || submitted.deduplicated {
                submitted
            } else {
                manager
                    .wait_for_settled(&submitted.job_id, DEFAULT_CLI_WAIT_TIMEOUT)
                    .await
                    .context("failed while waiting for publish job")?
            }
        }
        PublishCliAction::Status { job_id } => manager
            .get_status(&job_id)
            .await
            .context("failed to query publish job status")?,
        PublishCliAction::Resume { job_id, no_wait } => {
            let resumed = manager
                .resume_job(&job_id)
                .await
                .context("failed to resume publish job")?;
            if no_wait {
                resumed
            } else {
                manager
                    .wait_for_settled(&resumed.job_id, DEFAULT_CLI_WAIT_TIMEOUT)
                    .await
                    .context("failed while waiting for resumed publish job")?
            }
        }
        PublishCliAction::Cancel { job_id } => manager
            .cancel_job(&job_id)
            .await
            .context("failed to cancel publish job")?,
    };

    let json = serde_json::to_string_pretty(&record)?;
    println!("{json}");
    Ok(())
}

fn map_visibility_arg(arg: PublishVisibilityArg) -> PublishVisibility {
    match arg {
        PublishVisibilityArg::Public => PublishVisibility::Public,
        PublishVisibilityArg::Friends => PublishVisibility::Friends,
        PublishVisibilityArg::Private => PublishVisibility::Private,
    }
}
