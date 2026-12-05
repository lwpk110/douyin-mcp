use douyin_mcp_common::{TranscriptResult, TranscriptStatus};
use serde::{Deserialize, Serialize};

use crate::cli::CliRunner;
use crate::services::share_link::{resolve_share_link, ResolvedShareLink};
use crate::services::video::fetch_video_text;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoBreakdownResult {
    pub item_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_resolution: Option<ResolvedShareLink>,
    pub transcript_status: TranscriptStatus,
    pub spoken_text: String,
    pub frame_urls: Vec<String>,
    pub effective_char_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub err_no: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub err_msg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
}

/// Resolve share copy/link or `item_id`, call `video text --video-id` (handling
/// `TranscriptStatus::{Available, Missing, Restricted, Empty}`), split spoken text
/// from embedded frame/screenshot URLs, and compute effective char count.
pub async fn local_video_breakdown(
    runner: &CliRunner,
    item_id_or_share: &str,
) -> Result<VideoBreakdownResult, String> {
    let resolved = resolve_share_link(item_id_or_share)
        .await
        .map_err(|e| e.to_string())?;
    let transcript: TranscriptResult = fetch_video_text(runner, &resolved.item_id)
        .await
        .map_err(|e| e.to_string())?;

    Ok(VideoBreakdownResult {
        item_id: transcript.item_id,
        share_resolution: Some(resolved),
        transcript_status: transcript.transcript_status,
        spoken_text: transcript.spoken_text,
        frame_urls: transcript.frame_urls,
        effective_char_count: transcript.effective_char_count,
        err_no: transcript.err_no,
        err_msg: transcript.err_msg,
        log_id: transcript.log_id,
    })
}

/// Separate spoken lines from embedded frame/screenshot URLs (or markdown image syntax),
/// returning `(clean_spoken_text, frame_urls, effective_char_count)`.
pub fn split_transcript_and_frames(raw: &str) -> (String, Vec<String>, usize) {
    let mut spoken_lines = Vec::new();
    let mut frame_urls = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut remaining = trimmed.to_string();

        // Extract markdown image links `![alt](https://...)`
        while let Some(start) = remaining.find("![") {
            if let Some(mid) = remaining[start..].find("](") {
                let url_start = start + mid + 2;
                if let Some(end_rel) = remaining[url_start..].find(')') {
                    let url = remaining[url_start..url_start + end_rel].trim().to_string();
                    if is_http_url(&url) {
                        frame_urls.push(url);
                    }
                    remaining.replace_range(start..url_start + end_rel + 1, " ");
                    continue;
                }
            }
            break;
        }

        // Extract standalone or inline http(s) URLs (e.g., frame screenshot URLs).
        let mut kept_tokens = Vec::new();
        for tok in remaining.split_whitespace() {
            if let Some(url) = extract_url_token(tok) {
                frame_urls.push(url);
            } else if !matches!(tok, "[画面]" | "[截图]" | "画面:" | "frame:") {
                kept_tokens.push(tok);
            }
        }

        let cleaned = kept_tokens.join(" ").trim().to_string();
        if !cleaned.is_empty() {
            spoken_lines.push(cleaned);
        }
    }

    let spoken_text = spoken_lines.join("\n");
    let effective_char_count = spoken_text.chars().filter(|c| !c.is_whitespace()).count();
    (spoken_text, frame_urls, effective_char_count)
}

fn is_http_url(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

fn extract_url_token(token: &str) -> Option<String> {
    let cleaned =
        token.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | ','));
    if is_http_url(cleaned) {
        Some(cleaned.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_spoken_text_from_frame_urls_and_computes_effective_chars() {
        let raw = "今天拆解前3秒黄金钩子。\n![frame1](https://cdn.example.com/frame_01.jpg)\n第一步先抛出反常识结论！\nhttps://cdn.example.com/frame_02.png";
        let (spoken, frames, chars) = split_transcript_and_frames(raw);
        assert_eq!(spoken, "今天拆解前3秒黄金钩子。\n第一步先抛出反常识结论！");
        assert_eq!(
            frames,
            vec![
                "https://cdn.example.com/frame_01.jpg",
                "https://cdn.example.com/frame_02.png"
            ]
        );
        assert_eq!(
            chars,
            "今天拆解前3秒黄金钩子。第一步先抛出反常识结论！"
                .chars()
                .count()
        );
    }

    #[test]
    fn video_breakdown_result_serializes_restricted_status() {
        let result = VideoBreakdownResult {
            item_id: "7400000000000008888".to_string(),
            share_resolution: None,
            transcript_status: TranscriptStatus::Restricted,
            spoken_text: String::new(),
            frame_urls: Vec::new(),
            effective_char_count: 0,
            err_no: Some(28001007),
            err_msg: Some("只能查自己的视频".to_string()),
            log_id: Some("log_restricted_breakdown".to_string()),
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(value["transcript_status"], "restricted");
        assert_eq!(value["err_no"], 28001007);
        assert_eq!(value["err_msg"], "只能查自己的视频");
        assert_eq!(value["log_id"], "log_restricted_breakdown");
    }
}
