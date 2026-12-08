use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::debug;
use uuid::Uuid;

use crate::diagnostics::{sanitize_diagnostic_text, sanitize_url, DiagnosticBundle};
use crate::error::{BrowserError, BrowserResult};
use crate::profile::AccountId;
use crate::publisher::{PublishProgressEvent, PublishRequest, PublishStage, PublishVisibility};

const JOBS_DIR_NAME: &str = "jobs";
const IDEMPOTENCY_INDEX_FILE: &str = "idempotency.json";
const MAX_IDEMPOTENCY_KEY_LEN: usize = 128;
const MAX_PROGRESS_LOG_ENTRIES: usize = 200;

/// Full 10-state persisted lifecycle of an async publish job (ADR-0001 Section 5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishJobState {
    Pending,
    AwaitingAuth,
    Uploading,
    Editing,
    Checking,
    Publishing,
    Published,
    NeedsIntervention,
    Failed,
    Cancelled,
}

impl PublishJobState {
    /// All 10 states in canonical ADR-0001 order.
    pub const ALL: [Self; 10] = [
        Self::Pending,
        Self::AwaitingAuth,
        Self::Uploading,
        Self::Editing,
        Self::Checking,
        Self::Publishing,
        Self::Published,
        Self::NeedsIntervention,
        Self::Failed,
        Self::Cancelled,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::AwaitingAuth => "awaiting_auth",
            Self::Uploading => "uploading",
            Self::Editing => "editing",
            Self::Checking => "checking",
            Self::Publishing => "publishing",
            Self::Published => "published",
            Self::NeedsIntervention => "needs_intervention",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether transitioning from `self` to `next` is legal per the ADR-0001 state diagram.
    pub const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Pending => matches!(
                next,
                Self::AwaitingAuth
                    | Self::Uploading
                    | Self::NeedsIntervention
                    | Self::Cancelled
                    | Self::Failed
            ),
            Self::AwaitingAuth => matches!(
                next,
                Self::Uploading | Self::NeedsIntervention | Self::Cancelled | Self::Failed
            ),
            Self::Uploading => matches!(
                next,
                Self::Editing | Self::NeedsIntervention | Self::Cancelled | Self::Failed
            ),
            Self::Editing => matches!(
                next,
                Self::Checking | Self::NeedsIntervention | Self::Cancelled | Self::Failed
            ),
            Self::Checking => matches!(
                next,
                Self::Checking
                    | Self::Publishing
                    | Self::NeedsIntervention
                    | Self::Cancelled
                    | Self::Failed
            ),
            // Once in `publishing`, cancellation is strictly forbidden to avoid
            // inconsistent/duplicate publish states.
            Self::Publishing => {
                matches!(
                    next,
                    Self::Published | Self::NeedsIntervention | Self::Failed
                )
            }
            Self::NeedsIntervention => matches!(
                next,
                Self::AwaitingAuth
                    | Self::Uploading
                    | Self::Editing
                    | Self::Checking
                    | Self::Publishing
                    | Self::Published
                    | Self::Cancelled
                    | Self::Failed
            ),
            Self::Published | Self::Failed | Self::Cancelled => false,
        }
    }

    /// Whether the job is in a terminal state (`published`, `failed`, or `cancelled`).
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Published | Self::Failed | Self::Cancelled)
    }

    /// Whether the job is still active (in-flight or paused for intervention).
    pub const fn is_active(self) -> bool {
        !self.is_terminal()
    }

    /// Whether the job is actively executing in-flight (not terminal and not
    /// already paused in `needs_intervention`).
    pub const fn is_in_flight(self) -> bool {
        matches!(
            self,
            Self::Pending
                | Self::AwaitingAuth
                | Self::Uploading
                | Self::Editing
                | Self::Checking
                | Self::Publishing
        )
    }

    /// Whether the job can be cancelled safely (`publishing` and terminal states are excluded).
    pub const fn is_cancellable(self) -> bool {
        matches!(
            self,
            Self::Pending
                | Self::AwaitingAuth
                | Self::Uploading
                | Self::Editing
                | Self::Checking
                | Self::NeedsIntervention
        )
    }
}

impl fmt::Display for PublishJobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single recorded state transition in a job's persisted audit trail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateTransitionRecord {
    pub from: PublishJobState,
    pub to: PublishJobState,
    pub reason: String,
    pub timestamp: String,
}

/// Optional non-blocking post-publish verification summary from `douyin-open-cli`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostPublishReadback {
    /// One of: `matched`, `not_found_yet`, `skipped_unauthenticated`, `skipped_unavailable`, `error`.
    pub status: String,
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aweme_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Persisted record for a single async publish job (`<data_dir>/jobs/<job_id>.json`).
///
/// Strictly contains zero sensitive credentials (cookies, tokens, passwords).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishJobRecord {
    pub job_id: String,
    pub idempotency_key: String,
    pub account_id: AccountId,
    pub state: PublishJobState,
    pub request: PublishRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdp_endpoint: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stage: Option<PublishStage>,
    #[serde(default)]
    pub state_history: Vec<StateTransitionRecord>,
    #[serde(default)]
    pub progress_log: Vec<PublishProgressEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intervention_guidance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manage_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_via_manage_page: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<DiagnosticBundle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readback: Option<PostPublishReadback>,
    /// Transient indicator set to `true` when `submit_job` returned an existing
    /// deduplicated job via `idempotency_key`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub deduplicated: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl PublishJobRecord {
    /// Construct a new job in the initial `Pending` state.
    pub fn new_pending(
        mut request: PublishRequest,
        idempotency_key: String,
        cdp_endpoint: Option<String>,
    ) -> Self {
        let now = Utc::now().to_rfc3339();
        request.idempotency_key = Some(idempotency_key.clone());
        let job_id = format!("pub_{}", Uuid::new_v4().simple());
        let sanitized_endpoint = cdp_endpoint
            .map(|ep| ep.trim().to_string())
            .filter(|ep| !ep.is_empty());

        Self {
            job_id,
            idempotency_key,
            account_id: request.account_id.clone(),
            state: PublishJobState::Pending,
            request,
            cdp_endpoint: sanitized_endpoint,
            created_at: now.clone(),
            updated_at: now,
            last_stage: None,
            state_history: Vec::new(),
            progress_log: Vec::new(),
            intervention_guidance: None,
            error: None,
            manage_url: None,
            verified_via_manage_page: None,
            diagnostics: None,
            readback: None,
            deduplicated: false,
        }
    }

    /// Enforce legal state transition and append an audit entry.
    pub fn transition_to(
        &mut self,
        next: PublishJobState,
        reason: impl Into<String>,
    ) -> BrowserResult<()> {
        if !self.state.can_transition_to(next) {
            return Err(BrowserError::InvalidStateTransition {
                from: self.state.as_str().to_string(),
                to: next.as_str().to_string(),
            });
        }
        let now = Utc::now().to_rfc3339();
        let from = self.state;
        self.state = next;
        self.updated_at = now.clone();
        self.state_history.push(StateTransitionRecord {
            from,
            to: next,
            reason: sanitize_diagnostic_text(&reason.into()),
            timestamp: now,
        });
        if next == PublishJobState::Published || next == PublishJobState::Cancelled {
            self.intervention_guidance = None;
        }
        Ok(())
    }

    /// Append a progress event, capping the in-record log to keep JSON files bounded.
    pub fn append_progress(&mut self, event: PublishProgressEvent) {
        self.last_stage = Some(event.stage);
        self.updated_at = Utc::now().to_rfc3339();
        if self.progress_log.len() >= MAX_PROGRESS_LOG_ENTRIES {
            self.progress_log.remove(0);
        }
        self.progress_log.push(event);
    }

    /// Returns `true` when the job paused during or after clicking 「发布」
    /// (`Publishing` or `Verifying`), meaning `resume_job` MUST check
    /// `/creator-micro/content/manage` first rather than re-clicking Publish.
    pub fn is_uncertain_post_publish(&self) -> bool {
        matches!(
            self.last_stage,
            Some(PublishStage::Publishing | PublishStage::Verifying)
        )
    }

    /// Sanitize URLs and textual fields before persisting.
    pub fn sanitize_for_persistence(&mut self) {
        self.deduplicated = false;
        if let Some(ref mut guidance) = self.intervention_guidance {
            *guidance = sanitize_diagnostic_text(guidance);
        }
        if let Some(ref mut err) = self.error {
            *err = sanitize_diagnostic_text(err);
        }
        if let Some(ref mut url) = self.manage_url {
            *url = sanitize_url(url);
        }
    }
}

/// Derive or validate the `idempotency_key` for a [`PublishRequest`].
///
/// - If `request.idempotency_key` is provided and non-empty, validates it and returns it.
/// - Otherwise computes a deterministic SHA-256 hex key over:
///   `account_id` + streaming SHA-256 of the local video file bytes + normalized
///   publish intent (`title`, `caption`, `hashtags`, `visibility`).
pub fn derive_idempotency_key(request: &PublishRequest) -> BrowserResult<String> {
    if let Some(raw) = request.idempotency_key.as_deref() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed.len() > MAX_IDEMPOTENCY_KEY_LEN {
                return Err(BrowserError::InvalidInput(format!(
                    "idempotency_key exceeds maximum length of {MAX_IDEMPOTENCY_KEY_LEN} bytes"
                )));
            }
            if trimmed.chars().any(char::is_control) {
                return Err(BrowserError::InvalidInput(
                    "idempotency_key must not contain control characters".to_string(),
                ));
            }
            return Ok(trimmed.to_string());
        }
    }

    let video_hash = hash_file_sha256(&request.video_path)?;
    let visibility = match request.visibility.unwrap_or_default() {
        PublishVisibility::Public => "public",
        PublishVisibility::Friends => "friends",
        PublishVisibility::Private => "private",
    };

    let canonical = serde_json::json!({
        "account_id": request.account_id.as_str(),
        "video_sha256": video_hash,
        "title": request.title.trim(),
        "caption": request.caption.trim(),
        "hashtags": request.normalized_hashtags(),
        "visibility": visibility,
    });
    let serialized = serde_json::to_string(&canonical).map_err(|e| {
        BrowserError::JobStoreError(format!("failed to serialize idempotency payload: {e}"))
    })?;

    let digest = Sha256::digest(serialized.as_bytes());
    Ok(format!("idem_{}", encode_hex(&digest)))
}

fn hash_file_sha256(path: &Path) -> BrowserResult<String> {
    let mut file = File::open(path).map_err(|e| {
        BrowserError::InvalidInput(format!(
            "failed to open video file '{}' for hashing: {e}",
            path.display()
        ))
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(encode_hex(&hasher.finalize()))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct IdempotencyIndex {
    entries: BTreeMap<String, String>,
}

/// Atomic file-backed persistence for publish jobs and the idempotency index.
///
/// Layout:
/// - `<data_dir>/jobs/<job_id>.json` (`0600` on Unix)
/// - `<data_dir>/jobs/idempotency.json` (`0600` on Unix)
/// - `<data_dir>/jobs/` (`0700` on Unix)
#[derive(Debug, Clone)]
pub struct JobStore {
    jobs_dir: PathBuf,
    io_lock: Arc<StdMutex<()>>,
}

impl JobStore {
    /// Open (and create with `0700` permissions if needed) a job store under `data_dir`.
    pub fn open(data_dir: impl Into<PathBuf>) -> BrowserResult<Self> {
        let jobs_dir = data_dir.into().join(JOBS_DIR_NAME);
        create_private_dir(&jobs_dir)?;
        let store = Self {
            jobs_dir,
            io_lock: Arc::new(StdMutex::new(())),
        };
        store.ensure_index_initialized()?;
        Ok(store)
    }

    pub fn jobs_dir(&self) -> &Path {
        &self.jobs_dir
    }

    pub fn job_path(&self, job_id: &str) -> BrowserResult<PathBuf> {
        validate_job_id(job_id)?;
        Ok(self.jobs_dir.join(format!("{job_id}.json")))
    }

    fn index_path(&self) -> PathBuf {
        self.jobs_dir.join(IDEMPOTENCY_INDEX_FILE)
    }

    /// Atomically check the idempotency index and either:
    /// - Return `(existing_record, true)` if an active or `published` job already exists
    ///   for `idempotency_key`; or
    /// - Persist `new_record`, update `idempotency.json`, and return `(new_record, false)`.
    pub fn create_or_deduplicate(
        &self,
        mut new_record: PublishJobRecord,
    ) -> BrowserResult<(PublishJobRecord, bool)> {
        let _guard = self.lock()?;
        let mut index = self.read_index_locked()?;

        if let Some(existing_id) = index.entries.get(&new_record.idempotency_key) {
            if let Ok(mut existing) = self.load_locked(existing_id) {
                if existing.state.is_active() || existing.state == PublishJobState::Published {
                    existing.deduplicated = true;
                    return Ok((existing, true));
                }
            }
        }

        new_record.sanitize_for_persistence();
        self.save_locked(&new_record)?;
        index.entries.insert(
            new_record.idempotency_key.clone(),
            new_record.job_id.clone(),
        );
        self.write_index_locked(&index)?;

        debug!(
            job_id = %new_record.job_id,
            idempotency_key = %new_record.idempotency_key,
            "persisted new pending publish job"
        );
        Ok((new_record, false))
    }

    /// Load a job record by `job_id`.
    pub fn load(&self, job_id: &str) -> BrowserResult<PublishJobRecord> {
        let _guard = self.lock()?;
        self.load_locked(job_id)
    }

    /// Persist a full job record atomically.
    pub fn save(&self, record: &PublishJobRecord) -> BrowserResult<()> {
        let _guard = self.lock()?;
        let mut sanitized = record.clone();
        sanitized.sanitize_for_persistence();
        self.save_locked(&sanitized)
    }

    /// Atomically load, mutate, and persist a job record under the store lock.
    pub fn update<F>(&self, job_id: &str, f: F) -> BrowserResult<PublishJobRecord>
    where
        F: FnOnce(&mut PublishJobRecord) -> BrowserResult<()>,
    {
        let _guard = self.lock()?;
        let mut record = self.load_locked(job_id)?;
        f(&mut record)?;
        record.sanitize_for_persistence();
        self.save_locked(&record)?;
        Ok(record)
    }

    /// Lookup an existing job by `idempotency_key`.
    pub fn lookup_by_idempotency_key(
        &self,
        idempotency_key: &str,
    ) -> BrowserResult<Option<PublishJobRecord>> {
        let _guard = self.lock()?;
        let index = self.read_index_locked()?;
        let Some(job_id) = index.entries.get(idempotency_key) else {
            return Ok(None);
        };
        match self.load_locked(job_id) {
            Ok(rec) => Ok(Some(rec)),
            Err(BrowserError::JobNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// List all persisted jobs sorted by `created_at` descending.
    pub fn list(&self) -> BrowserResult<Vec<PublishJobRecord>> {
        let _guard = self.lock()?;
        let mut jobs = Vec::new();
        for entry in fs::read_dir(&self.jobs_dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == IDEMPOTENCY_INDEX_FILE || !name.ends_with(".json") || name.starts_with('.') {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(rec) = serde_json::from_str::<PublishJobRecord>(&content) {
                    jobs.push(rec);
                }
            }
        }
        jobs.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(jobs)
    }

    fn ensure_index_initialized(&self) -> BrowserResult<()> {
        let _guard = self.lock()?;
        let index_path = self.index_path();
        if index_path.exists() {
            return Ok(());
        }
        // Rebuild index from any existing job JSON files on disk.
        let mut index = IdempotencyIndex::default();
        if let Ok(entries) = fs::read_dir(&self.jobs_dir) {
            let mut records = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name == IDEMPOTENCY_INDEX_FILE
                    || !name.ends_with(".json")
                    || name.starts_with('.')
                {
                    continue;
                }
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(rec) = serde_json::from_str::<PublishJobRecord>(&content) {
                        records.push(rec);
                    }
                }
            }
            // Process older jobs first so newer jobs win for the same key.
            records.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            for rec in records {
                if rec.state.is_active() || rec.state == PublishJobState::Published {
                    index.entries.insert(rec.idempotency_key, rec.job_id);
                }
            }
        }
        self.write_index_locked(&index)
    }

    fn lock(&self) -> BrowserResult<std::sync::MutexGuard<'_, ()>> {
        self.io_lock
            .lock()
            .map_err(|_| BrowserError::JobStoreError("job store mutex poisoned".to_string()))
    }

    fn load_locked(&self, job_id: &str) -> BrowserResult<PublishJobRecord> {
        let path = self.job_path(job_id)?;
        if !path.exists() {
            return Err(BrowserError::JobNotFound(job_id.to_string()));
        }
        let content = fs::read_to_string(&path).map_err(|e| {
            BrowserError::JobStoreError(format!("failed to read job '{}': {e}", path.display()))
        })?;
        serde_json::from_str(&content).map_err(|e| {
            BrowserError::JobStoreError(format!(
                "failed to parse job JSON '{}': {e}",
                path.display()
            ))
        })
    }

    fn save_locked(&self, record: &PublishJobRecord) -> BrowserResult<()> {
        let path = self.job_path(&record.job_id)?;
        let json = serde_json::to_string_pretty(record).map_err(|e| {
            BrowserError::JobStoreError(format!("failed to serialize job '{}': {e}", record.job_id))
        })?;
        atomic_write_private(&path, json.as_bytes())
    }

    fn read_index_locked(&self) -> BrowserResult<IdempotencyIndex> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(IdempotencyIndex::default());
        }
        let content = fs::read_to_string(&path).map_err(|e| {
            BrowserError::JobStoreError(format!(
                "failed to read idempotency index '{}': {e}",
                path.display()
            ))
        })?;
        serde_json::from_str(&content).map_err(|e| {
            BrowserError::JobStoreError(format!(
                "failed to parse idempotency index '{}': {e}",
                path.display()
            ))
        })
    }

    fn write_index_locked(&self, index: &IdempotencyIndex) -> BrowserResult<()> {
        let path = self.index_path();
        let json = serde_json::to_string_pretty(index).map_err(|e| {
            BrowserError::JobStoreError(format!("failed to serialize idempotency index: {e}"))
        })?;
        atomic_write_private(&path, json.as_bytes())
    }
}

fn validate_job_id(job_id: &str) -> BrowserResult<()> {
    if job_id.is_empty()
        || job_id.len() > 80
        || !job_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(BrowserError::InvalidInput(format!(
            "invalid job_id '{job_id}': must be 1..=80 ASCII characters matching [a-zA-Z0-9_-]"
        )));
    }
    Ok(())
}

fn atomic_write_private(target: &Path, bytes: &[u8]) -> BrowserResult<()> {
    let parent = target.parent().ok_or_else(|| {
        BrowserError::JobStoreError(format!("target path '{}' has no parent", target.display()))
    })?;
    create_private_dir(parent)?;

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("job.json");
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4().simple()));

    fs::write(&tmp_path, bytes).map_err(|e| {
        BrowserError::JobStoreError(format!(
            "failed to write temp file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    set_private_file_permissions(&tmp_path)?;

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(BrowserError::JobStoreError(format!(
            "failed to atomically replace '{}': {err}",
            target.display()
        )));
    }
    Ok(())
}

fn create_private_dir(path: &Path) -> BrowserResult<()> {
    fs::create_dir_all(path).map_err(|e| {
        BrowserError::JobStoreError(format!(
            "failed to create jobs directory '{}': {e}",
            path.display()
        ))
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| {
            BrowserError::JobStoreError(format!(
                "failed to set 0700 permissions on '{}': {e}",
                path.display()
            ))
        })?;
    }

    Ok(())
}

fn set_private_file_permissions(path: &Path) -> BrowserResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            BrowserError::JobStoreError(format!(
                "failed to set 0600 permissions on '{}': {e}",
                path.display()
            ))
        })?;
    }

    #[cfg(not(unix))]
    let _ = path;

    Ok(())
}
