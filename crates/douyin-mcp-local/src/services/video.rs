use std::collections::BTreeMap;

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
    let args = build_list_args("video", "list", min_time, max_time, cursor, count, false)?;
    let out = runner.run_json(args).await?;
    let json = out.json.unwrap_or(Value::Null);
    let log_id = extract_envelope_log_id(&json).or(out.log_id);
    ensure_cli_business_ok(&json, log_id.as_deref())?;
    Ok(parse_video_list(&json, log_id))
}

/// Fetch transcript / `high_quality_text` for a video (`video text --video-id`),
/// mapping `err_no=28001007` to `TranscriptStatus::Restricted` (self-only error)
/// or `TranscriptStatus::Missing`.
pub async fn fetch_video_text(
    runner: &CliRunner,
    item_id: &str,
) -> Result<TranscriptResult, CliError> {
    let trimmed_id = validate_item_id(item_id)?;

    let out = runner
        .run_json(["video", "text", "--video-id", trimmed_id])
        .await?;
    let json = out.json.unwrap_or(Value::Null);
    parse_video_text(trimmed_id, &json, out.log_id)
}

/// Fetch user's public favorites using microsecond timestamps (`user favorites`)
/// and report filtered item reasons/counts (`FilterReason` / `filter_reason`).
pub async fn fetch_user_favorites(
    runner: &CliRunner,
    min_time: Option<&TimeInput>,
    max_time: Option<&TimeInput>,
    cursor: Option<&str>,
    count: Option<u32>,
) -> Result<VideoListResult, CliError> {
    let args = build_list_args("user", "favorites", min_time, max_time, cursor, count, true)?;
    let out = runner.run_json(args).await?;
    let json = out.json.unwrap_or(Value::Null);
    let log_id = extract_envelope_log_id(&json).or(out.log_id);
    ensure_cli_business_ok(&json, log_id.as_deref())?;
    Ok(parse_video_list(&json, log_id))
}

fn build_list_args(
    group: &str,
    sub: &str,
    min_time: Option<&TimeInput>,
    max_time: Option<&TimeInput>,
    cursor: Option<&str>,
    count: Option<u32>,
    microseconds: bool,
) -> Result<Vec<String>, CliError> {
    let mut args = vec![group.to_string(), sub.to_string()];
    if let Some(min_t) = min_time {
        let ts = if microseconds {
            min_t.to_micros()
        } else {
            min_t.to_millis()
        }
        .map_err(CliError::ExecutionFailed)?;
        args.push("--min-time".to_string());
        args.push(ts.to_string());
    }
    if let Some(max_t) = max_time {
        let ts = if microseconds {
            max_t.to_micros()
        } else {
            max_t.to_millis()
        }
        .map_err(CliError::ExecutionFailed)?;
        args.push("--max-time".to_string());
        args.push(ts.to_string());
    } else if let Some(c) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
        // douyin-open-cli 1.0.12 paginates via Cursor passed to the next --max-time.
        let validated_cursor = validate_cursor(c)?;
        args.push("--max-time".to_string());
        args.push(validated_cursor.to_string());
    }
    if let Some(n) = count {
        args.push("--count".to_string());
        args.push(n.clamp(1, 30).to_string());
    }
    Ok(args)
}

fn validate_item_id(raw: &str) -> Result<&str, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed.bytes().all(|b| b.is_ascii_digit())
        || !trimmed.bytes().any(|b| b != b'0')
    {
        return Err(CliError::ExecutionFailed(format!(
            "invalid item_id '{trimmed}': expected a positive integer"
        )));
    }
    Ok(trimmed)
}

fn validate_cursor(raw: &str) -> Result<&str, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CliError::ExecutionFailed(format!(
            "invalid cursor '{trimmed}': expected a non-negative integer"
        )));
    }
    Ok(trimmed)
}

fn parse_video_text(
    item_id: &str,
    json: &Value,
    fallback_log_id: Option<String>,
) -> Result<TranscriptResult, CliError> {
    let err_no = extract_err_no(json);
    let err_msg = extract_err_msg(json);
    let log_id = extract_envelope_log_id(json).or(fallback_log_id);

    if err_no == Some(ERR_ITEM_NOT_AVAILABLE) {
        let (transcript_status, resolved_msg) = if is_self_only_restriction(err_msg.as_deref()) {
            (
                TranscriptStatus::Restricted,
                err_msg.or_else(|| Some("只能查自己的视频".to_string())),
            )
        } else {
            (
                TranscriptStatus::Missing,
                err_msg.or_else(|| Some("item_id not available".to_string())),
            )
        };
        return Ok(TranscriptResult {
            item_id: item_id.to_string(),
            transcript_status,
            raw_high_quality_text: String::new(),
            spoken_text: String::new(),
            frame_urls: Vec::new(),
            effective_char_count: 0,
            err_no,
            err_msg: resolved_msg,
            log_id,
        });
    }

    ensure_cli_business_ok(json, log_id.as_deref())?;

    let raw_text = json
        .pointer("/data/data/high_quality_text")
        .or_else(|| json.pointer("/data/high_quality_text"))
        .or_else(|| json.get("high_quality_text"))
        .or_else(|| json.pointer("/data/data/text"))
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
        item_id: item_id.to_string(),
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

fn ensure_cli_business_ok(json: &Value, log_id: Option<&str>) -> Result<(), CliError> {
    let resolved_log_id = extract_envelope_log_id(json).or_else(|| log_id.map(ToString::to_string));
    let err_no = extract_err_no(json).unwrap_or(0);
    if err_no != 0 {
        let err_msg = extract_err_msg(json).unwrap_or_else(|| "CLI error".to_string());
        return Err(CliError::NonZeroExit {
            exit_code: 1,
            message: format!("err_no={err_no}: {err_msg}"),
            log_id: resolved_log_id,
        });
    }
    if json.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        let code = json.pointer("/error/code").and_then(non_empty_str);
        let msg = extract_err_msg(json).or_else(|| json.get("error").and_then(non_empty_str));
        let message = match (code, msg) {
            (Some(c), Some(m)) => format!("{c}: {m}"),
            (None, Some(m)) => m,
            (Some(c), None) => c,
            (None, None) => "CLI returned ok=false".to_string(),
        };
        return Err(CliError::NonZeroExit {
            exit_code: 1,
            message,
            log_id: resolved_log_id,
        });
    }
    Ok(())
}

fn parse_video_list(json: &Value, fallback_log_id: Option<String>) -> VideoListResult {
    let outer = json.get("data").unwrap_or(json);
    let payload = outer.get("data").filter(|v| v.is_object()).unwrap_or(outer);

    let mut filtered_reasons = BTreeMap::new();
    if let Some(reason_map) = payload
        .get("FilterReason")
        .or_else(|| payload.get("filter_reason"))
        .and_then(|v| v.as_object())
    {
        for (id, reason_val) in reason_map {
            let trimmed_id = id.trim();
            if trimmed_id.is_empty() {
                continue;
            }
            if let Some(reason) = value_to_string(reason_val) {
                filtered_reasons.insert(trimmed_id.to_string(), reason);
            }
        }
    }

    let raw_items = payload
        .get("AwemeList")
        .or_else(|| payload.get("Items"))
        .or_else(|| payload.get("list"))
        .or_else(|| payload.get("items"))
        .or_else(|| payload.get("videos"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut items = Vec::with_capacity(raw_items.len());
    let mut per_item_filtered_count = 0usize;

    for raw in raw_items {
        let item_info = raw
            .get("ItemInfo")
            .or_else(|| raw.get("item_info"))
            .unwrap_or(&raw);
        let base_info = item_info
            .get("BaseInfo")
            .or_else(|| item_info.get("base_info"))
            .unwrap_or(item_info);
        let share_info = item_info
            .get("ShareInfo")
            .or_else(|| item_info.get("share_info"));
        let stats_obj = item_info
            .get("StatisticsInfo")
            .or_else(|| item_info.get("statistics_info"))
            .or_else(|| item_info.get("Statistics"))
            .or_else(|| item_info.get("statistics"))
            .or_else(|| item_info.get("stats"))
            .or_else(|| raw.get("StatisticsInfo"))
            .or_else(|| raw.get("stats"))
            .or_else(|| raw.get("statistics"))
            .unwrap_or(&Value::Null);

        let aweme_id = first_string_value_field(
            &[base_info, &raw],
            &["Id", "id", "aweme_id", "AwemeId", "item_id", "ItemId"],
        )
        .unwrap_or_default();
        let desc = first_str_field(
            &[base_info, &raw],
            &[
                "Desc",
                "desc",
                "Caption",
                "caption",
                "ItemTitle",
                "item_title",
                "Title",
                "title",
            ],
        )
        .unwrap_or_default();
        let create_time =
            first_i64_field(&[base_info, &raw], &["CreateTime", "create_time"]).unwrap_or(0);
        let share_url = share_info
            .and_then(|si| first_str_field(&[si], &["Url", "url", "ShareUrl", "share_url"]))
            .or_else(|| {
                first_str_field(
                    &[base_info, item_info, &raw],
                    &["share_url", "ShareUrl", "url", "Url"],
                )
            });

        let stats = VideoStats {
            play_count: first_u64_field(
                stats_obj,
                &[
                    "PlayCountI64",
                    "PlayCount",
                    "play_count",
                    "ViewCountI64",
                    "ViewCount",
                    "view_count",
                ],
            ),
            digg_count: first_u64_field(
                stats_obj,
                &[
                    "DiggCountI64",
                    "DiggCount",
                    "digg_count",
                    "LikeCountI64",
                    "LikeCount",
                    "like_count",
                ],
            )
            .unwrap_or(0),
            comment_count: first_u64_field(
                stats_obj,
                &["CommentCountI64", "CommentCount", "comment_count"],
            )
            .unwrap_or(0),
            share_count: first_u64_field(
                stats_obj,
                &["ShareCountI64", "ShareCount", "share_count"],
            )
            .unwrap_or(0),
            collect_count: first_u64_field(
                stats_obj,
                &[
                    "CollectCountI64",
                    "CollectCount",
                    "collect_count",
                    "FavoriteCountI64",
                    "FavoriteCount",
                    "favorite_count",
                ],
            )
            .unwrap_or(0),
        };

        let per_item_reason =
            first_str_field(&[&raw, item_info], &["FilterReason", "filter_reason"]);
        if let Some(ref reason) = per_item_reason {
            per_item_filtered_count += 1;
            if !aweme_id.is_empty() {
                filtered_reasons
                    .entry(aweme_id.clone())
                    .or_insert_with(|| reason.clone());
            }
        }
        let filter_reason = per_item_reason.or_else(|| {
            (!aweme_id.is_empty())
                .then(|| filtered_reasons.get(&aweme_id).cloned())
                .flatten()
        });

        items.push(VideoItem {
            aweme_id,
            desc,
            create_time,
            share_url,
            filter_reason,
            stats,
        });
    }

    let cursor = payload
        .get("Cursor")
        .or_else(|| payload.get("cursor"))
        .and_then(value_to_string);
    let has_more = payload
        .get("HasMore")
        .or_else(|| payload.get("has_more"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let explicit_filtered = payload
        .get("filtered_count")
        .or_else(|| payload.get("FilteredCount"))
        .and_then(value_to_u64)
        .map(|n| n as usize);
    let filtered_count =
        explicit_filtered.unwrap_or_else(|| filtered_reasons.len().max(per_item_filtered_count));

    VideoListResult {
        items,
        cursor,
        has_more,
        filtered_count,
        filtered_reasons,
        log_id: extract_envelope_log_id(json).or(fallback_log_id),
    }
}

fn extract_err_no(json: &Value) -> Option<i64> {
    json.pointer("/data/err_no")
        .or_else(|| json.get("err_no"))
        .and_then(value_to_i64)
}

fn extract_err_msg(json: &Value) -> Option<String> {
    json.pointer("/data/err_msg")
        .or_else(|| json.get("err_msg"))
        .or_else(|| json.pointer("/error/message"))
        .and_then(non_empty_str)
}

fn extract_envelope_log_id(json: &Value) -> Option<String> {
    json.pointer("/data/log_id")
        .or_else(|| json.pointer("/error/log_id"))
        .or_else(|| json.get("log_id"))
        .and_then(non_empty_str)
        .or_else(|| extract_log_id(json))
}

fn is_self_only_restriction(err_msg: Option<&str>) -> bool {
    err_msg.is_some_and(|msg| {
        msg.contains("只能查自己") || msg.to_ascii_lowercase().contains("own video")
    })
}

fn first_str_field(objs: &[&Value], keys: &[&str]) -> Option<String> {
    for obj in objs {
        for key in keys {
            if let Some(s) = obj.get(*key).and_then(non_empty_str) {
                return Some(s);
            }
        }
    }
    None
}

fn first_string_value_field(objs: &[&Value], keys: &[&str]) -> Option<String> {
    for obj in objs {
        for key in keys {
            if let Some(s) = obj.get(*key).and_then(value_to_string) {
                return Some(s);
            }
        }
    }
    None
}

fn first_i64_field(objs: &[&Value], keys: &[&str]) -> Option<i64> {
    for obj in objs {
        for key in keys {
            if let Some(n) = obj.get(*key).and_then(value_to_i64) {
                return Some(n);
            }
        }
    }
    None
}

fn first_u64_field(obj: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(value_to_u64) {
            return Some(n);
        }
    }
    None
}

fn non_empty_str(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn value_to_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn value_to_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn build_list_args_maps_cursor_to_max_time_and_clamps_count() {
        let args = build_list_args(
            "video",
            "list",
            None,
            None,
            Some(" 1767225600000 "),
            Some(50),
            false,
        )
        .unwrap();
        assert_eq!(
            args,
            vec![
                "video",
                "list",
                "--max-time",
                "1767225600000",
                "--count",
                "30"
            ]
        );
        assert!(!args.iter().any(|a| a == "--cursor"));

        // Explicit max_time takes precedence over cursor, and count is clamped to >= 1.
        let min_t = TimeInput::Seconds(1_767_000_000);
        let max_t = TimeInput::Seconds(1_767_500_000);
        let fav_args = build_list_args(
            "user",
            "favorites",
            Some(&min_t),
            Some(&max_t),
            Some("999"),
            Some(0),
            true,
        )
        .unwrap();
        assert_eq!(
            fav_args,
            vec![
                "user",
                "favorites",
                "--min-time",
                "1767000000000000",
                "--max-time",
                "1767500000000000",
                "--count",
                "1"
            ]
        );
    }

    #[test]
    fn parse_video_list_handles_double_envelope_favorites_and_filtered_reasons() {
        let payload = json!({
            "ok": true,
            "data": {
                "err_no": 0,
                "err_msg": "success",
                "log_id": "log_fav_inner_001",
                "data": {
                    "Cursor": 1767200000000000_i64,
                    "HasMore": true,
                    "ItemIds": [7400000000000002001_i64, 7400000000000002002_i64],
                    "FilterReason": {
                        "7400000000000002002": "private_or_unavailable"
                    },
                    "Items": [
                        {
                            "ItemInfo": {
                                "BaseInfo": {
                                    "Id": 7400000000000002001_i64,
                                    "CreateTime": 1767200000,
                                    "GroupId": 7400000000000002001_i64,
                                    "OpenUserId": "open_user_1",
                                    "Desc": "",
                                    "Caption": "收藏标题占位",
                                    "ItemTitle": "备用标题"
                                },
                                "ShareInfo": {
                                    "Url": "https://www.douyin.com/video/7400000000000002001"
                                },
                                "StatisticsInfo": {
                                    "CommentCountI64": 190,
                                    "DiggCountI64": 3200,
                                    "ShareCountI64": 410,
                                    "CollectCount": 980
                                }
                            },
                            "RelatedUserInfo": {
                                "Nickname": "Author"
                            }
                        }
                    ]
                }
            },
            "meta": { "schema_version": "1" }
        });

        let parsed = parse_video_list(&payload, None);
        assert_eq!(parsed.cursor.as_deref(), Some("1767200000000000"));
        assert!(parsed.has_more);
        assert_eq!(parsed.filtered_count, 1);
        assert_eq!(
            parsed
                .filtered_reasons
                .get("7400000000000002002")
                .map(String::as_str),
            Some("private_or_unavailable")
        );
        assert_eq!(parsed.log_id.as_deref(), Some("log_fav_inner_001"));
        assert_eq!(parsed.items.len(), 1);
        let item = &parsed.items[0];
        assert_eq!(item.aweme_id, "7400000000000002001");
        assert_eq!(item.desc, "收藏标题占位");
        assert_eq!(item.create_time, 1767200000);
        assert_eq!(
            item.share_url.as_deref(),
            Some("https://www.douyin.com/video/7400000000000002001")
        );
        assert_eq!(item.stats.digg_count, 3200);
        assert_eq!(item.stats.comment_count, 190);
        assert_eq!(item.stats.share_count, 410);
        assert_eq!(item.stats.collect_count, 980);
    }

    #[test]
    fn parse_video_list_handles_empty_aweme_list_with_filter_reason_and_legacy_items() {
        let empty_filtered = json!({
            "ok": true,
            "data": {
                "err_no": 0,
                "err_msg": "success",
                "log_id": "log_list_filtered",
                "data": {
                    "Cursor": 1767225600000_i64,
                    "HasMore": false,
                    "ItemIds": [7400000000000001099_i64],
                    "AwemeList": [],
                    "FilterReason": {
                        "7400000000000001099": "self_visible_only"
                    }
                }
            }
        });
        let res = parse_video_list(&empty_filtered, None);
        assert!(res.items.is_empty());
        assert_eq!(res.filtered_count, 1);
        assert_eq!(
            res.filtered_reasons
                .get("7400000000000001099")
                .map(String::as_str),
            Some("self_visible_only")
        );

        let legacy = json!({
            "err_no": 0,
            "log_id": "legacy_log",
            "data": {
                "cursor": "2",
                "has_more": false,
                "list": [
                    {
                        "aweme_id": "7400000000000002002",
                        "desc": "Legacy filtered item",
                        "create_time": 1767203600,
                        "FilterReason": "private_or_unavailable",
                        "stats": {
                            "digg_count": 10
                        }
                    }
                ]
            }
        });
        let legacy_res = parse_video_list(&legacy, None);
        assert_eq!(legacy_res.filtered_count, 1);
        assert_eq!(
            legacy_res
                .filtered_reasons
                .get("7400000000000002002")
                .map(String::as_str),
            Some("private_or_unavailable")
        );
        assert_eq!(
            legacy_res.items[0].filter_reason.as_deref(),
            Some("private_or_unavailable")
        );
    }

    #[test]
    fn ensure_cli_business_ok_handles_double_envelope_and_error_object() {
        let ok_json = json!({
            "ok": true,
            "data": { "err_no": 0, "err_msg": "success", "log_id": "log_ok", "data": {} }
        });
        assert!(ensure_cli_business_ok(&ok_json, None).is_ok());

        let nested_err = json!({
            "ok": false,
            "data": {
                "err_no": 28001099,
                "err_msg": "rate limited",
                "log_id": "log_nested_err"
            }
        });
        let err = ensure_cli_business_ok(&nested_err, None).unwrap_err();
        match err {
            CliError::NonZeroExit {
                message, log_id, ..
            } => {
                assert!(message.contains("28001099"));
                assert!(message.contains("rate limited"));
                assert_eq!(log_id.as_deref(), Some("log_nested_err"));
            }
            other => panic!("unexpected error variant: {other:?}"),
        }

        let top_err = json!({
            "ok": false,
            "error": {
                "code": "AUTH_REQUIRED",
                "message": "missing login",
                "log_id": "log_top_err"
            }
        });
        let err = ensure_cli_business_ok(&top_err, None).unwrap_err();
        match err {
            CliError::NonZeroExit {
                message, log_id, ..
            } => {
                assert!(message.contains("AUTH_REQUIRED"));
                assert!(message.contains("missing login"));
                assert_eq!(log_id.as_deref(), Some("log_top_err"));
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
    }

    #[test]
    fn parse_video_text_handles_restricted_missing_empty_and_success() {
        let restricted = json!({
            "ok": false,
            "data": {
                "err_no": 28001007,
                "err_msg": "只能查自己的视频",
                "log_id": "log_restricted_1",
                "data": {}
            }
        });
        let res = parse_video_text("7400000000000008888", &restricted, None).unwrap();
        assert_eq!(res.transcript_status, TranscriptStatus::Restricted);
        assert_eq!(res.err_no, Some(28001007));
        assert_eq!(res.err_msg.as_deref(), Some("只能查自己的视频"));
        assert_eq!(res.log_id.as_deref(), Some("log_restricted_1"));

        let restricted_en = json!({
            "ok": false,
            "data": {
                "err_no": 28001007,
                "err_msg": "can only query own video",
                "log_id": "log_restricted_en"
            }
        });
        let res_en = parse_video_text("7400000000000008889", &restricted_en, None).unwrap();
        assert_eq!(res_en.transcript_status, TranscriptStatus::Restricted);

        let missing = json!({
            "ok": false,
            "data": {
                "err_no": 28001007,
                "err_msg": "item_id not available",
                "log_id": "log_missing_1"
            }
        });
        let res_missing = parse_video_text("7400000000000009999", &missing, None).unwrap();
        assert_eq!(res_missing.transcript_status, TranscriptStatus::Missing);
        assert_eq!(
            res_missing.err_msg.as_deref(),
            Some("item_id not available")
        );

        let success = json!({
            "ok": true,
            "data": {
                "err_no": 0,
                "err_msg": "success",
                "log_id": "log_text_ok",
                "data": {
                    "item_id": "7400000000000001001",
                    "high_quality_text": "第一句口播\nhttps://cdn.example.com/frame.jpg"
                }
            }
        });
        let res_ok = parse_video_text("7400000000000001001", &success, None).unwrap();
        assert_eq!(res_ok.transcript_status, TranscriptStatus::Available);
        assert_eq!(res_ok.spoken_text, "第一句口播");
        assert_eq!(res_ok.frame_urls, vec!["https://cdn.example.com/frame.jpg"]);
        assert_eq!(res_ok.log_id.as_deref(), Some("log_text_ok"));

        let empty = json!({
            "ok": true,
            "data": {
                "err_no": 0,
                "log_id": "log_text_empty",
                "data": { "high_quality_text": "   " }
            }
        });
        let res_empty = parse_video_text("7400000000000001002", &empty, None).unwrap();
        assert_eq!(res_empty.transcript_status, TranscriptStatus::Empty);

        let other_err = json!({
            "ok": false,
            "data": {
                "err_no": 28001001,
                "err_msg": "invalid parameter",
                "log_id": "log_other_err"
            }
        });
        assert!(parse_video_text("bad", &other_err, None).is_err());
    }

    #[test]
    fn validate_item_id_and_cursor_accept_valid_and_reject_invalid() {
        assert_eq!(validate_item_id("1").unwrap(), "1");
        assert_eq!(
            validate_item_id(" 7400000000000001001 ").unwrap(),
            "7400000000000001001"
        );
        for bad in [
            "",
            "   ",
            "0",
            "000",
            "-1",
            "+1",
            "123abc",
            "--debug-unsafe",
        ] {
            assert!(
                validate_item_id(bad).is_err(),
                "item_id '{bad}' should be rejected"
            );
        }

        assert_eq!(validate_cursor("0").unwrap(), "0");
        assert_eq!(validate_cursor(" 1767225600000 ").unwrap(), "1767225600000");
        for bad in ["", "   ", "-1", "+100", "123abc", "--debug-unsafe"] {
            assert!(
                validate_cursor(bad).is_err(),
                "cursor '{bad}' should be rejected"
            );
        }

        assert!(build_list_args("video", "list", None, None, Some("0"), None, false).is_ok());
        for bad_cursor in ["-1", "--debug-unsafe", "abc"] {
            assert!(
                build_list_args("video", "list", None, None, Some(bad_cursor), None, false)
                    .is_err(),
                "build_list_args should reject cursor '{bad_cursor}'"
            );
        }
    }

    #[tokio::test]
    async fn fetch_video_text_rejects_invalid_item_id_before_invoking_cli() {
        let dir = tempfile::tempdir().unwrap();
        let runner = CliRunner::new(
            dir.path().join("nonexistent-cli"),
            "test",
            None,
            dir.path(),
            std::time::Duration::from_millis(500),
        )
        .unwrap();

        for bad_id in ["", "0", "-5", "123abc", "--debug-unsafe"] {
            let err = fetch_video_text(&runner, bad_id).await.unwrap_err();
            assert!(
                matches!(err, CliError::ExecutionFailed(_)),
                "expected ExecutionFailed validation error for '{bad_id}', got {err:?}"
            );
        }
    }
}
