use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::Utc;
use douyin_mcp_common::{
    SnapshotDiff, SnapshotMeta, SnapshotRecord, VideoDelta, VideoItem, VideoStats,
};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::cli::CliRunner;
use crate::services::video::fetch_video_list;

fn snapshots_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("snapshots")
}

fn index_path(data_dir: &Path) -> PathBuf {
    snapshots_dir(data_dir).join("index.jsonl")
}

/// Capture sanitized video engagement metrics and persist them locally as JSON + JSONL.
/// Never stores auth tokens, cookies, or secrets.
pub async fn capture_snapshot(
    runner: &CliRunner,
    data_dir: &Path,
    cursor: Option<&str>,
    count: Option<u32>,
) -> Result<SnapshotRecord, String> {
    let list = fetch_video_list(runner, None, None, cursor, count)
        .await
        .map_err(|e| e.to_string())?;

    let captured_at = Utc::now();
    let short_id = Uuid::new_v4().simple().to_string();
    let snapshot_id = format!(
        "snap_{}_{}",
        captured_at.format("%Y%m%dT%H%M%S"),
        &short_id[..8]
    );

    let record = SnapshotRecord {
        snapshot_id: snapshot_id.clone(),
        captured_at,
        profile: runner.profile().map(ToString::to_string),
        video_count: list.items.len(),
        videos: list.items,
    };

    let dir = snapshots_dir(data_dir);
    fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("failed to create snapshots dir '{}': {e}", dir.display()))?;

    let snap_file = dir.join(format!("{snapshot_id}.json"));
    let json_bytes =
        serde_json::to_vec_pretty(&record).map_err(|e| format!("serialize snapshot: {e}"))?;
    fs::write(&snap_file, json_bytes)
        .await
        .map_err(|e| format!("write snapshot '{}': {e}", snap_file.display()))?;

    let meta = build_meta(&record);
    let latest_bytes =
        serde_json::to_vec_pretty(&meta).map_err(|e| format!("serialize latest meta: {e}"))?;
    fs::write(dir.join("latest.json"), latest_bytes)
        .await
        .map_err(|e| format!("write latest.json: {e}"))?;

    let index_line =
        serde_json::to_string(&meta).map_err(|e| format!("serialize index line: {e}"))?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(index_path(data_dir))
        .await
        .map_err(|e| format!("open snapshot index.jsonl: {e}"))?;
    file.write_all(format!("{index_line}\n").as_bytes())
        .await
        .map_err(|e| format!("append snapshot index.jsonl: {e}"))?;

    Ok(record)
}

/// Compare two captured snapshots and return per-video engagement deltas + new/surging flags.
/// Defaults to comparing the previous snapshot against the latest snapshot.
pub async fn diff_snapshots(
    data_dir: &Path,
    baseline_id: Option<&str>,
    current_id: Option<&str>,
) -> Result<SnapshotDiff, String> {
    let entries = load_index(data_dir).await?;
    if entries.len() < 2 && (baseline_id.is_none() || current_id.is_none()) {
        return Err("at least 2 captured snapshots are required to compute a diff".to_string());
    }

    let cur_id = match current_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => entries
            .last()
            .map(|m| m.snapshot_id.clone())
            .ok_or_else(|| "no snapshots found".to_string())?,
    };

    let base_id = match baseline_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => {
            if let Some(pos) = entries.iter().position(|m| m.snapshot_id == cur_id) {
                if pos == 0 {
                    return Err(
                        "no earlier baseline snapshot exists before current snapshot".to_string(),
                    );
                }
                entries[pos - 1].snapshot_id.clone()
            } else {
                entries[entries.len() - 2].snapshot_id.clone()
            }
        }
    };

    let baseline = load_snapshot(data_dir, &base_id).await?;
    let current = load_snapshot(data_dir, &cur_id).await?;

    Ok(compute_snapshot_diff(&baseline, &current))
}

pub fn compute_snapshot_diff(baseline: &SnapshotRecord, current: &SnapshotRecord) -> SnapshotDiff {
    let base_map: HashMap<&str, &VideoItem> = baseline
        .videos
        .iter()
        .map(|v| (v.aweme_id.as_str(), v))
        .collect();

    let mut deltas = Vec::with_capacity(current.videos.len());
    let mut new_video_count = 0usize;
    let mut surging_video_count = 0usize;
    let mut total_digg_delta = 0i64;
    let mut total_comment_delta = 0i64;
    let mut total_share_delta = 0i64;
    let mut total_collect_delta = 0i64;

    for cur in &current.videos {
        let (is_new, prev_stats) = match base_map.get(cur.aweme_id.as_str()) {
            Some(prev) => (false, prev.stats.clone()),
            None => (true, VideoStats::default()),
        };

        let digg_delta = cur.stats.digg_count as i64 - prev_stats.digg_count as i64;
        let comment_delta = cur.stats.comment_count as i64 - prev_stats.comment_count as i64;
        let share_delta = cur.stats.share_count as i64 - prev_stats.share_count as i64;
        let collect_delta = cur.stats.collect_count as i64 - prev_stats.collect_count as i64;

        let is_surging = !is_new
            && (digg_delta >= 50
                || comment_delta >= 10
                || share_delta >= 10
                || collect_delta >= 10
                || (prev_stats.digg_count > 0
                    && (digg_delta as f64) / (prev_stats.digg_count as f64) >= 0.25));

        if is_new {
            new_video_count += 1;
        }
        if is_surging {
            surging_video_count += 1;
        }

        total_digg_delta += digg_delta;
        total_comment_delta += comment_delta;
        total_share_delta += share_delta;
        total_collect_delta += collect_delta;

        deltas.push(VideoDelta {
            aweme_id: cur.aweme_id.clone(),
            desc: cur.desc.clone(),
            is_new,
            is_surging,
            digg_delta,
            comment_delta,
            share_delta,
            collect_delta,
            current_stats: cur.stats.clone(),
        });
    }

    SnapshotDiff {
        baseline_snapshot_id: baseline.snapshot_id.clone(),
        current_snapshot_id: current.snapshot_id.clone(),
        baseline_captured_at: baseline.captured_at,
        current_captured_at: current.captured_at,
        new_video_count,
        surging_video_count,
        total_digg_delta,
        total_comment_delta,
        total_share_delta,
        total_collect_delta,
        deltas,
    }
}

pub async fn latest_snapshot_meta(data_dir: &Path) -> Result<Option<SnapshotMeta>, String> {
    let latest_file = snapshots_dir(data_dir).join("latest.json");
    match fs::read(&latest_file).await {
        Ok(bytes) => {
            let meta: SnapshotMeta =
                serde_json::from_slice(&bytes).map_err(|e| format!("parse latest.json: {e}"))?;
            Ok(Some(meta))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("read latest.json: {err}")),
    }
}

async fn load_index(data_dir: &Path) -> Result<Vec<SnapshotMeta>, String> {
    let path = index_path(data_dir);
    let content = match fs::read_to_string(&path).await {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("read snapshot index '{}': {err}", path.display())),
    };
    let mut entries = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let meta: SnapshotMeta =
            serde_json::from_str(trimmed).map_err(|e| format!("parse snapshot index line: {e}"))?;
        entries.push(meta);
    }
    Ok(entries)
}

async fn load_snapshot(data_dir: &Path, snapshot_id: &str) -> Result<SnapshotRecord, String> {
    validate_snapshot_id(snapshot_id)?;
    let path = snapshots_dir(data_dir).join(format!("{snapshot_id}.json"));
    let bytes = fs::read(&path)
        .await
        .map_err(|e| format!("failed to read snapshot '{snapshot_id}': {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("parse snapshot '{snapshot_id}': {e}"))
}

fn validate_snapshot_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!("invalid snapshot_id '{id}'"));
    }
    Ok(())
}

fn build_meta(record: &SnapshotRecord) -> SnapshotMeta {
    let mut total_digg = 0u64;
    let mut total_comment = 0u64;
    let mut total_share = 0u64;
    let mut total_collect = 0u64;
    for v in &record.videos {
        total_digg += v.stats.digg_count;
        total_comment += v.stats.comment_count;
        total_share += v.stats.share_count;
        total_collect += v.stats.collect_count;
    }
    SnapshotMeta {
        snapshot_id: record.snapshot_id.clone(),
        captured_at: record.captured_at,
        profile: record.profile.clone(),
        video_count: record.video_count,
        total_digg,
        total_comment,
        total_share,
        total_collect,
    }
}
