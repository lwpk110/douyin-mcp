use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use content_mcp_core::{CoreError, CoreResult, PluginRegistry};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::manifest::DeclarativePluginManifest;
use crate::plugin::DeclarativePlugin;

/// Summary returned after a declarative directory reload.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ReloadReport {
    pub loaded: Vec<String>,
    pub reloaded: Vec<String>,
    pub removed: Vec<String>,
    pub errors: Vec<String>,
}

/// Loads `.yaml`, `.yml`, and `.json` declarative plugins from a directory into a [`PluginRegistry`].
pub struct DeclarativePluginLoader;

impl DeclarativePluginLoader {
    /// Load a single declarative plugin manifest file.
    pub fn load_file(path: &Path) -> CoreResult<DeclarativePluginManifest> {
        let content = fs::read_to_string(path).map_err(|e| {
            CoreError::InvalidArgument(format!("failed to read '{}': {e}", path.display()))
        })?;
        let ext = path.extension().and_then(|e| e.to_str());
        DeclarativePluginManifest::from_str_auto(&content, ext)
    }

    /// Scan `dir` for declarative plugin files and register them into `registry`.
    pub fn load_dir(dir: &Path, registry: &PluginRegistry) -> CoreResult<Vec<String>> {
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut loaded = Vec::new();
        for path in scan_manifest_files(dir)? {
            let manifest = Self::load_file(&path)?;
            let id = manifest.id.clone();
            registry.register_plugin(Arc::new(DeclarativePlugin::new(manifest)))?;
            loaded.push(id);
        }
        Ok(loaded)
    }
}

/// Tracks declarative plugin files by content SHA-256 and supports both manual
/// `reload_now()` and background polling hot-reload without restarting the server.
#[derive(Clone)]
pub struct PluginHotReloader {
    dir: PathBuf,
    registry: PluginRegistry,
    state: Arc<RwLock<HotReloadState>>,
}

#[derive(Default)]
struct HotReloadState {
    /// file_path -> (plugin_id, sha256_hex)
    files: BTreeMap<PathBuf, (String, String)>,
}

impl PluginHotReloader {
    pub fn new(dir: PathBuf, registry: PluginRegistry) -> Self {
        Self {
            dir,
            registry,
            state: Arc::new(RwLock::new(HotReloadState::default())),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Scan the directory once and apply additions, updates, and removals to `PluginRegistry`.
    pub fn reload_now(&self) -> CoreResult<ReloadReport> {
        let mut report = ReloadReport::default();
        if !self.dir.exists() {
            return Ok(report);
        }

        let files = scan_manifest_files(&self.dir)?;
        let seen: BTreeSet<PathBuf> = files.iter().cloned().collect();

        let mut next_map = BTreeMap::new();
        let prev_map = self
            .state
            .read()
            .map(|g| g.files.clone())
            .unwrap_or_default();

        for path in files {
            let content = match fs::read_to_string(&path) {
                Ok(c) => c,
                Err(e) => {
                    report
                        .errors
                        .push(format!("read '{}': {e}", path.display()));
                    continue;
                }
            };
            let digest = sha256_hex(content.as_bytes());
            if let Some((prev_id, prev_digest)) = prev_map.get(&path) {
                if *prev_digest == digest {
                    next_map.insert(path, (prev_id.clone(), digest));
                    continue;
                }
            }
            let ext = path.extension().and_then(|e| e.to_str());
            match DeclarativePluginManifest::from_str_auto(&content, ext) {
                Ok(manifest) => {
                    let id = manifest.id.clone();
                    let was_present = prev_map.contains_key(&path);
                    if let Err(e) = self
                        .registry
                        .register_plugin(Arc::new(DeclarativePlugin::new(manifest)))
                    {
                        report
                            .errors
                            .push(format!("register '{id}' from '{}': {e}", path.display()));
                        continue;
                    }
                    if was_present {
                        report.reloaded.push(id.clone());
                    } else {
                        report.loaded.push(id.clone());
                    }
                    next_map.insert(path, (id, digest));
                }
                Err(e) => {
                    report
                        .errors
                        .push(format!("parse '{}': {e}", path.display()));
                    if let Some(prev) = prev_map.get(&path) {
                        next_map.insert(path, prev.clone());
                    }
                }
            }
        }

        for (old_path, (old_id, _)) in &prev_map {
            if !seen.contains(old_path) {
                let _ = self.registry.unregister_plugin(old_id);
                report.removed.push(old_id.clone());
            }
        }

        if let Ok(mut guard) = self.state.write() {
            guard.files = next_map;
        }
        Ok(report)
    }

    /// Run periodic directory watching until `cancel` is triggered.
    pub async fn watch_until_cancelled(&self, interval: Duration, cancel: CancellationToken) {
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    if let Ok(report) = self.reload_now() {
                        if !report.loaded.is_empty()
                            || !report.reloaded.is_empty()
                            || !report.removed.is_empty()
                        {
                            tracing::info!(
                                loaded = ?report.loaded,
                                reloaded = ?report.reloaded,
                                removed = ?report.removed,
                                "declarative plugins hot-reloaded"
                            );
                        }
                        if !report.errors.is_empty() {
                            tracing::warn!(errors = ?report.errors, "declarative plugin reload warnings");
                        }
                    }
                }
            }
        }
    }
}

fn scan_manifest_files(dir: &Path) -> CoreResult<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| {
        CoreError::Internal(format!(
            "failed to read plugin dir '{}': {e}",
            dir.display()
        ))
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if matches!(ext.as_deref(), Some("yaml" | "yml" | "json")) {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}
