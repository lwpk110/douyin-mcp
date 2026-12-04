use douyin_mcp_common::{
    TranscriptResult, TranscriptStatus, VideoItem, VideoListResult, VideoStats,
};
use serde_json::Value;

use crate::cli::{extract_log_id, CliError, CliRunner};
use crate::services::breakdown::split_transcript_and_frames;
use crate::services::time::TimeInput;

const ERR_ITEM_NOT_AVAILABLE: i64 = 28001007;

/// Fetch creator videos using millisecond timestamps (`video list`).
pub async fn fetch_video_list(
    runner: &CliRunner,
    min_time: Option<&TimeInput>,
    max_time: Option<&TimeInput>,
    cursor: Option<&str>,
    count: Option<u32>,
) -> Result<VideoListResult, CliError> {
    let mut args = vec!["video".to_string(), "list".to_string()];
    if let Some(min_t) = min_time {
        let ms = min_t.to_millis().map_err(CliError::ExecutionFailed)?;
        args.push("--min-time".to_string());
        args.push(ms.to_string());
    }
    if let Some(max_t) = max_time {
        let ms = max_t.to_millis().map_err(CliError::ExecutionFailed)?;
        args.push("--max-time".to_string());
        args.push(ms.to_string());
    }
    if let Some(c) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--cursor".to_string());
        args.push(c.to_string());
    }
    if let Some(n) = count {
        args.push("--count".to_string());
        args.push(n.clamp(1, 50).to_string());
    }

    let out = runner.run_json(args).await?;
    let json = out.json.unwrap_or(Value::Null);
    ensure_cli_business_ok(&json, out.log_id.as_deref())?;
    Ok(parse_video_list(&json, out.log_id))
}

/// Fetch transcript / `high_quality_text` for a video (`video text`),
/// gracefully handling `err_no=28001007` (`item_id not available`).
pub async fn fetch_video_text(
    runner: &CliRunner,
    item_id: &str,
) -> Result<TranscriptResult, CliError> {
    let trimmed_id = item_id.trim();
    if trimmed_id.is_empty() {
        return Err(CliError::ExecutionFailed(
            "item_id must not be empty".to_string(),
        ));
    }

    let out = runner
        .run_json(["video", "text", "--item-id", trimmed_id])
        .await?;
    let json = out.json.unwrap_or(Value::Null);
    let err_no = json.get("err_no").and_then(|v| v.as_i64());
    let err_msg = json
        .get("err_msg")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let log_id = out.log_id.or_else(|| extract_log_id(&json));

    if err_no == Some(ERR_ITEM_NOT_AVAILABLE) {
        return Ok(TranscriptResult {
            item_id: trimmed_id.to_string(),
            transcript_status: TranscriptStatus::Missing,
            raw_high_quality_text: String::new(),
            spoken_text: String::new(),
            frame_urls: Vec::new(),
            effective_char_count: 0,
            err_no,
            err_msg: err_msg.or_else(|| Some("item_id not available".to_string())),
            log_id,
        });
    }

    ensure_cli_business_ok(&json, log_id.as_deref())?;

    let raw_text = json
        .pointer("/data/high_quality_text")
        .or_else(|| json.get("high_quality_text"))
        .or_else(|| json.pointer("/data/text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (spoken_text, frame_urls, effective_char_count) = split_transcript_and_frames(&raw_text);
    let transcript_status = if effective_char_count == 0 && frame_urls.is_empty() {
        TranscriptStatus::Empty
    } else {
        TranscriptStatus::Available
    };

    Ok(TranscriptResult {
        item_id: trimmed_id.to_string(),
        transcript_status,
        raw_high_quality_text: raw_text,
        spoken_text,
        frame_urls,
        effective_char_count,
        err_no,
        err_msg,
        log_id,
    })
}

/// Fetch user's public favorites using microsecond timestamps (`user favorites`)
/// and report filtered item counts (`FilterReason` / `filter_reason`).
pub async fn fetch_user_favorites(
    runner: &CliRunner,
    min_time: Option<&TimeInput>,
    max_time: Option<&TimeInput>,
    cursor: Option<&str>,
    count: Option<u32>,
) -> Result<VideoListResult, CliError> {
    let mut args = vec!["user".to_string(), "favorites".to_string()];
    if let Some(min_t) = min_time {
        let us = min_t.to_micros().map_err(CliError::ExecutionFailed)?;
        args.push("--min-time".to_string());
        args.push(us.to_string());
    }
    if let Some(max_t) = max_time {
        let us = max_t.to_micros().map_err(CliError::ExecutionFailed)?;
        args.push("--max-time".to_string());
        args.push(us.to_string());
    }
    if let Some(c) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--cursor".to_string());
        args.push(c.to_string());
    }
    if let Some(n) = count {
        args.push("--count".to_string());
        args.push(n.clamp(1, 50).to_string());
    }

    let out = runner.run_json(args).await?;
    let json = out.json.unwrap_or(Value::Null);
    ensure_cli_business_ok(&json, out.log_id.as_deref())?;
    Ok(parse_video_list(&json, out.log_id))
}

fn ensure_cli_business_ok(json: &Value, log_id: Option<&str>) -> Result<(), CliError> {
    let err_no = json.get("err_no").and_then(|v| v.as_i64()).unwrap_or(0);
    if err_no != 0 {
        let err_msg = json
            .get("err_msg")
            .and_then(|v| v.as_str())
            .unwrap_or("CLI error");
        return Err(CliError::NonZeroExit {
            exit_code: 1,
            message: format!("err_no={err_no}: {err_msg}"),
            log_id: log_id.map(ToString::to_string),
        });
    }
    Ok(())
}

fn parse_video_list(json: &Value, fallback_log_id: Option<String>) -> VideoListResult {
    let data = json.get("data").unwrap_or(json);
    let raw_items = data
        .get("list")
        .or_else(|| data.get("items"))
        .or_else(|| data.get("videos"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut items = Vec::with_capacity(raw_items.len());
    let mut filtered_count = 0usize;

    for raw in raw_items {
        let filter_reason = raw
            .get("FilterReason")
            .or_else(|| raw.get("filter_reason"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if filter_reason.is_some() {
            filtered_count += 1;
        }

        let aweme_id = raw
            .get("aweme_id")
            .or_else(|| raw.get("item_id"))
            .and_then(value_to_string)
            .unwrap_or_default();
        let desc = raw
            .get("desc")
            .or_else(|| raw.get("title"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let create_time = raw.get("create_time").and_then(|v| v.as_i64()).unwrap_or(0);
        let share_url = raw
            .get("share_url")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);

        let stats_obj = raw
            .get("stats")
            .or_else(|| raw.get("statistics"))
            .unwrap_or(&Value::Null);
        let stats = VideoStats {
            play_count: stats_obj
                .get("play_count")
                .or_else(|| stats_obj.get("view_count"))
                .and_then(|v| v.as_u64()),
            digg_count: stats_obj
                .get("digg_count")
                .or_else(|| stats_obj.get("like_count"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            comment_count: stats_obj
                .get("comment_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            share_count: stats_obj
                .get("share_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            collect_count: stats_obj
                .get("collect_count")
                .or_else(|| stats_obj.get("favorite_count"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        };

        items.push(VideoItem {
            aweme_id,
            desc,
            create_time,
            share_url,
            filter_reason,
            stats,
        });
    }

    let cursor = data.get("cursor").and_then(value_to_string);
    let has_more = data
        .get("has_more")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let explicit_filtered = data
        .get("filtered_count")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);

    VideoListResult {
        items,
        cursor,
        has_more,
        filtered_count: explicit_filtered.unwrap_or(filtered_count),
        log_id: fallback_log_id.or_else(|| extract_log_id(json)),
    }
}

fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}
