//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_radar_parse.rs
//!
//! 1. RESPONSIBILITY:
//!    - Pure Antigravity project config JSON scanner, integer RFC3339 nanosecond/millisecond parser, chat lifecycle badge/title normalizer, `32 KiB` `transcript.jsonl` tail signal reader, and paged `ListConversations` helper.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `TailSignal`, `gemini_home_dir`, `summaries_db_path`, `brain_dir_path`, `decode_file_uri`, `parse_rfc3339_ns`, `parse_rfc3339_ms`, `status_badge_for`, `parse_title_parts`, `topic_changed`, `read_transcript_tail_signal`, `discover_disk_projects`, and `list_ls_conversations_paged`.
//!    - Excludes: Full-file token burn scanning (`agy_transcript_scan.rs`) and catalog snapshot assembly (`agy_catalog.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Render Stage-1/2 Done badges exclusively with monochrome `✓[DONE]` (`\u2713`), never neon green `✅` (`\u2705`).
//!    - Read at most the trailing `32 KiB` of `transcript.jsonl` read-only and ignore `"Needs Your Call: None"` or URL `?query=` parameters when detecting pending questions.
//! 4. DATA & MUTABILITY:
//!    - Stateless pure parsers plus bounded read-only file/loopback helpers; zero mutable state.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and URI decoding, lifecycle badge, topic-freeze, and tail-question unit tests.

use std::env;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::antigravity_rpc::call_conversation_service;

#[derive(Debug, Clone)]
pub struct TailSignal {
    pub last_speaker: String,
    pub preview: String,
    pub has_question: bool,
    pub has_error_tail: bool,
}

pub fn gemini_home_dir() -> PathBuf {
    if let Ok(dir) = env::var("ANTIGRAVITY_GEMINI_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".gemini"))
        .unwrap_or_else(|| PathBuf::from(".gemini"))
}

pub fn summaries_db_path() -> PathBuf {
    if let Ok(app_dir) = env::var("ANTIGRAVITY_APP_DATA_DIR")
        && !app_dir.trim().is_empty()
    {
        let p = PathBuf::from(app_dir).join("conversation_summaries.db");
        if p.is_file() {
            return p;
        }
    }
    gemini_home_dir()
        .join("antigravity")
        .join("conversation_summaries.db")
}

pub fn brain_dir_path() -> PathBuf {
    if let Ok(app_dir) = env::var("ANTIGRAVITY_APP_DATA_DIR")
        && !app_dir.trim().is_empty()
    {
        return PathBuf::from(app_dir).join("brain");
    }
    gemini_home_dir().join("antigravity").join("brain")
}

pub fn decode_file_uri(uri: &str) -> String {
    let stripped = uri.trim().strip_prefix("file://").unwrap_or(uri.trim());
    let bytes = stripped.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let mut s = String::from_utf8_lossy(&out).replace('\\', "/");
    // Strip the leading `/` only for Windows drive URIs (`file:///C:/...` -> `C:/...`),
    // preserving POSIX absolute paths (`file:///Users/alice/repo` -> `/Users/alice/repo`).
    if s.len() >= 3
        && s.as_bytes()[0] == b'/'
        && s.as_bytes()[1].is_ascii_alphabetic()
        && s.as_bytes()[2] == b':'
    {
        s.remove(0);
    }
    if s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
        let drive = (s.as_bytes()[0] as char).to_ascii_uppercase();
        s.replace_range(0..1, &drive.to_string());
    }
    s
}

/// Pure integer RFC3339 / SQLite timestamp parser (`YYYY-MM-DD[T ]HH:MM:SS[.nnnnnnnnn](Z|±HH:MM)`) returning Unix nanoseconds.
/// Returns `None` for invalid strings or pre-epoch sentinel timestamps (e.g. `0001-01-01 00:00:00+00:00`).
pub fn parse_rfc3339_ns(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;

    let rest = &s[19..];
    let (frac_ns, tz_part) = if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        let mut ns = 0i64;
        let mut weight = 100_000_000i64;
        for b in after_dot[..digits_len].bytes().take(9) {
            ns += ((b - b'0') as i64) * weight;
            weight /= 10;
        }
        (ns, &after_dot[digits_len..])
    } else {
        (0, rest)
    };

    let offset_secs: i64 = if tz_part.is_empty() || tz_part.eq_ignore_ascii_case("z") {
        0
    } else if (tz_part.starts_with('+') || tz_part.starts_with('-')) && tz_part.len() >= 6 {
        let sign = if tz_part.starts_with('-') { -1 } else { 1 };
        let oh: i64 = tz_part.get(1..3)?.parse().ok()?;
        let om: i64 = tz_part.get(4..6)?.parse().ok()?;
        sign * (oh * 3600 + om * 60)
    } else {
        0
    };

    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let utc_secs = days * 86_400 + hour * 3600 + min * 60 + sec - offset_secs;
    if utc_secs < 0 {
        return None;
    }
    utc_secs.checked_mul(1_000_000_000)?.checked_add(frac_ns)
}

/// Pure integer RFC3339 / SQLite timestamp parser returning Unix milliseconds.
pub fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    if raw.trim().len() < 19 {
        return None;
    }
    match parse_rfc3339_ns(raw) {
        Some(ns) => Some((ns / 1_000_000) as u64),
        None if raw.trim().starts_with("0001-") => Some(0),
        None => None,
    }
}

pub fn format_age_label(ts_ms: u64, now: u64) -> String {
    if ts_ms == 0 || now < ts_ms {
        return String::new();
    }
    let secs = (now - ts_ms) / 1000;
    if secs < 60 {
        "Just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

pub fn status_badge_for(code: &str) -> &'static str {
    match code {
        "WORK" => "⚡[WORK]",
        "PLAN" => "📐[PLAN]",
        "WAIT" => "❓[WAIT]",
        "TODO" => "📋[TODO]",
        "HOLD" => "⏸️[HOLD]",
        "INFO" => "📎[INFO]",
        "DONE" => "✓[DONE]",
        "KEEP" => "🧹[KEEP]",
        _ => "💬[CHAT]",
    }
}

pub fn has_explicit_lifecycle_tag(raw_title: &str, tags: &[String]) -> bool {
    for code in ["WORK", "PLAN", "WAIT", "CHAT", "TODO", "HOLD", "INFO", "DONE", "KEEP"] {
        let token = format!("[{code}]");
        if raw_title.contains(&token) {
            return true;
        }
    }
    tags.iter().any(|t| {
        t.starts_with("status:") || t == "keep"
    })
}

pub fn parse_title_parts(raw_title: &str, tags: &[String]) -> (String, String) {
    let safe = if raw_title.trim().is_empty() {
        "Untitled Session"
    } else {
        raw_title.trim()
    };
    for code in ["WORK", "PLAN", "WAIT", "CHAT", "TODO", "HOLD", "INFO", "DONE", "KEEP"] {
        let token = format!("[{code}]");
        if let Some(pos) = safe.find(&token) {
            let cleaned = strip_leading_decorations(safe[pos + token.len()..].trim());
            let topic = if cleaned.is_empty() {
                "Untitled".to_string()
            } else {
                cleaned
            };
            return (code.to_string(), topic);
        }
    }
    let code = if tags.iter().any(|t| t == "status:done" || t == "status:closed") {
        "DONE"
    } else if tags.iter().any(|t| t == "status:todo") {
        "TODO"
    } else if tags.iter().any(|t| t == "status:hold") {
        "HOLD"
    } else if tags.iter().any(|t| t == "status:info") {
        "INFO"
    } else if tags.iter().any(|t| t == "status:wait") {
        "WAIT"
    } else if tags.iter().any(|t| t == "status:work") {
        "WORK"
    } else if tags.iter().any(|t| t == "status:plan") {
        "PLAN"
    } else if tags.iter().any(|t| t == "keep") {
        "KEEP"
    } else {
        "CHAT"
    };
    let topic: String = strip_leading_decorations(safe).chars().take(32).collect();
    (
        code.to_string(),
        if topic.is_empty() {
            "Untitled".to_string()
        } else {
            topic
        },
    )
}

/// Returns `true` only when the normalized chat topic changed (ignoring project circle,
/// optional `📌` keep pin, lifecycle status badge `[WORK]`/`[PLAN]`/etc., and extra whitespace).
pub fn topic_changed(prev_title: &str, new_title: &str) -> bool {
    let normalize = |raw: &str| -> String {
        let (_, topic) = parse_title_parts(raw, &[]);
        topic.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    normalize(prev_title) != normalize(new_title)
}

fn strip_leading_decorations(s: &str) -> String {
    for (byte_pos, ch) in s.char_indices() {
        if ch.is_alphanumeric() || matches!(ch, '(' | '[' | '"' | '\'' | '`' | '/') {
            return s[byte_pos..].trim().to_string();
        }
    }
    s.trim().to_string()
}

/// Reads the trailing 32 KB of `brain/<id>/.system_generated/logs/transcript.jsonl` to detect pending questions or errors.
pub fn read_transcript_tail_signal(conversation_id: &str) -> Option<TailSignal> {
    let p = brain_dir_path()
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let mut f = File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let read_len = len.min(32_768);
    let _ = f.seek(SeekFrom::End(-(read_len as i64)));
    let mut buf = Vec::with_capacity(read_len as usize);
    f.read_to_end(&mut buf).ok()?;
    let chunk = String::from_utf8_lossy(&buf);

    let mut last_speaker = "UNKNOWN".to_string();
    let mut last_assistant = String::new();
    let mut has_error_tail = false;

    for line in chunk.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(step) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ty = step.get("type").and_then(Value::as_str).unwrap_or("");
        let src = step.get("source").and_then(Value::as_str).unwrap_or("");
        let st = step.get("status").and_then(Value::as_str).unwrap_or("");
        if ty == "USER_INPUT" || src == "USER_EXPLICIT" {
            last_speaker = "USER".to_string();
            has_error_tail = false;
        } else if ty == "PLANNER_RESPONSE" {
            if let Some(c) = step.get("content").and_then(Value::as_str)
                && !c.trim().is_empty()
            {
                last_speaker = "MODEL".to_string();
                last_assistant = c.trim().to_string();
            }
            if let Some(tcs) = step.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    if tc.get("name").and_then(Value::as_str) == Some("ask_question") {
                        last_speaker = "MODEL".to_string();
                        if !extract_assistant_tail_signal(&last_assistant).1 {
                            let q = tc
                                .pointer("/args/questions/0/question")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Waiting on your answer?");
                            last_assistant = if q.ends_with('?') {
                                q.to_string()
                            } else {
                                format!("{q}?")
                            };
                        }
                    }
                }
            }
        }
        if ty == "ERROR" || st == "ERROR" {
            has_error_tail = true;
        }
    }

    if last_assistant.is_empty() {
        return Some(TailSignal {
            last_speaker,
            preview: String::new(),
            has_question: false,
            has_error_tail,
        });
    }

    let (preview, has_question) = extract_assistant_tail_signal(&last_assistant);

    Some(TailSignal {
        last_speaker,
        preview,
        has_question,
        has_error_tail,
    })
}

fn sanitize_preview(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '>' | '#' | '~'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(165)
        .collect()
}

fn is_actionable_your_call(line: &str) -> bool {
    let cleaned: String = line
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '>' | '#'))
        .collect::<String>()
        .to_ascii_lowercase();
    let Some(pos) = cleaned.find("your call") else {
        return false;
    };
    let after = cleaned[pos + "your call".len()..]
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '-' | '—' | '–'));
    !(after.starts_with("none") && after[4..].chars().next().is_none_or(|c| !c.is_ascii_alphabetic()))
}

fn has_prose_question_mark(line: &str) -> bool {
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'?' {
            continue;
        }
        let next = line[idx + 1..].chars().next();
        if next.is_none_or(|c| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | '*' | '_')) {
            return true;
        }
    }
    false
}

/// Extracts `(preview, has_question)` from the final assistant markdown turn without false-triggering on `"Needs Your Call: None"` or URL `?query=` params.
pub fn extract_assistant_tail_signal(last_assistant: &str) -> (String, bool) {
    let raw_lines: Vec<&str> = last_assistant
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("---") && !l.starts_with("```"))
        .collect();
    if raw_lines.is_empty() {
        return (String::new(), false);
    }

    let tail_start = raw_lines.len().saturating_sub(6);
    let tail_slice = &raw_lines[tail_start..];
    let actionable_call_idx = tail_slice
        .iter()
        .position(|l| is_actionable_your_call(l))
        .map(|offset| tail_start + offset);

    let lower_tail = tail_slice.join(" ").to_ascii_lowercase();
    let has_question = actionable_call_idx.is_some()
        || tail_slice.iter().any(|l| has_prose_question_mark(l))
        || lower_tail.contains("option a")
        || lower_tail.contains("reply with");

    if let Some(idx) = actionable_call_idx {
        let joined = raw_lines[idx..].iter().take(3).copied().collect::<Vec<_>>().join(" · ");
        return (sanitize_preview(&joined), true);
    }

    let body_lines: Vec<&str> = raw_lines
        .iter()
        .copied()
        .filter(|l| !l.starts_with('#'))
        .collect();
    let cta = body_lines
        .iter()
        .rev()
        .copied()
        .find(|l| has_prose_question_mark(l) || l.contains('⚖'))
        .or_else(|| {
            body_lines
                .iter()
                .rev()
                .copied()
                .find(|l| l.contains('🧭') || l.contains("✓ Audit:"))
        })
        .or_else(|| body_lines.first().copied())
        .or_else(|| raw_lines.first().copied())
        .unwrap_or("");

    (sanitize_preview(cta), has_question)
}

/// Discovers all `~/.gemini/config/projects/*.json` definitions (`(id, name, workspace_path, is_sidecar)`).
pub fn discover_disk_projects() -> Vec<(String, String, String, bool)> {
    let dir = gemini_home_dir().join("config").join("projects");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(id) = val.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = val.get("name").and_then(Value::as_str).unwrap_or(id).trim().to_string();
        let ws_uri = val
            .pointer("/projectResources/resources/0/gitFolder/folderUri")
            .or_else(|| val.pointer("/projectResources/resources/0/folder/folderUri"))
            .or_else(|| val.pointer("/projectResources/resources/0/folderUri"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let ws_path = if ws_uri.is_empty() { String::new() } else { decode_file_uri(ws_uri) };
        let is_sidecar = val
            .pointer("/sidecar/sidecarId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        out.push((id.to_string(), name, ws_path, is_sidecar));
    }
    out.sort_by_key(|a| a.1.to_ascii_lowercase());
    out
}

/// Paginates `ConversationService/ListConversations` within `antigravity_rpc.rs`'s protected 2 MiB read cap.
pub fn list_ls_conversations_paged(
    ls_addr: &str,
    csrf: &str,
    project_id: Option<&str>,
    include_archived: bool,
    max_pages: usize,
) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    let mut page_token = String::new();
    for _ in 0..max_pages.max(1) {
        let mut body = json!({ "pageSize": 100, "includeArchived": include_archived });
        if let Some(pid) = project_id.filter(|s| !s.is_empty() && *s != "outside-of-project")
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("projectId".to_string(), json!(pid));
        }
        if !page_token.is_empty()
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("pageToken".to_string(), json!(page_token));
        }
        let resp = call_conversation_service(ls_addr, csrf, "ListConversations", &body, 1500)?;
        if let Some(arr) = resp.get("conversations").and_then(Value::as_array) {
            all.extend(arr.iter().cloned());
        }
        let next = resp.get("nextPageToken").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if next.is_empty() {
            break;
        }
        page_token = next;
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::extract_assistant_tail_signal;

    #[test]
    fn ignores_legacy_needs_your_call_none_and_url_query_params() {
        let msg = "• Validation: 24/24 passed on http://127.0.0.1:4320/api/health?project=demo\n\
                   • **Needs Your Call:** None — open or switch to VectorCore on http://127.0.0.1:4320!";
        let (_preview, has_q) = extract_assistant_tail_signal(msg);
        assert!(!has_q, "Needs Your Call: None and URL ?project= must not trigger Waiting on Reply");
    }

    #[test]
    fn whisper_receipt_with_try_next_stays_non_blocking() {
        let msg = "🎯 **Bottom Line:** Wired service probes.\n\n\
                   `✓ Audit:` `11` files (`max 796/850 LOC`) · `+9 [x]` features · `0` drift · `24/24` tests\n\
                   📂 **Hotspots:** [main.rs](file:///workspace/VectorCore/server/src/main.rs#L1-L20)\n\n\
                   🧭 **Try next:** Switch to `SpecGraph` on http://127.0.0.1:4320?project=specgraph to test the pill.";
        let (preview, has_q) = extract_assistant_tail_signal(msg);
        assert!(!has_q);
        assert!(preview.contains("Try next:"));
    }

    #[test]
    fn decode_file_uri_handles_windows_and_posix_paths() {
        assert_eq!(
            super::decode_file_uri("file:///d%3A/work/VectorCore"),
            "D:/work/VectorCore"
        );
        assert_eq!(
            super::decode_file_uri("file:///Users/alice/projects/vector-core"),
            "/Users/alice/projects/vector-core"
        );
    }

    #[test]
    fn separated_needs_your_call_heading_triggers_question_and_joins_options() {
        let msg = "`✓ Audit:` `3` files (`max 412/850 LOC`) · `+2 [~]` features · `0` drift · `14/14` tests\n\n\
                   ---\n\
                   ### ⚖️ Needs Your Call\n\
                   - **Option A (Recommended):** Probe TCP sequentially.\n\
                   - **Option B:** Probe in parallel.";
        let (preview, has_q) = extract_assistant_tail_signal(msg);
        assert!(has_q);
        assert!(preview.contains("Needs Your Call"));
        assert!(preview.contains("Option A"));
    }

    #[test]
    fn parses_todo_lifecycle_badge_and_tag_fallback() {
        let (code, topic) = super::parse_title_parts(
            "🔵 📋[TODO] Build WASM Audit Packs",
            &["status:todo".to_string()],
        );
        assert_eq!(code, "TODO");
        assert_eq!(topic, "Build WASM Audit Packs");
        assert_eq!(super::status_badge_for(&code), "📋[TODO]");

        let (tag_code, tag_topic) =
            super::parse_title_parts("Build WASM Audit Packs", &["status:todo".to_string()]);
        assert_eq!(tag_code, "TODO");
        assert_eq!(tag_topic, "Build WASM Audit Packs");
    }

    #[test]
    fn parses_info_lifecycle_badge_and_tag_fallback() {
        let (code, topic) = super::parse_title_parts(
            "🔴 📎[INFO] API Auth Context",
            &["status:info".to_string()],
        );
        assert_eq!(code, "INFO");
        assert_eq!(topic, "API Auth Context");
        assert_eq!(super::status_badge_for(&code), "📎[INFO]");

        let (tag_code, tag_topic) =
            super::parse_title_parts("API Auth Context", &["status:info".to_string()]);
        assert_eq!(tag_code, "INFO");
        assert_eq!(tag_topic, "API Auth Context");
    }

    #[test]
    fn parses_wait_lifecycle_badge_and_preserves_frozen_topic() {
        let (code, topic) =
            super::parse_title_parts("🔴 ❓[WAIT] Ask Architect & Crow", &[]);
        assert_eq!(code, "WAIT");
        assert_eq!(topic, "Ask Architect & Crow");
        assert_eq!(super::status_badge_for("WAIT"), "❓[WAIT]");
        assert!(!super::topic_changed(
            "🔴 📐[PLAN] Ask Architect & Crow",
            "🔴 ❓[WAIT] Ask Architect & Crow"
        ));

        let (tag_code, tag_topic) =
            super::parse_title_parts("Ask Architect & Crow", &["status:wait".to_string()]);
        assert_eq!(tag_code, "WAIT");
        assert_eq!(tag_topic, "Ask Architect & Crow");
    }

    #[test]
    fn topic_changed_ignores_status_pin_and_color_only_updates() {
        assert!(!super::topic_changed(
            "🔵 📐[PLAN] Filter Rename Tag Status",
            "🔵 ⚡[WORK] Filter Rename Tag Status"
        ));
        assert!(!super::topic_changed(
            "🔵 ⚡[WORK] Filter Rename Tag Status",
            "🔵 📌 ⚡[WORK] Filter Rename Tag Status"
        ));
        assert!(!super::topic_changed(
            "🔵 ⚡[WORK] Filter Rename Tag Status",
            "🟠 ✓[DONE] Filter  Rename   Tag Status"
        ));
        assert!(super::topic_changed(
            "🔵 📐[PLAN] Filter Rename Tag Status",
            "🔵 ⚡[WORK] Different Topic"
        ));
        assert!(super::topic_changed(
            "Improving Rename Tag Logic",
            "🔵 📐[PLAN] Filter Rename Tag Status"
        ));
    }
}
