//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_annotations.rs
//!
//! 1. RESPONSIBILITY:
//!    - Zero-crate textproto parser and incremental `(file_len, mtime_ns)` cache for `~/.gemini/antigravity/annotations/<id>.pbtxt`, plus the deterministic Unread/Read predicate.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `AnnotationReadState`, `ResolvedUnreadState`, `UnreadChatRow`, `AnnotationCache`, `annotations_dir_path`, `parse_annotation_pbtxt`, and `compute_is_unread`.
//!    - Excludes: Cross-correlation with `conversation_summaries.db` and `hud_state.json` emission (`store_hud.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Skip quoted string literals during textproto lexing so chat titles containing `marked_as_unread:true` or `last_user_view_time:{...}` never false-trigger.
//!    - Keep `marked_as_unread == true` dominant over simultaneous `last_user_view_time` bumps, and never write to `~/.gemini/antigravity/annotations/`.
//! 4. DATA & MUTABILITY:
//!    - Holds `HashMap<String, CachedAnnotationEntry>` behind `Arc<Mutex<...>>`, re-reading only `.pbtxt` files whose `(file_len, mtime_ns)` changed.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and textproto title-injection + incremental cache unit tests.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::agy_radar_parse::gemini_home_dir;

pub const UNREAD_DELTA_THRESHOLD_NS: i64 = 500_000_000; // 0.5 seconds

pub fn annotations_dir_path() -> PathBuf {
    if let Ok(app_dir) = env::var("ANTIGRAVITY_APP_DATA_DIR")
        && !app_dir.trim().is_empty()
    {
        return PathBuf::from(app_dir).join("annotations");
    }
    gemini_home_dir().join("antigravity").join("annotations")
}

/// Parsed read/unread and archive fields extracted from a single `<conversation_id>.pbtxt` file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnnotationReadState {
    pub file_exists: bool,
    pub last_user_view_time_ms: Option<i64>,
    pub last_user_view_time_ns: Option<i64>,
    pub marked_as_unread: bool,
    pub archived: bool,
    pub is_wait_tagged: bool,
    pub is_passive_or_done: bool,
}

/// Resolved unread state for a conversation after correlating `.pbtxt` with `conversation_summaries.db`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResolvedUnreadState {
    pub is_unread: bool,
    pub marked_as_unread: bool,
    pub is_waiting: bool,
    pub last_user_view_time_ms: Option<i64>,
    pub last_modified_time_ms: Option<i64>,
    pub archived: bool,
}

/// Slim unread conversation row emitted on `GET /api/cockpit/hud` so chats outside the active
/// `10m`/`1h`/`4h` window (e.g. manually marked unread) remain visible to `agy-hud` and `AgyCrow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadChatRow {
    pub conversation_id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub spine_hex: String,
    pub label: String,
    #[serde(default)]
    pub is_unread: bool,
    #[serde(default)]
    pub marked_as_unread: bool,
    #[serde(default)]
    pub is_waiting: bool,
    #[serde(default)]
    pub last_user_view_time_ms: Option<i64>,
    #[serde(default)]
    pub last_modified_time_ms: Option<i64>,
    #[serde(default)]
    pub is_running: bool,
}

/// Exact verified Antigravity unread predicate:
/// `is_unread = marked_as_unread || (status == "CASCADE_RUN_STATUS_IDLE" && (last_modified_time_s - last_user_view_time_s) > 0.5)`
pub fn compute_is_unread(
    marked_as_unread: bool,
    raw_status: &str,
    last_modified_ns: Option<i64>,
    last_user_view_time_ns: Option<i64>,
) -> bool {
    if marked_as_unread {
        return true;
    }
    if raw_status != "CASCADE_RUN_STATUS_IDLE" {
        return false;
    }
    match (last_modified_ns, last_user_view_time_ns) {
        (Some(lmt), Some(view)) => lmt.saturating_sub(view) > UNREAD_DELTA_THRESHOLD_NS,
        _ => false,
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            _ => break,
        }
    }
    i
}

fn parse_quoted_string(bytes: &[u8], start: usize) -> (Option<String>, usize) {
    let i = skip_ws_and_comments(bytes, start);
    if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
        return (None, skip_unknown_value(bytes, i));
    }
    let quote = bytes[i];
    let mut j = i + 1;
    let mut out = Vec::new();
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'\\' && j + 1 < bytes.len() {
            let esc = bytes[j + 1];
            match esc {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                other => out.push(other),
            }
            j += 2;
            continue;
        }
        if b == quote {
            return (Some(String::from_utf8_lossy(&out).into_owned()), j + 1);
        }
        out.push(b);
        j += 1;
    }
    (None, bytes.len())
}

fn skip_quoted(bytes: &[u8], mut i: usize) -> usize {
    let quote = bytes[i];
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_message_block(bytes: &[u8], mut i: usize) -> usize {
    let mut depth = 1usize;
    i += 1; // consume '{'
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => i = skip_quoted(bytes, i),
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    i
}

fn read_ident(bytes: &[u8], start: usize) -> (&str, usize) {
    let mut end = start;
    while end < bytes.len() && is_ident_byte(bytes[end]) {
        end += 1;
    }
    let s = std::str::from_utf8(&bytes[start..end]).unwrap_or("");
    (s, end)
}

fn parse_bool_value(bytes: &[u8], start: usize) -> (Option<bool>, usize) {
    let i = skip_ws_and_comments(bytes, start);
    if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
        return (None, skip_quoted(bytes, i));
    }
    let (tok, next) = read_ident(bytes, i);
    match tok {
        "true" | "1" => (Some(true), next),
        "false" | "0" => (Some(false), next),
        _ => (None, next.max(i.saturating_add(1))),
    }
}

fn parse_i64_value(bytes: &[u8], start: usize) -> (Option<i64>, usize) {
    let i = skip_ws_and_comments(bytes, start);
    let mut end = i;
    if end < bytes.len() && (bytes[end] == b'-' || bytes[end] == b'+') {
        end += 1;
    }
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == i {
        return (None, skip_unknown_value(bytes, i));
    }
    let parsed = std::str::from_utf8(&bytes[i..end])
        .ok()
        .and_then(|s| s.parse::<i64>().ok());
    (parsed, end)
}

fn skip_unknown_value(bytes: &[u8], start: usize) -> usize {
    let i = skip_ws_and_comments(bytes, start);
    if i >= bytes.len() {
        return i;
    }
    match bytes[i] {
        b'"' | b'\'' => skip_quoted(bytes, i),
        b'{' => skip_message_block(bytes, i),
        _ => {
            let mut end = i;
            while end < bytes.len() && !matches!(bytes[end], b' ' | b'\t' | b'\r' | b'\n' | b',' | b';' | b'}') {
                end += 1;
            }
            end.max(i.saturating_add(1))
        }
    }
}

fn parse_timestamp_block(bytes: &[u8], open_brace_idx: usize) -> (Option<i64>, Option<i64>, usize) {
    let mut i = open_brace_idx + 1;
    let mut seconds: Option<i64> = None;
    let mut nanos: i64 = 0;

    while i < bytes.len() {
        i = skip_ws_and_comments(bytes, i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'}' {
            i += 1;
            break;
        }
        if bytes[i] == b',' || bytes[i] == b';' {
            i += 1;
            continue;
        }
        let (key, after_key) = read_ident(bytes, i);
        if key.is_empty() {
            i += 1;
            continue;
        }
        let mut j = skip_ws_and_comments(bytes, after_key);
        if j < bytes.len() && bytes[j] == b':' {
            j += 1;
        }
        match key {
            "seconds" => {
                let (v, next) = parse_i64_value(bytes, j);
                if v.is_some() {
                    seconds = v;
                }
                i = next;
            }
            "nanos" => {
                let (v, next) = parse_i64_value(bytes, j);
                if let Some(n) = v {
                    nanos = n.clamp(0, 999_999_999);
                }
                i = next;
            }
            _ => {
                i = skip_unknown_value(bytes, j);
            }
        }
    }

    let Some(secs) = seconds else {
        return (None, None, i);
    };
    let ns = secs.checked_mul(1_000_000_000).and_then(|s| s.checked_add(nanos));
    let ms = secs
        .checked_mul(1_000)
        .and_then(|s| s.checked_add(nanos / 1_000_000));
    (ms, ns, i)
}

/// Parses Antigravity plain-text protobuf annotation files (`~/.gemini/antigravity/annotations/<id>.pbtxt`).
/// Sets `file_exists = true` only when at least one valid textproto field key is present (ignoring empty or NUL-corrupted files).
pub fn parse_annotation_pbtxt(raw: &str) -> AnnotationReadState {
    let bytes = raw.as_bytes();
    let mut state = AnnotationReadState::default();
    let mut i = 0usize;

    while i < bytes.len() {
        i = skip_ws_and_comments(bytes, i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b',' || bytes[i] == b';' {
            i += 1;
            continue;
        }
        let (key, after_key) = read_ident(bytes, i);
        if key.is_empty() {
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                i = skip_quoted(bytes, i);
            } else if bytes[i] == b'{' {
                i = skip_message_block(bytes, i);
            } else {
                i += 1;
            }
            continue;
        }
        let mut j = skip_ws_and_comments(bytes, after_key);
        let has_colon = j < bytes.len() && bytes[j] == b':';
        if has_colon {
            state.file_exists = true;
            j += 1;
        }
        j = skip_ws_and_comments(bytes, j);
        if j < bytes.len() && bytes[j] == b'{' {
            state.file_exists = true;
        }

        match key {
            "last_user_view_time" if j < bytes.len() && bytes[j] == b'{' => {
                let (ms, ns, next) = parse_timestamp_block(bytes, j);
                state.last_user_view_time_ms = ms;
                state.last_user_view_time_ns = ns;
                i = next;
            }
            "marked_as_unread" if has_colon => {
                let (val, next) = parse_bool_value(bytes, j);
                if let Some(b) = val {
                    state.marked_as_unread = b;
                }
                i = next;
            }
            "archived" if has_colon => {
                let (val, next) = parse_bool_value(bytes, j);
                if let Some(b) = val {
                    state.archived = b;
                }
                i = next;
            }
            "title" if has_colon => {
                let (val, next) = parse_quoted_string(bytes, j);
                if let Some(t) = val {
                    if t.contains("[WAIT]") {
                        state.is_wait_tagged = true;
                    }
                    if ["[DONE]", "[HOLD]", "[TODO]", "[INFO]"]
                        .iter()
                        .any(|b| t.contains(b))
                    {
                        state.is_passive_or_done = true;
                    }
                }
                i = next;
            }
            "tags" if has_colon => {
                let (val, next) = parse_quoted_string(bytes, j);
                if let Some(tag) = val {
                    if tag == "status:wait" {
                        state.is_wait_tagged = true;
                    } else if matches!(
                        tag.as_str(),
                        "status:done" | "status:closed" | "status:hold" | "status:todo" | "status:info"
                    ) {
                        state.is_passive_or_done = true;
                    }
                }
                i = next;
            }
            _ => {
                i = skip_unknown_value(bytes, j);
            }
        }
    }
    state
}

fn file_sig(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime_ns))
}

#[derive(Default)]
struct CachedAnnotationEntry {
    file_len: u64,
    mtime_ns: u128,
    state: AnnotationReadState,
}

/// Thread-safe `(file_len, mtime_ns)` cache over `~/.gemini/antigravity/annotations/*.pbtxt`.
/// Repeated reads stay sub-millisecond and only changed files are re-read from disk.
#[derive(Clone, Default)]
pub struct AnnotationCache {
    inner: Arc<Mutex<HashMap<String, CachedAnnotationEntry>>>,
}

impl AnnotationCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn refresh_single_locked(
        map: &mut HashMap<String, CachedAnnotationEntry>,
        dir: &Path,
        conv_id: &str,
    ) -> AnnotationReadState {
        let path = dir.join(format!("{conv_id}.pbtxt"));
        let Some((len, mtime_ns)) = file_sig(&path) else {
            map.remove(conv_id);
            return AnnotationReadState::default();
        };
        if let Some(existing) = map.get(conv_id)
            && existing.file_len == len
            && existing.mtime_ns == mtime_ns
        {
            return existing.state;
        }
        let state = fs::read_to_string(&path)
            .map(|txt| parse_annotation_pbtxt(&txt))
            .unwrap_or_default();
        map.insert(
            conv_id.to_string(),
            CachedAnnotationEntry {
                file_len: len,
                mtime_ns,
                state,
            },
        );
        state
    }

    /// Reads one conversation's annotation state using `(len, mtime_ns)` validation.
    pub fn get_for_id(&self, dir: &Path, conv_id: &str) -> AnnotationReadState {
        let Ok(mut map) = self.inner.lock() else {
            return AnnotationReadState::default();
        };
        Self::refresh_single_locked(&mut map, dir, conv_id)
    }

    /// Incrementally updates only the specified conversation IDs (called on targeted `ReadDirectoryChangesW` hits).
    pub fn refresh_dirty(&self, dir: &Path, dirty_ids: &[String]) {
        if dirty_ids.is_empty() {
            return;
        }
        let Ok(mut map) = self.inner.lock() else {
            return;
        };
        for cid in dirty_ids {
            let trimmed = cid.trim();
            if !trimmed.is_empty() {
                Self::refresh_single_locked(&mut map, dir, trimmed);
            }
        }
    }

    /// Scans the directory once, re-parsing only `.pbtxt` files whose `(len, mtime_ns)` changed and pruning deleted entries.
    pub fn refresh_all_dir(&self, dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut seen: HashSet<String> = HashSet::new();
        let Ok(mut map) = self.inner.lock() else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("pbtxt") {
                continue;
            }
            let Some(cid) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let len = meta.len();
            seen.insert(cid.to_string());

            let unchanged = map
                .get(cid)
                .is_some_and(|e| e.file_len == len && e.mtime_ns == mtime_ns);
            if !unchanged {
                let state = fs::read_to_string(&path)
                    .map(|txt| parse_annotation_pbtxt(&txt))
                    .unwrap_or_default();
                map.insert(
                    cid.to_string(),
                    CachedAnnotationEntry {
                        file_len: len,
                        mtime_ns,
                        state,
                    },
                );
            }
        }
        map.retain(|cid, _| seen.contains(cid));
    }

    /// Returns a cloned snapshot of all cached annotations without touching disk.
    pub fn snapshot_map(&self) -> HashMap<String, AnnotationReadState> {
        let Ok(map) = self.inner.lock() else {
            return HashMap::new();
        };
        map.iter().map(|(k, v)| (k.clone(), v.state)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agy_radar_parse::parse_rfc3339_ns;

    #[test]
    fn parses_real_pbtxt_with_double_spaces_and_ignores_unrelated_timestamps() {
        let raw = r#"title:"🔴 💬[CHAT] Find Neogestion Doc"  tags:"status:chat"  archival_status_timestamp:{seconds:1798050179  nanos:296037000}  last_user_view_time:{seconds:1798559081  nanos:698000000}  marked_as_unread:true"#;
        let st = parse_annotation_pbtxt(raw);
        assert!(st.marked_as_unread);
        assert!(!st.archived);
        assert_eq!(st.last_user_view_time_ms, Some(1_798_559_081_698));
        assert_eq!(st.last_user_view_time_ns, Some(1_798_559_081_698_000_000));
    }

    #[test]
    fn parses_archived_and_missing_nanos_and_ignores_title_injection() {
        let raw = r#"title:"Debug marked_as_unread:true last_user_view_time:{seconds:1}"  archived:true  last_user_view_time:{seconds:1798559266}  marked_as_unread:false"#;
        let st = parse_annotation_pbtxt(raw);
        assert!(!st.marked_as_unread);
        assert!(st.archived);
        assert_eq!(st.last_user_view_time_ms, Some(1_798_559_266_000));
        assert_eq!(st.last_user_view_time_ns, Some(1_798_559_266_000_000_000));

        let injected_only = r#"title:"Fix marked_as_unread:true bug"  tags:"status:work""#;
        let st2 = parse_annotation_pbtxt(injected_only);
        assert!(!st2.marked_as_unread);
        assert!(!st2.is_wait_tagged);
        assert!(!st2.is_passive_or_done);
        assert_eq!(st2.last_user_view_time_ms, None);

        let wait_raw = r#"title:"🔴 ❓[WAIT] Ask Architect"  tags:"status:wait"  tags:"wait_from:plan""#;
        let st3 = parse_annotation_pbtxt(wait_raw);
        assert!(st3.is_wait_tagged);
        assert!(!st3.is_passive_or_done);
        assert!(!st3.marked_as_unread);

        let title_only_wait = r#"title:"Fix marked_as_unread:true [WAIT]""#;
        let st4 = parse_annotation_pbtxt(title_only_wait);
        assert!(st4.is_wait_tagged);
        assert!(!st4.marked_as_unread);

        let done_tag = r#"title:"Shipped"  tags:"status:done""#;
        let st5 = parse_annotation_pbtxt(done_tag);
        assert!(st5.is_passive_or_done);
        assert!(!st5.is_wait_tagged);
    }

    #[test]
    fn marked_as_unread_wins_even_when_view_time_bumps_to_now_simultaneously() {
        // Verified live edge case: clicking "Mark as unread" writes last_user_view_time = now
        // in the same write as marked_as_unread:true.
        let lmt_ns = parse_rfc3339_ns("2026-12-29 15:05:50.2168026+00:00").unwrap();
        let bumped_view_ns = lmt_ns + 3_000_000_000_000; // +50 minutes later!
        assert!(compute_is_unread(
            true,
            "CASCADE_RUN_STATUS_IDLE",
            Some(lmt_ns),
            Some(bumped_view_ns)
        ));
        // Even while running, explicit manual marked_as_unread stays true until cleared.
        assert!(compute_is_unread(
            true,
            "CASCADE_RUN_STATUS_RUNNING",
            Some(lmt_ns),
            Some(bumped_view_ns)
        ));
        // Focusing the chat clears marked_as_unread -> immediately read!
        assert!(!compute_is_unread(
            false,
            "CASCADE_RUN_STATUS_IDLE",
            Some(lmt_ns),
            Some(bumped_view_ns)
        ));
    }

    #[test]
    fn idle_delta_threshold_and_running_and_missing_view_time_semantics() {
        let view_ns = 1_798_559_604_206_000_000i64;
        // Exactly 500ms -> NOT unread (> 0.5s strictly)
        assert!(!compute_is_unread(
            false,
            "CASCADE_RUN_STATUS_IDLE",
            Some(view_ns + 500_000_000),
            Some(view_ns)
        ));
        // 500.0001ms -> UNREAD!
        assert!(compute_is_unread(
            false,
            "CASCADE_RUN_STATUS_IDLE",
            Some(view_ns + 500_000_001),
            Some(view_ns)
        ));
        // RUNNING with older view_time -> NOT unread until turn finishes
        assert!(!compute_is_unread(
            false,
            "CASCADE_RUN_STATUS_RUNNING",
            Some(view_ns + 90_000_000_000),
            Some(view_ns)
        ));
        // Missing view watermark without .pbtxt -> NOT unread (avoids CLI/pre-annotations false positives)
        assert!(!compute_is_unread(
            false,
            "CASCADE_RUN_STATUS_IDLE",
            Some(view_ns),
            None
        ));
        // Never-opened UI / scheduled chat (.pbtxt exists without last_user_view_time -> effective view 0) -> UNREAD once idle!
        let never_opened = parse_annotation_pbtxt(r#"title:"🔴 ✓[DONE] Nightly Focus & Wins"  tags:"status:done""#);
        assert!(never_opened.file_exists);
        assert_eq!(never_opened.last_user_view_time_ns, None);
        let eff_view = never_opened.last_user_view_time_ns.or_else(|| never_opened.file_exists.then_some(0));
        assert!(compute_is_unread(
            false,
            "CASCADE_RUN_STATUS_IDLE",
            Some(view_ns),
            eff_view
        ));
        // NUL-corrupted or empty .pbtxt files do NOT set file_exists=true
        let nul_corrupted = parse_annotation_pbtxt("\0\0\0\0\0\0\0\0");
        assert!(!nul_corrupted.file_exists);
        assert!(!parse_annotation_pbtxt("   \n  ").file_exists);
    }

    #[test]
    fn cache_tracks_create_modify_and_delete_incrementally() {
        let dir = env::temp_dir().join(format!("agy_ann_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cache = AnnotationCache::new();
        let file = dir.join("chat-1.pbtxt");
        fs::write(
            &file,
            r#"title:"A"  last_user_view_time:{seconds:100  nanos:250000000}  marked_as_unread:true"#,
        )
        .unwrap();

        cache.refresh_all_dir(&dir);
        let s1 = cache.get_for_id(&dir, "chat-1");
        assert!(s1.marked_as_unread);
        assert_eq!(s1.last_user_view_time_ms, Some(100_250));

        // Update content with distinct length so cache invalidates reliably even on coarse FS clocks.
        fs::write(
            &file,
            r#"title:"A"  last_user_view_time:{seconds:200  nanos:500000000}  marked_as_unread:false"#,
        )
        .unwrap();
        cache.refresh_dirty(&dir, &["chat-1".to_string()]);
        let s2 = cache.get_for_id(&dir, "chat-1");
        assert!(!s2.marked_as_unread);
        assert_eq!(s2.last_user_view_time_ms, Some(200_500));

        fs::remove_file(&file).unwrap();
        cache.refresh_dirty(&dir, &["chat-1".to_string()]);
        assert_eq!(cache.get_for_id(&dir, "chat-1"), AnnotationReadState::default());

        let _ = fs::remove_dir_all(&dir);
    }
}
