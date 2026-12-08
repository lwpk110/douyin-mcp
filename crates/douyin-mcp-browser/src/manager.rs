use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::cdp::{validate_cdp_endpoint, CdpBrowserDriver, CdpConfig};
use crate::diagnostics::sanitize_diagnostic_text;
use crate::driver::BrowserDriver;
use crate::error::{BrowserError, BrowserResult};
use crate::job::{
    derive_idempotency_key, JobStore, PostPublishReadback, PublishJobRecord, PublishJobState,
};
use crate::profile::{AccountId, ProfileManager};
use crate::publisher::{
    PublishExecutor, PublishOutcome, PublishProgressEvent, PublishRequest, PublishResult,
    PublishStage, PublisherConfig,
};

/// Factory trait for creating a [`BrowserDriver`] session for a publish job.
///
/// Production code uses [`CdpBrowserDriverFactory`]; offline unit/integration
/// tests inject a factory returning [`crate::MockBrowserDriver`].
#[async_trait]
pub trait BrowserDriverFactory: Send + Sync {
    async fn create_driver(
        &self,
        account_id: &AccountId,
        profile_dir: &Path,
        cdp_endpoint: Option<&str>,
    ) -> BrowserResult<Box<dyn BrowserDriver>>;
}

/// Production [`BrowserDriverFactory`] backed by [`CdpBrowserDriver`].
#[derive(Debug, Default, Clone, Copy)]
pub struct CdpBrowserDriverFactory;

#[async_trait]
impl BrowserDriverFactory for CdpBrowserDriverFactory {
    async fn create_driver(
        &self,
        _account_id: &AccountId,
        profile_dir: &Path,
        cdp_endpoint: Option<&str>,
    ) -> BrowserResult<Box<dyn BrowserDriver>> {
        let config = match cdp_endpoint.map(str::trim).filter(|s| !s.is_empty()) {
            Some(endpoint) => CdpConfig::attach_endpoint(endpoint),
            None => CdpConfig::launch_local(profile_dir),
        };
        let driver = CdpBrowserDriver::connect(config).await?;
        Ok(Box::new(driver))
    }
}

/// Optional non-blocking post-publish readback hook (e.g., `douyin-open-cli video list`).
///
/// Must NEVER block or fail a job that has already reached [`PublishJobState::Published`],
/// and must NEVER prompt for interactive login.
#[async_trait]
pub trait PostPublishReadbackProvider: Send + Sync {
    async fn readback(&self, request: &PublishRequest) -> PostPublishReadback;
}

/// Asynchronous publish job manager orchestrating persisted 10-state transitions,
/// `idempotency_key` deduplication, background execution, safe resume, cancellation,
/// and optional non-blocking post-publish readback (ADR-0001 Phase 3).
#[derive(Clone)]
pub struct PublishJobManager {
    store: JobStore,
    profile_manager: ProfileManager,
    executor: PublishExecutor,
    driver_factory: Arc<dyn BrowserDriverFactory>,
    readback_provider: Option<Arc<dyn PostPublishReadbackProvider>>,
    active_tokens: Arc<StdMutex<HashMap<String, CancellationToken>>>,
}

impl PublishJobManager {
    /// Construct a [`PublishJobManager`] with an explicit [`BrowserDriverFactory`]
    /// and optional [`PostPublishReadbackProvider`].
    pub fn new(
        data_dir: impl Into<PathBuf>,
        publisher_config: PublisherConfig,
        driver_factory: Arc<dyn BrowserDriverFactory>,
        readback_provider: Option<Arc<dyn PostPublishReadbackProvider>>,
    ) -> BrowserResult<Self> {
        let data_dir = data_dir.into();
        let store = JobStore::open(&data_dir)?;
        let profile_manager = ProfileManager::new(&data_dir);
        let executor = PublishExecutor::new(publisher_config, profile_manager.clone());
        let manager = Self {
            store,
            profile_manager,
            executor,
            driver_factory,
            readback_provider,
            active_tokens: Arc::new(StdMutex::new(HashMap::new())),
        };
        manager.recover_interrupted_jobs()?;
        Ok(manager)
    }

    /// Scan persisted jobs for interrupted/stale in-flight states left behind by
    /// a previous crashed or forcefully terminated process and transition them
    /// safely to [`PublishJobState::NeedsIntervention`].
    ///
    /// - Skips any job whose `job_id` is active in this manager or whose
    ///   `account_id` currently holds the OS advisory profile lock (avoiding
    ///   interference with live workers in another process).
    /// - Jobs interrupted in [`PublishJobState::Publishing`] are marked with
    ///   uncertain post-publish stage (`Publishing`/`Verifying`) and explicit
    ///   anti-duplicate guidance so `resume_job` verifies
    ///   `/creator-micro/content/manage` first instead of re-clicking Publish.
    pub fn recover_interrupted_jobs(&self) -> BrowserResult<Vec<PublishJobRecord>> {
        let jobs = self.store.list()?;
        let mut recovered = Vec::new();

        for job in jobs {
            if !job.state.is_in_flight() {
                continue;
            }

            if let Ok(active) = self.active_tokens.lock() {
                if active.contains_key(&job.job_id) {
                    continue;
                }
            }

            if self.profile_manager.is_account_locked(&job.account_id) {
                debug!(
                    job_id = %job.job_id,
                    account_id = %job.account_id,
                    state = %job.state,
                    "skipping recovery for in-flight job: account lock is held by an active worker"
                );
                continue;
            }

            let updated = self.store.update(&job.job_id, |rec| {
                if !rec.state.is_in_flight() {
                    return Ok(());
                }

                let prev_state = rec.state;
                if prev_state == PublishJobState::Publishing {
                    let stage = match rec.last_stage {
                        Some(PublishStage::Verifying) => PublishStage::Verifying,
                        _ => PublishStage::Publishing,
                    };
                    rec.last_stage = Some(stage);
                    rec.intervention_guidance = Some(build_intervention_guidance(
                        stage,
                        "process restarted while job was in 'publishing' state",
                    ));
                    rec.transition_to(
                        PublishJobState::NeedsIntervention,
                        "recovered interrupted 'publishing' job after process restart; verify Creator Center before resuming",
                    )?;
                } else {
                    let stage = rec
                        .last_stage
                        .unwrap_or_else(|| job_state_to_stage(prev_state));
                    rec.last_stage = Some(stage);
                    rec.intervention_guidance = Some(format!(
                        "Process restarted while job was in '{}' state. Inspect the browser window or Creator Center if needed, then call douyin_publish_resume to retry or douyin_publish_cancel to abort.",
                        prev_state.as_str()
                    ));
                    rec.transition_to(
                        PublishJobState::NeedsIntervention,
                        format!(
                            "recovered interrupted '{}' job after process restart",
                            prev_state.as_str()
                        ),
                    )?;
                }
                Ok(())
            })?;

            if updated.state == PublishJobState::NeedsIntervention {
                info!(
                    job_id = %updated.job_id,
                    account_id = %updated.account_id,
                    "recovered interrupted in-flight publish job into needs_intervention"
                );
                recovered.push(updated);
            }
        }

        Ok(recovered)
    }

    /// Convenience constructor using the production [`CdpBrowserDriverFactory`].
    pub fn with_cdp(
        data_dir: impl Into<PathBuf>,
        publisher_config: PublisherConfig,
        readback_provider: Option<Arc<dyn PostPublishReadbackProvider>>,
    ) -> BrowserResult<Self> {
        Self::new(
            data_dir,
            publisher_config,
            Arc::new(CdpBrowserDriverFactory),
            readback_provider,
        )
    }

    pub fn store(&self) -> &JobStore {
        &self.store
    }

    pub fn profile_manager(&self) -> &ProfileManager {
        &self.profile_manager
    }

    /// Validate input, enforce `idempotency_key` deduplication, persist a `pending`
    /// job, spawn background execution, and return the [`PublishJobRecord`] immediately.
    pub async fn submit_job(
        &self,
        request: PublishRequest,
        cdp_endpoint: Option<String>,
    ) -> BrowserResult<PublishJobRecord> {
        request.validate()?;
        let normalized_endpoint = match cdp_endpoint {
            Some(ep) if !ep.trim().is_empty() => {
                validate_cdp_endpoint(&ep)?;
                Some(ep.trim().to_string())
            }
            _ => None,
        };

        let idempotency_key = derive_idempotency_key(&request)?;
        let new_record =
            PublishJobRecord::new_pending(request, idempotency_key, normalized_endpoint);

        let (record, deduplicated) = self.store.create_or_deduplicate(new_record)?;
        if deduplicated {
            info!(
                job_id = %record.job_id,
                idempotency_key = %record.idempotency_key,
                state = %record.state,
                "deduplicated publish submission via idempotency_key"
            );
            return Ok(record);
        }

        self.spawn_job_task(record.job_id.clone(), false);
        Ok(record)
    }

    /// Query the latest persisted status of a publish job.
    pub async fn get_status(&self, job_id: &str) -> BrowserResult<PublishJobRecord> {
        self.store.load(job_id)
    }

    /// List all persisted publish jobs (newest first).
    pub async fn list_jobs(&self) -> BrowserResult<Vec<PublishJobRecord>> {
        self.store.list()
    }

    /// Resume a job currently paused in [`PublishJobState::NeedsIntervention`].
    ///
    /// - If the job paused during an uncertain post-publish stage (`Publishing` or
    ///   `Verifying`), verifies `/creator-micro/content/manage` first and NEVER
    ///   blindly double-clicks 「发布」.
    /// - Otherwise resumes the publish executor from auth/upload/edit/check.
    pub async fn resume_job(&self, job_id: &str) -> BrowserResult<PublishJobRecord> {
        {
            let active = self.active_tokens.lock().map_err(|_| {
                BrowserError::JobStoreError("active job registry poisoned".to_string())
            })?;
            if active.contains_key(job_id) {
                return Err(BrowserError::InvalidJobOperation(format!(
                    "publish job '{job_id}' already has an active execution task"
                )));
            }
        }

        let mut verify_only = false;
        let updated = self.store.update(job_id, |record| {
            if record.state != PublishJobState::NeedsIntervention {
                return Err(BrowserError::InvalidJobOperation(format!(
                    "cannot resume publish job '{}' in state '{}'; job must be in 'needs_intervention'",
                    record.job_id, record.state
                )));
            }
            verify_only = record.is_uncertain_post_publish();
            let (next_state, reason) = if verify_only {
                (
                    PublishJobState::Publishing,
                    "resuming uncertain post-publish job: verifying /creator-micro/content/manage without re-clicking Publish",
                )
            } else {
                (
                    PublishJobState::AwaitingAuth,
                    "resuming job after human intervention",
                )
            };
            record.intervention_guidance = None;
            record.transition_to(next_state, reason)
        })?;

        self.spawn_job_task(updated.job_id.clone(), verify_only);
        Ok(updated)
    }

    /// Cancel a job if it is in a cancellable state (`pending`, `awaiting_auth`,
    /// `uploading`, `editing`, `checking`, `needs_intervention`).
    ///
    /// Refuses cancellation for `publishing`, `published`, `failed`, or `cancelled`.
    pub async fn cancel_job(&self, job_id: &str) -> BrowserResult<PublishJobRecord> {
        let updated = self.store.update(job_id, |record| {
            if !record.state.is_cancellable() {
                return Err(BrowserError::InvalidJobOperation(format!(
                    "cannot cancel publish job '{}' in state '{}'",
                    record.job_id, record.state
                )));
            }
            record.transition_to(PublishJobState::Cancelled, "cancelled by user")
        })?;

        if let Ok(mut active) = self.active_tokens.lock() {
            if let Some(token) = active.remove(job_id) {
                token.cancel();
            }
        }

        Ok(updated)
    }

    /// Poll until `job_id` reaches a settled state (`published`, `needs_intervention`,
    /// `failed`, or `cancelled`) or `timeout` elapses.
    pub async fn wait_for_settled(
        &self,
        job_id: &str,
        timeout: Duration,
    ) -> BrowserResult<PublishJobRecord> {
        let deadline = Instant::now() + timeout;
        loop {
            let record = self.get_status(job_id).await?;
            if record.state.is_terminal() || record.state == PublishJobState::NeedsIntervention {
                return Ok(record);
            }
            if Instant::now() >= deadline {
                return Ok(record);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn spawn_job_task(&self, job_id: String, verify_manage_only: bool) {
        let cancel_token = CancellationToken::new();
        if let Ok(mut active) = self.active_tokens.lock() {
            active.insert(job_id.clone(), cancel_token.clone());
        }

        let manager = self.clone();
        tokio::spawn(async move {
            manager
                .run_job_background(&job_id, verify_manage_only, cancel_token)
                .await;
            if let Ok(mut active) = manager.active_tokens.lock() {
                active.remove(&job_id);
            }
        });
    }

    async fn run_job_background(
        &self,
        job_id: &str,
        verify_manage_only: bool,
        cancel_token: CancellationToken,
    ) {
        let record = match self.store.load(job_id) {
            Ok(rec) => rec,
            Err(err) => {
                warn!(job_id, error = %err, "failed to load publish job for background execution");
                return;
            }
        };

        if record.state == PublishJobState::Cancelled || cancel_token.is_cancelled() {
            debug!(
                job_id,
                "publish job already cancelled before browser startup"
            );
            return;
        }

        let account_lock = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                debug!(job_id, "publish job cancelled while waiting for account lock");
                return;
            }
            res = self.profile_manager.acquire_lock(&record.account_id) => {
                match res {
                    Ok(guard) => guard,
                    Err(err) => {
                        self.record_failure(job_id, None, format!("account lock setup failed: {err}"));
                        return;
                    }
                }
            }
        };

        // Re-check cancellation after acquiring the per-account lock.
        if cancel_token.is_cancelled()
            || matches!(
                self.store.load(job_id),
                Ok(ref latest) if latest.state == PublishJobState::Cancelled
            )
        {
            debug!(
                job_id,
                "publish job cancelled before browser startup after lock acquisition"
            );
            return;
        }

        let profile_dir = account_lock.profile_dir().to_path_buf();

        let driver = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                debug!(job_id, "publish job cancelled while creating browser driver");
                return;
            }
            res = self.driver_factory.create_driver(
                &record.account_id,
                &profile_dir,
                record.cdp_endpoint.as_deref(),
            ) => {
                match res {
                    Ok(driver) => driver,
                    Err(err) => {
                        self.record_failure(job_id, None, format!("failed to initialize browser driver: {err}"));
                        return;
                    }
                }
            }
        };

        let store_for_cb = self.store.clone();
        let job_id_for_cb = job_id.to_string();
        let on_progress = move |event: PublishProgressEvent| {
            apply_progress_event(&store_for_cb, &job_id_for_cb, event);
        };

        let exec_outcome = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                debug!(job_id, "publish job cancelled during execution");
                let _ = driver.close().await;
                return;
            }
            res = async {
                if verify_manage_only {
                    self.executor
                        .verify_manage_page_only_holding_lock(
                            &account_lock,
                            driver.as_ref(),
                            &record.request,
                            on_progress,
                        )
                        .await
                } else {
                    self.executor
                        .execute_holding_lock(
                            &account_lock,
                            driver.as_ref(),
                            &record.request,
                            on_progress,
                        )
                        .await
                }
            } => res,
        };

        let _ = driver.close().await;
        drop(account_lock);

        if cancel_token.is_cancelled() {
            return;
        }

        match exec_outcome {
            Ok(publish_result) => {
                self.apply_publish_result(job_id, &record.request, publish_result);
            }
            Err(err) => {
                self.record_failure(job_id, None, err.to_string());
            }
        }
    }

    fn apply_publish_result(&self, job_id: &str, request: &PublishRequest, result: PublishResult) {
        let mut reached_published = false;
        let update_res = self.store.update(job_id, |rec| {
            if rec.state == PublishJobState::Cancelled {
                return Ok(());
            }

            match result.outcome {
                PublishOutcome::Published {
                    manage_url,
                    verified_via_manage_page,
                } => {
                    if rec.state != PublishJobState::Published
                        && rec.state.can_transition_to(PublishJobState::Published)
                    {
                        rec.transition_to(
                            PublishJobState::Published,
                            "video published and verified",
                        )?;
                    }
                    rec.manage_url = Some(manage_url);
                    rec.verified_via_manage_page = Some(verified_via_manage_page);
                    rec.intervention_guidance = None;
                    rec.error = None;
                    reached_published = rec.state == PublishJobState::Published;
                }
                PublishOutcome::NeedsIntervention { stage, reason } => {
                    rec.last_stage = Some(stage);
                    rec.intervention_guidance = Some(build_intervention_guidance(stage, &reason));
                    rec.diagnostics = result.diagnostics;
                    if rec.state != PublishJobState::NeedsIntervention
                        && rec
                            .state
                            .can_transition_to(PublishJobState::NeedsIntervention)
                    {
                        rec.transition_to(PublishJobState::NeedsIntervention, reason)?;
                    }
                }
                PublishOutcome::Failed { stage, reason } => {
                    rec.last_stage = Some(stage);
                    rec.error = Some(sanitize_diagnostic_text(&reason));
                    rec.diagnostics = result.diagnostics;
                    if rec.state != PublishJobState::Failed
                        && rec.state.can_transition_to(PublishJobState::Failed)
                    {
                        rec.transition_to(PublishJobState::Failed, reason)?;
                    }
                }
            }
            Ok(())
        });

        if let Err(err) = update_res {
            warn!(job_id, error = %err, "failed to persist final publish job outcome");
            return;
        }

        if reached_published {
            if let Some(provider) = self.readback_provider.clone() {
                let store = self.store.clone();
                let job_id_owned = job_id.to_string();
                let req_owned = request.clone();
                tokio::spawn(async move {
                    let readback = provider.readback(&req_owned).await;
                    let _ = store.update(&job_id_owned, |rec| {
                        rec.readback = Some(readback);
                        Ok(())
                    });
                });
            }
        }
    }

    fn record_failure(&self, job_id: &str, stage: Option<PublishStage>, reason: String) {
        let sanitized = sanitize_diagnostic_text(&reason);
        let _ = self.store.update(job_id, |rec| {
            if rec.state.is_terminal() {
                return Ok(());
            }
            if let Some(st) = stage {
                rec.last_stage = Some(st);
            }
            rec.error = Some(sanitized.clone());
            if rec.state.can_transition_to(PublishJobState::Failed) {
                rec.transition_to(PublishJobState::Failed, sanitized)?;
            }
            Ok(())
        });
    }
}

fn apply_progress_event(store: &JobStore, job_id: &str, event: PublishProgressEvent) {
    let target_state = stage_to_job_state(event.stage);
    let _ = store.update(job_id, |rec| {
        if rec.state == PublishJobState::Cancelled || rec.state.is_terminal() {
            return Ok(());
        }
        let msg = event.message.clone();
        let stage = event.stage;
        rec.append_progress(event);

        if let Some(next_state) = target_state {
            let allow_self_loop =
                stage == PublishStage::RemediatingCover && rec.state == PublishJobState::Checking;
            if (rec.state != next_state || allow_self_loop) && rec.state.can_transition_to(next_state)
            {
                rec.transition_to(next_state, msg)?;
            }
        }

        if rec.state == PublishJobState::AwaitingAuth {
            rec.intervention_guidance = Some(
                "Please scan the QR code or complete login in the visible Douyin Creator Center browser window; publishing will continue automatically once authenticated."
                    .to_string(),
            );
        } else if rec.state != PublishJobState::NeedsIntervention {
            rec.intervention_guidance = None;
        }

        Ok(())
    });
}

fn stage_to_job_state(stage: PublishStage) -> Option<PublishJobState> {
    match stage {
        PublishStage::Validating | PublishStage::DismissingDraft => None,
        PublishStage::AwaitingAuth => Some(PublishJobState::AwaitingAuth),
        PublishStage::Uploading => Some(PublishJobState::Uploading),
        PublishStage::Editing => Some(PublishJobState::Editing),
        PublishStage::Checking | PublishStage::RemediatingCover => Some(PublishJobState::Checking),
        PublishStage::Publishing => Some(PublishJobState::Publishing),
        PublishStage::Verifying => None,
        PublishStage::Completed => Some(PublishJobState::Published),
    }
}

fn job_state_to_stage(state: PublishJobState) -> PublishStage {
    match state {
        PublishJobState::Pending | PublishJobState::AwaitingAuth => PublishStage::AwaitingAuth,
        PublishJobState::Uploading => PublishStage::Uploading,
        PublishJobState::Editing => PublishStage::Editing,
        PublishJobState::Checking => PublishStage::Checking,
        PublishJobState::Publishing => PublishStage::Publishing,
        PublishJobState::Published => PublishStage::Completed,
        PublishJobState::NeedsIntervention
        | PublishJobState::Failed
        | PublishJobState::Cancelled => PublishStage::Validating,
    }
}

fn build_intervention_guidance(stage: PublishStage, reason: &str) -> String {
    let clean_reason = sanitize_diagnostic_text(reason);
    match stage {
        PublishStage::Publishing | PublishStage::Verifying => format!(
            "Uncertain post-publish state ({clean_reason}). Inspect the visible browser window and /creator-micro/content/manage, resolve any verification challenge, then call douyin_publish_resume (it will verify /creator-micro/content/manage first and will NOT double-click Publish)."
        ),
        PublishStage::AwaitingAuth => format!(
            "Authentication required ({clean_reason}). Complete QR login or verification in the visible Chrome window, then call douyin_publish_resume."
        ),
        _ => format!(
            "Human intervention required at stage '{}' ({clean_reason}). Resolve the prompt or risk-control challenge in the visible Chrome window, then call douyin_publish_resume.",
            stage.as_str()
        ),
    }
}
