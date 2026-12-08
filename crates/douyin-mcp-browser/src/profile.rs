use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use directories::ProjectDirs;
use fs4::FileExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tracing::debug;

use crate::error::{BrowserError, BrowserResult};

/// Maximum allowed length for an [`AccountId`].
pub const MAX_ACCOUNT_ID_LEN: usize = 64;

const LOCK_FILE_NAME: &str = ".douyin-mcp.lock";

/// Validated account identifier used for Chrome profile directory isolation and locking.
///
/// Strictly constrained to `[a-zA-Z0-9_-]{1,64}` to prevent path traversal and
/// invalid filesystem names across platforms.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct AccountId(String);

impl AccountId {
    /// Validate and construct a new [`AccountId`].
    pub fn new(raw: impl Into<String>) -> BrowserResult<Self> {
        let value = raw.into();
        if value.is_empty() || value.len() > MAX_ACCOUNT_ID_LEN {
            return Err(BrowserError::InvalidAccountId(value));
        }
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(BrowserError::InvalidAccountId(value));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AccountId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for AccountId {
    type Error = BrowserError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<&str> for AccountId {
    type Error = BrowserError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for AccountId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        AccountId::new(raw).map_err(serde::de::Error::custom)
    }
}

/// Default local data directory matching `douyin-mcp-local` conventions.
pub fn default_browser_data_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("io", "douyin-mcp", "douyin-mcp-local") {
        proj.data_local_dir().to_path_buf()
    } else {
        std::env::temp_dir().join("douyin-mcp-local")
    }
}

/// Manages isolated per-account Chrome profile directories and per-account serial locks.
#[derive(Debug, Clone)]
pub struct ProfileManager {
    data_dir: PathBuf,
    locks: Arc<StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
}

impl ProfileManager {
    /// Create a [`ProfileManager`] rooted at the given local data directory.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            locks: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// Create a [`ProfileManager`] using the platform default data directory.
    pub fn with_default_data_dir() -> Self {
        Self::new(default_browser_data_dir())
    }

    /// Base data directory configured for this manager.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Directory containing all isolated account profiles (`<data_dir>/profiles`).
    pub fn profiles_root(&self) -> PathBuf {
        self.data_dir.join("profiles")
    }

    /// Isolated Chrome `user-data-dir` path for a specific account (`<data_dir>/profiles/<account_id>`).
    pub fn profile_dir(&self, account_id: &AccountId) -> PathBuf {
        self.profiles_root().join(account_id.as_str())
    }

    /// Create (if needed) and secure the profile directory for `account_id`.
    ///
    /// On Unix systems, enforces `0700` permissions on both the profiles root
    /// and the account's profile directory so browser session data remains
    /// readable only by the current OS user.
    pub fn ensure_profile_dir(&self, account_id: &AccountId) -> BrowserResult<PathBuf> {
        let root = self.profiles_root();
        create_private_dir(&root)?;

        let dir = self.profile_dir(account_id);
        create_private_dir(&dir)?;

        debug!(
            account_id = %account_id,
            profile_dir = %dir.display(),
            "ensured isolated browser profile directory"
        );
        Ok(dir)
    }

    /// Acquire the per-account serial execution lock.
    ///
    /// Guarantees that concurrent publish or auth tasks targeting the same
    /// `account_id` execute serially—both within this process (via a per-account
    /// async mutex) and across OS processes (via an advisory exclusive file lock
    /// inside the profile directory)—while allowing different accounts to run
    /// concurrently.
    pub async fn acquire_lock(&self, account_id: &AccountId) -> BrowserResult<AccountLockGuard> {
        let profile_dir = self.ensure_profile_dir(account_id)?;
        let account_mutex = self.account_mutex(account_id)?;

        // 1. Serialize in-process tasks for this account without blocking other accounts.
        let in_process_guard = account_mutex.lock_owned().await;

        // 2. Acquire OS advisory exclusive file lock on a blocking thread.
        let lock_path = profile_dir.join(LOCK_FILE_NAME);
        let file = tokio::task::spawn_blocking(move || -> BrowserResult<File> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .map_err(|e| {
                    BrowserError::LockError(format!(
                        "failed to open lock file '{}': {e}",
                        lock_path.display()
                    ))
                })?;

            set_private_file_permissions(&lock_path)?;

            FileExt::lock(&file).map_err(|e| {
                BrowserError::LockError(format!(
                    "failed to acquire advisory lock '{}': {e}",
                    lock_path.display()
                ))
            })?;

            Ok(file)
        })
        .await
        .map_err(|e| BrowserError::LockError(format!("lock task panicked: {e}")))??;

        debug!(account_id = %account_id, "acquired per-account serial execution lock");

        Ok(AccountLockGuard {
            account_id: account_id.clone(),
            profile_dir,
            file_lock: Some(file),
            _in_process_guard: in_process_guard,
        })
    }

    /// Non-blocking check for whether any task in this process or another OS
    /// process currently holds the serial execution lock for `account_id`.
    ///
    /// Used during crash recovery to distinguish stale in-flight jobs left on
    /// disk by a dead process from actively running jobs in another process.
    pub fn is_account_locked(&self, account_id: &AccountId) -> bool {
        if let Ok(account_mutex) = self.account_mutex(account_id) {
            let Ok(_in_process_guard) = account_mutex.try_lock() else {
                return true;
            };

            let lock_path = self.profile_dir(account_id).join(LOCK_FILE_NAME);
            if !lock_path.exists() {
                return false;
            }
            if let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) {
                match FileExt::try_lock(&file) {
                    Ok(()) => {
                        let _ = FileExt::unlock(&file);
                        false
                    }
                    Err(_) => true,
                }
            } else {
                false
            }
        } else {
            false
        }
    }

    fn account_mutex(&self, account_id: &AccountId) -> BrowserResult<Arc<AsyncMutex<()>>> {
        let mut guard = self.locks.lock().map_err(|_| {
            BrowserError::LockError("internal account lock registry poisoned".to_string())
        })?;
        let entry = guard
            .entry(account_id.as_str().to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())));
        Ok(Arc::clone(entry))
    }
}

/// RAII guard holding both the OS advisory file lock and the in-process async mutex
/// for a single [`AccountId`].
///
/// Field declaration order is significant: `file_lock` is released before
/// `_in_process_guard` so the next queued waiter never observes a stale file lock.
#[derive(Debug)]
pub struct AccountLockGuard {
    account_id: AccountId,
    profile_dir: PathBuf,
    file_lock: Option<File>,
    _in_process_guard: OwnedMutexGuard<()>,
}

impl AccountLockGuard {
    pub fn account_id(&self) -> &AccountId {
        &self.account_id
    }

    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }
}

impl Drop for AccountLockGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file_lock.take() {
            let _ = FileExt::unlock(&file);
        }
        debug!(account_id = %self.account_id, "released per-account serial execution lock");
    }
}

fn create_private_dir(path: &Path) -> BrowserResult<()> {
    fs::create_dir_all(path).map_err(|e| {
        BrowserError::ProfileError(format!(
            "failed to create profile directory '{}': {e}",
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

fn set_private_file_permissions(path: &Path) -> BrowserResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            BrowserError::LockError(format!(
                "failed to set 0600 permissions on lock file '{}': {e}",
                path.display()
            ))
        })?;
    }

    #[cfg(not(unix))]
    let _ = path;

    Ok(())
}
