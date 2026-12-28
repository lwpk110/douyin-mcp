use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, CoreResult};
use crate::security::ensure_private_dir;

/// Unified media reference supporting both zero-copy local paths and streaming URL downloads.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaRef {
    /// Local path on the same machine as the execution node (zero-copy).
    LocalPath {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_type: Option<String>,
    },
    /// Remote URL (OSS/S3/presigned internal HTTP(S) URL), streamed into node SHA-256 cache.
    Url {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_sha256: Option<String>,
    },
}

/// Resolved on-disk media asset ready for upload by a plugin.
#[derive(Debug, Clone)]
pub struct ResolvedMedia {
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub is_cached_copy: bool,
}

/// Summary stats for a [`MediaCache`] directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaCacheStats {
    pub file_count: usize,
    pub total_bytes: u64,
}

/// Node-side SHA-256 deduplicating cache for [`MediaRef`] assets.
#[derive(Debug, Clone)]
pub struct MediaCache {
    cache_dir: PathBuf,
    client: reqwest::Client,
}

impl MediaCache {
    pub fn new(cache_dir: impl Into<PathBuf>) -> CoreResult<Self> {
        let dir = cache_dir.into();
        ensure_private_dir(&dir)?;
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| CoreError::Media(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            cache_dir: dir,
            client,
        })
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Resolve a [`MediaRef`] to a local file path, zero-copy for `LocalPath` and
    /// SHA-256 deduplicated streaming download for `Url`.
    pub async fn resolve(&self, media_ref: &MediaRef) -> CoreResult<ResolvedMedia> {
        match media_ref {
            MediaRef::LocalPath { path, .. } => self.resolve_local(path).await,
            MediaRef::Url {
                url,
                headers,
                expected_sha256,
                ..
            } => {
                self.resolve_url(url, headers, expected_sha256.as_deref())
                    .await
            }
        }
    }

    async fn resolve_local(&self, path: &Path) -> CoreResult<ResolvedMedia> {
        let p = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let meta = fs::metadata(&p).map_err(|e| {
                CoreError::Media(format!("local media not accessible '{}': {e}", p.display()))
            })?;
            if !meta.is_file() {
                return Err(CoreError::Media(format!(
                    "local media is not a file: '{}'",
                    p.display()
                )));
            }
            let sha256 = compute_file_sha256(&p)?;
            Ok(ResolvedMedia {
                path: p,
                sha256,
                size_bytes: meta.len(),
                is_cached_copy: false,
            })
        })
        .await
        .map_err(|e| CoreError::Internal(format!("media hash task panicked: {e}")))?
    }

    async fn resolve_url(
        &self,
        raw_url: &str,
        headers: &BTreeMap<String, String>,
        expected_sha256: Option<&str>,
    ) -> CoreResult<ResolvedMedia> {
        let parsed = url::Url::parse(raw_url)
            .map_err(|e| CoreError::InvalidArgument(format!("invalid media url: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(CoreError::InvalidArgument(format!(
                "unsupported media url scheme '{}'",
                parsed.scheme()
            )));
        }

        // Fast-path cache hit when caller provides expected_sha256.
        if let Some(expected) = expected_sha256 {
            let norm = expected.trim().to_ascii_lowercase();
            let candidate = self.object_path(&norm);
            if candidate.exists() {
                let meta = fs::metadata(&candidate)
                    .map_err(|e| CoreError::Media(format!("cache stat failed: {e}")))?;
                return Ok(ResolvedMedia {
                    path: candidate,
                    sha256: norm,
                    size_bytes: meta.len(),
                    is_cached_copy: true,
                });
            }
        }

        let mut req = self.client.get(parsed);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CoreError::Media(format!("failed to download media url: {e}")))?;
        if !resp.status().is_success() {
            return Err(CoreError::Media(format!(
                "media download failed with HTTP {}",
                resp.status()
            )));
        }

        ensure_private_dir(&self.cache_dir)?;
        let tmp_path = self
            .cache_dir
            .join(format!(".tmp-{}", uuid::Uuid::new_v4()));
        let mut tmp_file = File::create(&tmp_path)
            .map_err(|e| CoreError::Media(format!("failed to create temp cache file: {e}")))?;
        let mut hasher = Sha256::new();
        let mut size_bytes = 0u64;

        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let data =
                chunk.map_err(|e| CoreError::Media(format!("error reading media stream: {e}")))?;
            hasher.update(&data);
            size_bytes += data.len() as u64;
            if let Err(e) = tmp_file.write_all(&data) {
                let _ = fs::remove_file(&tmp_path);
                return Err(CoreError::Media(format!("failed to write cache file: {e}")));
            }
        }
        tmp_file
            .flush()
            .map_err(|e| CoreError::Media(format!("failed to flush cache file: {e}")))?;
        drop(tmp_file);

        let sha256 = hex::encode(hasher.finalize());
        if let Some(expected) = expected_sha256 {
            let norm = expected.trim().to_ascii_lowercase();
            if sha256 != norm {
                let _ = fs::remove_file(&tmp_path);
                return Err(CoreError::Media(format!(
                    "media sha256 mismatch: expected {norm}, got {sha256}"
                )));
            }
        }

        let final_path = self.object_path(&sha256);
        if final_path.exists() {
            // Content already cached; deduplicate by discarding temp download.
            let _ = fs::remove_file(&tmp_path);
        } else {
            fs::rename(&tmp_path, &final_path).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                CoreError::Media(format!("failed to commit cache object: {e}"))
            })?;
        }

        Ok(ResolvedMedia {
            path: final_path,
            sha256,
            size_bytes,
            is_cached_copy: true,
        })
    }

    pub fn object_path(&self, sha256: &str) -> PathBuf {
        self.cache_dir.join(format!("{sha256}.bin"))
    }

    /// Remove cached objects older than `max_age`. Returns count of removed files.
    pub fn cleanup_older_than(&self, max_age: Duration) -> CoreResult<usize> {
        let now = SystemTime::now();
        let mut removed = 0usize;
        for entry in fs::read_dir(&self.cache_dir)
            .map_err(|e| CoreError::Media(format!("failed to read cache dir: {e}")))?
        {
            let entry =
                entry.map_err(|e| CoreError::Media(format!("failed to read cache entry: {e}")))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            if let Ok(age) = now.duration_since(modified) {
                if age >= max_age && fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// Evict oldest cached objects until total cache size is within `max_bytes`.
    pub fn evict_over_budget(&self, max_bytes: u64) -> CoreResult<usize> {
        let mut items: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total = 0u64;
        for entry in fs::read_dir(&self.cache_dir)
            .map_err(|e| CoreError::Media(format!("failed to read cache dir: {e}")))?
        {
            let entry =
                entry.map_err(|e| CoreError::Media(format!("failed to read cache entry: {e}")))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total += meta.len();
            items.push((path, meta.len(), modified));
        }

        if total <= max_bytes {
            return Ok(0);
        }

        items.sort_by_key(|(_, _, modified)| *modified);
        let mut removed = 0usize;
        for (path, len, _) in items {
            if total <= max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Compute current cache file count and total byte size.
    pub fn stats(&self) -> CoreResult<MediaCacheStats> {
        let mut stats = MediaCacheStats::default();
        for entry in fs::read_dir(&self.cache_dir)
            .map_err(|e| CoreError::Media(format!("failed to read cache dir: {e}")))?
        {
            let entry =
                entry.map_err(|e| CoreError::Media(format!("failed to read cache entry: {e}")))?;
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    stats.file_count += 1;
                    stats.total_bytes += meta.len();
                }
            }
        }
        Ok(stats)
    }
}

pub fn compute_file_sha256(path: &Path) -> CoreResult<String> {
    let mut file = File::open(path)
        .map_err(|e| CoreError::Media(format!("failed to open '{}': {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| CoreError::Media(format!("failed to read '{}': {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
