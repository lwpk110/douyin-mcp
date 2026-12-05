use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const CLI_VERSION: &str = "1.0.12";
pub const MISSING_TEXT_ITEM_ID: &str = "7400000000000009999";
pub const RESTRICTED_TEXT_ITEM_ID: &str = "7400000000000008888";

#[derive(Debug, Default, Serialize, Deserialize)]
struct MockState {
    status: String, // "logged_out" | "pending" | "success"
    poll_count: u32,
    snapshot_step: u32,
    account_name: String,
    open_id: String,
}

impl MockState {
    fn new_logged_out() -> Self {
        Self {
            status: "logged_out".to_string(),
            poll_count: 0,
            snapshot_step: 1,
            account_name: "DouyinDemoCreator".to_string(),
            open_id: "open_demo_8801".to_string(),
        }
    }
}

fn state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("DOUYIN_OPEN_CLI_AUTH_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(dir) = std::env::var_os("MOCK_CLI_STATE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    std::env::temp_dir().join("mock-douyin-open-cli")
}

fn state_file_path(dir: &Path) -> PathBuf {
    dir.join("mock_state.json")
}

fn load_state(dir: &Path) -> MockState {
    let path = state_file_path(dir);
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(state) = serde_json::from_str::<MockState>(&raw) {
            return state;
        }
    }
    MockState::new_logged_out()
}

fn save_state(dir: &Path, state: &MockState) {
    let _ = fs::create_dir_all(dir);
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let _ = fs::write(state_file_path(dir), bytes);
    }
}

fn emit_optional_upgrade_warning() {
    if std::env::var("MOCK_CLI_UPGRADE_WARNING").as_deref() == Ok("1") {
        eprintln!("WARN: douyin-open-cli upgrade available: 1.0.12 -> 1.0.13");
    }
}

fn write_valid_png(path: &Path) -> std::io::Result<()> {
    // 8x8 solid white PNG built with genuine zlib stored block & valid CRC32.
    let width: u32 = 8;
    let height: u32 = 8;
    let mut row = Vec::with_capacity(1 + (width as usize) * 4);
    row.push(0u8); // filter type None
    row.resize(1 + (width as usize) * 4, 255u8); // RGBA white
    let mut raw_scanlines = Vec::with_capacity(row.len() * (height as usize));
    for _ in 0..height {
        raw_scanlines.extend_from_slice(&row);
    }
    let zlib = zlib_stored(&raw_scanlines);

    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    append_png_chunk(&mut png, b"IHDR", &ihdr);
    append_png_chunk(&mut png, b"IDAT", &zlib);
    append_png_chunk(&mut png, b"IEND", &[]);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, png)
}

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let len = data.len() as u16;
    let nlen = !len;
    let mut out = Vec::with_capacity(2 + 5 + data.len() + 4);
    out.push(0x78);
    out.push(0x01);
    out.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn append_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn write_enabled() -> bool {
    std::env::var("MOCK_CLI_ENABLE_WRITE").as_deref() == Ok("1")
}

fn print_help_root() {
    println!("douyin-open-cli {CLI_VERSION}");
    println!("Commands:");
    println!("  auth     Manage authentication state");
    println!("  video    Query creator videos and transcripts");
    println!("  user     Query user profile and public favorites");
    if write_enabled() {
        println!("  publish  Manage publishing write actions");
    }
}

fn print_help_group(group: &str) {
    match group {
        "auth" => {
            println!("Commands:\n  login\n  status\n  logout");
        }
        "video" => {
            println!("Commands:\n  list\n  text");
        }
        "user" => {
            println!("Commands:\n  favorites");
        }
        "publish" if write_enabled() => {
            println!("Commands:\n  create");
        }
        _ => {
            eprintln!("unknown subcommand '{group}'");
            std::process::exit(2);
        }
    }
}

fn find_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    for i in 0..args.len() {
        if args[i] == flag {
            return args.get(i + 1).map(String::as_str);
        }
        if let Some(rest) = args[i].strip_prefix(&format!("{flag}=")) {
            return Some(rest);
        }
    }
    None
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn has_flag_prefix(args: &[String], flag: &str) -> bool {
    let prefix = format!("{flag}=");
    args.iter().any(|a| a == flag || a.starts_with(&prefix))
}

fn validate_count_flag(rest: &[String]) {
    if let Some(raw) = find_flag_value(rest, "--count") {
        let valid = raw
            .parse::<u32>()
            .ok()
            .is_some_and(|n| (1..=30).contains(&n));
        if !valid {
            eprintln!("invalid --count (expected 1-30): {raw}");
            std::process::exit(2);
        }
    }
}

fn openapi_envelope(ok: bool, err_no: i64, err_msg: &str, log_id: &str, data: Value) -> Value {
    json!({
        "ok": ok,
        "data": {
            "err_no": err_no,
            "err_msg": err_msg,
            "log_id": log_id,
            "data": data
        },
        "meta": {
            "schema_version": "1"
        }
    })
}

struct MockItemSpec<'a> {
    id: i64,
    create_time: i64,
    desc: &'a str,
    play_count: Option<u64>,
    digg_count: u64,
    comment_count: u64,
    share_count: u64,
    collect_count: u64,
    include_related_user: bool,
}

fn nested_item_info(spec: MockItemSpec<'_>) -> Value {
    let mut stats = serde_json::Map::new();
    if let Some(plays) = spec.play_count {
        stats.insert("PlayCount".to_string(), json!(plays));
    }
    stats.insert("CommentCountI64".to_string(), json!(spec.comment_count));
    stats.insert("DiggCountI64".to_string(), json!(spec.digg_count));
    stats.insert("ShareCountI64".to_string(), json!(spec.share_count));
    stats.insert("CollectCount".to_string(), json!(spec.collect_count));

    let mut obj = serde_json::Map::new();
    obj.insert(
        "ItemInfo".to_string(),
        json!({
            "BaseInfo": {
                "Id": spec.id,
                "CreateTime": spec.create_time,
                "GroupId": spec.id,
                "OpenUserId": "open_demo_8801",
                "Desc": spec.desc,
                "Caption": spec.desc,
                "ItemTitle": spec.desc
            },
            "ShareInfo": {
                "Url": format!("https://www.douyin.com/video/{}", spec.id)
            },
            "StatisticsInfo": Value::Object(stats)
        }),
    );
    if spec.include_related_user {
        obj.insert(
            "RelatedUserInfo".to_string(),
            json!({
                "Nickname": "DouyinDemoCreator"
            }),
        );
    }
    Value::Object(obj)
}

fn main() {
    emit_optional_upgrade_warning();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || (args.len() == 1 && (args[0] == "--help" || args[0] == "-h")) {
        print_help_root();
        return;
    }
    if args.len() == 1 && (args[0] == "--version" || args[0] == "-V") {
        println!("douyin-open-cli {CLI_VERSION}");
        return;
    }
    if args.len() >= 2 && (args[1] == "--help" || args[1] == "-h") {
        print_help_group(&args[0]);
        return;
    }

    let dir = state_dir();
    let _ = fs::create_dir_all(&dir);

    match args.first().map(String::as_str) {
        Some("auth") => handle_auth(&dir, &args[1..]),
        Some("video") => handle_video(&dir, &args[1..]),
        Some("user") => handle_user(&args[1..]),
        Some("publish") if write_enabled() => handle_publish(&args[1..]),
        _ => {
            eprintln!("unsupported command: {}", args.join(" "));
            std::process::exit(2);
        }
    }
}

fn handle_auth(dir: &Path, rest: &[String]) {
    let mut state = load_state(dir);
    match rest.first().map(String::as_str) {
        Some("status") => {
            let authenticated = state.status == "success";
            let credential_status = if authenticated {
                "valid"
            } else if state.status == "pending" {
                "pending"
            } else {
                "credentials_missing"
            };
            let missing_scopes = if authenticated {
                json!([])
            } else {
                json!(["user.video.list.info", "user.video.engagement.records"])
            };
            let requested_scopes = if authenticated {
                json!(["user.video.list.info", "user.video.engagement.records"])
            } else {
                json!([])
            };
            let out = json!({
                "ok": true,
                "err_no": 0,
                "err_msg": "",
                "log_id": "mock_log_auth_status_001",
                "data": {
                    "logged_in": authenticated,
                    "credential_status": credential_status,
                    "missing_scopes": missing_scopes,
                    "reauthorization_required": !authenticated,
                    "requested_scopes": requested_scopes,
                    // Wave 1 keeps legacy status/authenticated aliases until Wave 2 merges Worker 1 auth/mod.rs.
                    "status": if authenticated { "authenticated" } else { &state.status },
                    "authenticated": authenticated,
                    "account_name": if authenticated { Value::String(state.account_name) } else { Value::Null },
                    "open_id": if authenticated { Value::String(state.open_id) } else { Value::Null },
                    "expires_at": "2027-01-01T00:00:00Z",
                    // Dummy secret fields to verify douyin-mcp-local strips them everywhere.
                    "access_token": "mock_secret_access_token_never_leak",
                    "refresh_token": "mock_secret_refresh_token_never_leak"
                },
                "meta": {
                    "schema_version": "1"
                }
            });
            println!("{out}");
        }
        Some("login") => {
            if has_flag(rest, "--begin") {
                if state.status == "success" {
                    let out = json!({
                        "err_no": 0,
                        "log_id": "mock_log_login_already_ok",
                        "data": {
                            "status": "success",
                            "account_name": state.account_name,
                            "expires_at": "2027-01-01T00:00:00Z"
                        }
                    });
                    println!("{out}");
                    return;
                }

                let qr_path = dir.join("login_qr.png");
                if let Err(err) = write_valid_png(&qr_path) {
                    eprintln!("failed to create mock QR PNG: {err}");
                    std::process::exit(1);
                }
                state.status = "pending".to_string();
                state.poll_count = 0;
                save_state(dir, &state);

                let retry_after = std::env::var("MOCK_CLI_RETRY_AFTER_SECS")
                    .ok()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.25);

                let out = json!({
                    "err_no": 0,
                    "log_id": "mock_log_login_begin_001",
                    "data": {
                        "status": "pending",
                        "qr_image_path": qr_path.display().to_string(),
                        "expires_at": "2099-01-01T00:00:00Z",
                        "retry_after_seconds": retry_after
                    }
                });
                println!("{out}");
            } else if has_flag(rest, "--complete") {
                if state.status == "pending" {
                    state.poll_count += 1;
                    let force_flag = dir.join("complete.flag").exists();
                    let threshold = std::env::var("MOCK_CLI_AUTO_COMPLETE_AFTER")
                        .ok()
                        .and_then(|s| s.parse::<u32>().ok());

                    if force_flag || threshold.is_some_and(|n| state.poll_count >= n) {
                        state.status = "success".to_string();
                    }
                    save_state(dir, &state);
                }

                let out = json!({
                    "err_no": 0,
                    "log_id": "mock_log_login_complete_001",
                    "data": {
                        "status": state.status,
                        "account_name": if state.status == "success" { Value::String(state.account_name) } else { Value::Null },
                        "open_id": if state.status == "success" { Value::String(state.open_id) } else { Value::Null },
                        "expires_at": "2027-01-01T00:00:00Z"
                    }
                });
                println!("{out}");
            } else {
                eprintln!("auth login requires --begin or --complete");
                std::process::exit(2);
            }
        }
        Some("logout") => {
            state.status = "logged_out".to_string();
            state.poll_count = 0;
            let _ = fs::remove_file(dir.join("complete.flag"));
            save_state(dir, &state);
            let out = json!({
                "err_no": 0,
                "log_id": "mock_log_logout_001",
                "data": { "status": "logged_out" }
            });
            println!("{out}");
        }
        _ => {
            eprintln!("unsupported auth subcommand");
            std::process::exit(2);
        }
    }
}

fn handle_video(dir: &Path, rest: &[String]) {
    match rest.first().map(String::as_str) {
        Some("list") => {
            if has_flag_prefix(rest, "--cursor") {
                eprintln!("unknown flag '--cursor': video list paginates via --max-time");
                std::process::exit(2);
            }
            validate_count_flag(rest);

            let mut max_time_ms: Option<i64> = None;
            for flag in ["--min-time", "--max-time"] {
                if let Some(raw) = find_flag_value(rest, flag) {
                    let parsed = raw.parse::<i64>().unwrap_or(0);
                    // Validate millisecond timestamps (13+ digits for modern dates).
                    if !(1_000_000_000_000..100_000_000_000_000).contains(&parsed) {
                        eprintln!("invalid millisecond timestamp for {flag}: {raw}");
                        std::process::exit(2);
                    }
                    if flag == "--max-time" {
                        max_time_ms = Some(parsed);
                    }
                }
            }

            if max_time_ms.is_some_and(|ts| ts <= 1_767_225_600_000) {
                let page2 = json!({
                    "Cursor": 1767139200000_i64,
                    "HasMore": false,
                    "ItemIds": [7400000000000001000_i64],
                    "AwemeList": [
                        nested_item_info(MockItemSpec {
                            id: 7400000000000001000,
                            create_time: 1767139200,
                            desc: "第二页历史作品：脚本拆解与剪辑节奏",
                            play_count: Some(7400),
                            digg_count: 410,
                            comment_count: 31,
                            share_count: 52,
                            collect_count: 140,
                            include_related_user: false,
                        })
                    ],
                    "FilterReason": {}
                });
                let out = openapi_envelope(true, 0, "success", "mock_log_video_list_002", page2);
                println!("{out}");
                return;
            }

            // Advance engagement step whenever snapshot_step2.flag exists or env requests auto-step.
            let mut state = load_state(dir);
            let step = if dir.join("snapshot_step2.flag").exists() {
                2
            } else {
                state.snapshot_step.max(1)
            };
            if std::env::var("MOCK_CLI_AUTO_STEP_SNAPSHOT").as_deref() == Ok("1") {
                state.snapshot_step = state.snapshot_step.max(1) + 1;
                save_state(dir, &state);
            }

            let mut item_ids = vec![7400000000000001001_i64, 7400000000000001002_i64];
            let mut list = vec![
                nested_item_info(MockItemSpec {
                    id: 7400000000000001001,
                    create_time: 1767225600,
                    desc: "前3秒如何用反常识钩子拉高完播率 #效率工具",
                    play_count: Some(if step >= 2 { 25000 } else { 18000 }),
                    digg_count: if step >= 2 { 1500 } else { 1200 },
                    comment_count: if step >= 2 { 120 } else { 85 },
                    share_count: if step >= 2 { 210 } else { 150 },
                    collect_count: if step >= 2 { 380 } else { 290 },
                    include_related_user: false,
                }),
                nested_item_info(MockItemSpec {
                    id: 7400000000000001002,
                    create_time: 1767312000,
                    desc: "本地部署工作流 3 分钟上手模板",
                    play_count: Some(if step >= 2 { 11200 } else { 9800 }),
                    digg_count: if step >= 2 { 640 } else { 610 },
                    comment_count: if step >= 2 { 44 } else { 40 },
                    share_count: if step >= 2 { 75 } else { 70 },
                    collect_count: if step >= 2 { 195 } else { 180 },
                    include_related_user: false,
                }),
            ];

            if step >= 2 {
                item_ids.push(7400000000000001003_i64);
                list.push(nested_item_info(MockItemSpec {
                    id: 7400000000000001003,
                    create_time: 1767398400,
                    desc: "新发布：复盘模板自动出图实测",
                    play_count: Some(4200),
                    digg_count: 320,
                    comment_count: 28,
                    share_count: 45,
                    collect_count: 110,
                    include_related_user: false,
                }));
            }
            item_ids.push(7400000000000001099_i64);

            let out = openapi_envelope(
                true,
                0,
                "success",
                "mock_log_video_list_001",
                json!({
                    "Cursor": 1767225600000_i64,
                    "HasMore": true,
                    "ItemIds": item_ids,
                    "AwemeList": list,
                    "FilterReason": {
                        "7400000000000001099": "private_or_self_visible_only"
                    }
                }),
            );
            println!("{out}");
        }
        Some("text") => {
            if has_flag_prefix(rest, "--item-id") {
                eprintln!("unknown flag '--item-id': use --video-id");
                std::process::exit(2);
            }
            let Some(video_id) = find_flag_value(rest, "--video-id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                eprintln!("video text requires --video-id <int>");
                std::process::exit(2);
            };
            if video_id == MISSING_TEXT_ITEM_ID {
                let out = openapi_envelope(
                    false,
                    28001007,
                    "item_id not available",
                    "mock_log_missing_28001007",
                    json!({}),
                );
                println!("{out}");
                // Wave 1 keeps exit(0) until Wave 2 merges Worker 1 runner.rs; Wave 2 flips to exit(1).
                return;
            }
            if video_id == RESTRICTED_TEXT_ITEM_ID {
                let out = openapi_envelope(
                    false,
                    28001007,
                    "只能查自己的视频",
                    "mock_log_restricted_28001007",
                    json!({}),
                );
                println!("{out}");
                // Wave 1 keeps exit(0) until Wave 2 merges Worker 1 runner.rs; Wave 2 flips to exit(1).
                return;
            }
            let out = openapi_envelope(
                true,
                0,
                "success",
                "mock_log_video_text_001",
                json!({
                    "item_id": video_id,
                    "high_quality_text": "90% 做效率工具的朋友都忽略了这个前3秒动作！\n![frame1](https://cdn.example.com/frames/f1.png)\n第一步先把结果甩出来，第二步给出可直接抄走的模板。\nhttps://cdn.example.com/frames/f2.jpg\n第三步在评论区收集真实痛点并引导收藏。"
                }),
            );
            println!("{out}");
        }
        _ => {
            eprintln!("unsupported video subcommand");
            std::process::exit(2);
        }
    }
}

fn handle_user(rest: &[String]) {
    match rest.first().map(String::as_str) {
        Some("favorites") => {
            if has_flag_prefix(rest, "--cursor") {
                eprintln!("unknown flag '--cursor': user favorites paginates via --max-time");
                std::process::exit(2);
            }
            validate_count_flag(rest);

            let mut max_time_us: Option<i64> = None;
            for flag in ["--min-time", "--max-time"] {
                if let Some(raw) = find_flag_value(rest, flag) {
                    let parsed = raw.parse::<i64>().unwrap_or(0);
                    // Validate microsecond timestamps (16+ digits for modern dates).
                    if parsed < 1_000_000_000_000_000 {
                        eprintln!("invalid microsecond timestamp for {flag}: {raw}");
                        std::process::exit(2);
                    }
                    if flag == "--max-time" {
                        max_time_us = Some(parsed);
                    }
                }
            }

            if max_time_us.is_some_and(|ts| ts <= 1_767_200_000_000_000) {
                let page2 = json!({
                    "Cursor": 1767113600000000_i64,
                    "HasMore": false,
                    "ItemIds": [7400000000000002000_i64],
                    "Items": [
                        nested_item_info(MockItemSpec {
                            id: 7400000000000002000,
                            create_time: 1767113600,
                            desc: "第二页收藏视频示例",
                            play_count: None,
                            digg_count: 1450,
                            comment_count: 88,
                            share_count: 120,
                            collect_count: 430,
                            include_related_user: true,
                        })
                    ],
                    "FilterReason": {}
                });
                let out =
                    openapi_envelope(true, 0, "success", "mock_log_user_favorites_002", page2);
                println!("{out}");
                return;
            }

            let out = openapi_envelope(
                true,
                0,
                "success",
                "mock_log_user_favorites_001",
                json!({
                    "Cursor": 1767200000000000_i64,
                    "HasMore": true,
                    "ItemIds": [7400000000000002001_i64, 7400000000000002002_i64],
                    "Items": [
                        nested_item_info(MockItemSpec {
                            id: 7400000000000002001,
                            create_time: 1767200000,
                            desc: "高收藏知识拆解示例",
                            play_count: None,
                            digg_count: 3200,
                            comment_count: 190,
                            share_count: 410,
                            collect_count: 980,
                            include_related_user: true,
                        })
                    ],
                    "FilterReason": {
                        "7400000000000002002": "private_or_unavailable"
                    }
                }),
            );
            println!("{out}");
        }
        _ => {
            eprintln!("unsupported user subcommand");
            std::process::exit(2);
        }
    }
}

fn handle_publish(rest: &[String]) {
    if rest.first().map(String::as_str) != Some("create") {
        eprintln!("unsupported publish subcommand");
        std::process::exit(2);
    }
    let Some(data_arg) = find_flag_value(rest, "--data") else {
        eprintln!("publish create requires --data @FILE");
        std::process::exit(2);
    };
    let file_path = data_arg.strip_prefix('@').unwrap_or(data_arg);
    let bytes = match fs::read(file_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("failed to read --data file '{file_path}': {e}");
            std::process::exit(2);
        }
    };
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        eprintln!("UTF-8 BOM detected in --data file");
        std::process::exit(2);
    }
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("invalid JSON in --data file: {e}");
            std::process::exit(2);
        }
    };
    let dry_run = has_flag(rest, "--dry-run");
    let yes = has_flag(rest, "--yes");
    let out = json!({
        "err_no": 0,
        "log_id": if dry_run { "mock_log_publish_preview" } else { "mock_log_publish_exec" },
        "data": {
            "dry_run": dry_run,
            "committed": yes && !dry_run,
            "echo_title": payload.get("title").cloned().unwrap_or(Value::Null)
        }
    });
    println!("{out}");
}
