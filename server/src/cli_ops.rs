//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/cli_ops.rs
//!
//! 1. RESPONSIBILITY:
//!    - Native cross-platform CLI submodes for `agy-cockpit-server`: `--daemon` detached launcher, `--hook` (`< 5 ms` fail-open Antigravity lifecycle hook), `title` (`set_chat_status` CLI), `--install`, and `--doctor`.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `run_daemon_launch`, `run_hook_mode`, `run_title_cli`, `run_install`, `run_doctor`, and bounded `256 KiB` `append_hook_log`.
//!    - Excludes: Long-running Tokio HTTP/SSE server loop (`main.rs`) and shadow binary FNV-1a rebuild watcher (`hotswap.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Always exit `0` from `--hook` (fail open) and emit `{"decision":"allow"}` on `Stop` events; launch `--daemon` ONLY when port `:4320` is genuinely unreachable (never on `401`/`500` HTTP statuses).
//!    - Never log `auth.token`, `ANTIGRAVITY_CSRF_TOKEN`, or user prompt content to `hook.log`.
//! 4. DATA & MUTABILITY:
//!    - Reads `~/.agy-cockpit/auth.token`, rotates `hook.log` at `256 KiB` (`hook.log.old`), and stages binaries/plugins during `--install`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `401` classification + `hook.log` rotation unit tests.

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::hotswap::{HUD_BIN_NAME, SERVER_BIN_NAME, agy_cockpit_bin_dir, is_port_reachable, stage_hud_if_available, stage_to_shadow};
use crate::store::{CockpitStore, default_cockpit_db_path, load_or_create_auth_token};

fn agy_data_dir() -> PathBuf {
    default_cockpit_db_path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| {
            env::var_os("USERPROFILE")
                .or_else(|| env::var_os("HOME"))
                .map(|h| PathBuf::from(h).join(".agy-cockpit"))
                .unwrap_or_else(|| PathBuf::from(".agy-cockpit"))
        })
}

fn gemini_plugin_dest_dir() -> PathBuf {
    if let Ok(g) = env::var("ANTIGRAVITY_GEMINI_DIR")
        && !g.trim().is_empty()
    {
        return PathBuf::from(g).join("config").join("plugins").join("agy-cockpit");
    }
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(|h| {
            PathBuf::from(h)
                .join(".gemini")
                .join("config")
                .join("plugins")
                .join("agy-cockpit")
        })
        .unwrap_or_else(|| PathBuf::from(".gemini/config/plugins/agy-cockpit"))
}

fn load_auth_token_if_present(data_dir: &Path) -> String {
    fs::read_to_string(data_dir.join("auth.token"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

const HOOK_LOG_MAX_BYTES: u64 = 256 * 1024;
static LAST_HOOK_LOG_WARN_SEC: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, PartialEq, Eq)]
enum HookPostError {
    Unreachable(String),
    HttpStatus(u16, String),
    Transport(String),
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn parse_http_status_code(status_line: &str) -> u16 {
    status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0)
}

fn should_launch_daemon_on_error(err: &HookPostError, port_reachable: bool) -> bool {
    if port_reachable {
        return false;
    }
    matches!(err, HookPostError::Unreachable(_))
}

/// Appends one sanitized diagnostic line to `<data_dir>/hook.log`, rotating at `256 KiB`.
/// Never log auth tokens, CSRF tokens, or user prompt content.
pub fn append_hook_log(data_dir: &Path, message: &str) {
    let _ = fs::create_dir_all(data_dir);
    let log_path = data_dir.join("hook.log");
    if let Ok(meta) = fs::metadata(&log_path)
        && meta.len() >= HOOK_LOG_MAX_BYTES
    {
        let old_path = data_dir.join("hook.log.old");
        let _ = fs::remove_file(&old_path);
        let _ = fs::rename(&log_path, &old_path);
    }
    let clean: String = message
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .take(512)
        .collect();
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(file, "[{}] [pid={}] {clean}", now_epoch_secs(), std::process::id());
    }
}

fn append_hook_log_rate_limited(data_dir: &Path, message: &str) {
    let now = now_epoch_secs();
    let last = LAST_HOOK_LOG_WARN_SEC.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 5
        && LAST_HOOK_LOG_WARN_SEC
            .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        append_hook_log(data_dir, message);
    }
}

fn http_post_json(
    port: u16,
    path: &str,
    token: &str,
    body: &[u8],
    timeout_ms: u64,
) -> Result<String, HookPostError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms.min(500)))
        .map_err(|e| HookPostError::Unreachable(e.to_string()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(timeout_ms)));
    let auth_hdr = if token.is_empty() {
        String::new()
    } else {
        format!("X-Agy-Token: {token}\r\n")
    };
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{auth_hdr}Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .map_err(|e| HookPostError::Transport(e.to_string()))?;
    let mut raw = Vec::new();
    let _ = stream.take(128 * 1024).read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| HookPostError::Transport("malformed HTTP response".to_string()))?;
    let status = String::from_utf8_lossy(&raw[..split])
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let code = parse_http_status_code(&status);
    if code != 200 {
        return Err(HookPostError::HttpStatus(code, status));
    }
    Ok(String::from_utf8_lossy(&raw[split + 4..]).trim().to_string())
}

fn http_get_health(port: u16) -> Result<String, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(400))
        .map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
    let head = format!("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let _ = stream.take(16 * 1024).read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response".to_string())?;
    let headers = String::from_utf8_lossy(&raw[..split]);
    if !headers.lines().next().unwrap_or("").contains(" 200 ") {
        return Err(headers.lines().next().unwrap_or("non-200").to_string());
    }
    Ok(String::from_utf8_lossy(&raw[split + 4..]).trim().to_string())
}

/// Spawns `~/.agy-cockpit/bin/agy-cockpit-server` detached with zero console window.
pub fn run_daemon_launch(port: u16, db_path: Option<&Path>) -> i32 {
    if is_port_reachable(port) {
        return 0;
    }
    let shadow_dir = agy_cockpit_bin_dir();
    let exe_to_run = match env::current_exe() {
        Ok(cur) => stage_to_shadow(&cur, &shadow_dir, SERVER_BIN_NAME).unwrap_or(cur),
        Err(_) => {
            let p = shadow_dir.join(SERVER_BIN_NAME);
            if p.is_file() { p } else { return 1; }
        }
    };
    let data_dir = agy_data_dir();
    let _ = fs::create_dir_all(&data_dir);

    let mut cmd = Command::new(&exe_to_run);
    cmd.current_dir(&data_dir)
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(db) = db_path {
        cmd.arg("--db").arg(db);
    }
    crate::platform::configure_detached_command(&mut cmd);
    if cmd.spawn().is_ok() { 0 } else { 1 }
}

/// Fast `< 5 ms` native Antigravity lifecycle hook receiver (`SessionStart` / `PostToolUse` / `Stop`).
pub fn run_hook_mode(port: u16) -> i32 {
    let mut raw = String::new();
    let _ = io::stdin().take(256 * 1024).read_to_string(&mut raw);
    let mut event_name = String::new();

    if let Ok(in_obj) = serde_json::from_str::<Value>(raw.trim()) {
        event_name = in_obj
            .get("hookEventName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if event_name == "PreInvocation"
            && in_obj
                .get("invocationNum")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                > 0
        {
            print!("{{}}");
            let _ = io::stdout().flush();
            return 0;
        }
        let conv_id = in_obj
            .get("conversationId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| env::var("ANTIGRAVITY_CONVERSATION_ID").ok())
            .unwrap_or_default();
        let ws_paths: Vec<String> = in_obj
            .get("workspacePaths")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let cwd_val = in_obj.get("cwd").and_then(Value::as_str).unwrap_or("");
        let edited_path = in_obj
            .pointer("/toolCall/args/Path")
            .and_then(Value::as_str)
            .unwrap_or("");

        let payload = json!({
            "event": event_name,
            "conversation_id": conv_id,
            "workspace_paths": ws_paths,
            "cwd": cwd_val,
            "edited_path": edited_path,
            "ls_address": env::var("ANTIGRAVITY_LS_ADDRESS").unwrap_or_default(),
            "csrf_token": env::var("ANTIGRAVITY_CSRF_TOKEN").unwrap_or_default(),
            "agy_project_id": env::var("ANTIGRAVITY_PROJECT_ID").unwrap_or_default(),
        });
        let body = serde_json::to_vec(&payload).unwrap_or_default();
        let data_dir = agy_data_dir();
        let tok = load_auth_token_if_present(&data_dir);
        let tok_present = !tok.is_empty();

        if let Err(err) = http_post_json(port, "/api/bridge/hook", &tok, &body, 400) {
            let reachable = is_port_reachable(port);
            if should_launch_daemon_on_error(&err, reachable) {
                append_hook_log(
                    &data_dir,
                    &format!("hook event={event_name} port={port} unreachable ({err:?}); launching daemon"),
                );
                let rc = run_daemon_launch(port, None);
                if rc != 0 {
                    append_hook_log(
                        &data_dir,
                        &format!("hook event={event_name} port={port} daemon launch failed rc={rc}"),
                    );
                } else {
                    let mut delivered = false;
                    for _ in 0..8 {
                        std::thread::sleep(Duration::from_millis(120));
                        if is_port_reachable(port) {
                            let fresh_tok = load_auth_token_if_present(&data_dir);
                            match http_post_json(port, "/api/bridge/hook", &fresh_tok, &body, 500) {
                                Ok(_) => delivered = true,
                                Err(retry_err) => append_hook_log(
                                    &data_dir,
                                    &format!("hook event={event_name} port={port} post-launch retry failed ({retry_err:?})"),
                                ),
                            }
                            break;
                        }
                    }
                    if !delivered {
                        append_hook_log(
                            &data_dir,
                            &format!("hook event={event_name} port={port} daemon not reachable after launch wait"),
                        );
                    }
                }
            } else {
                append_hook_log_rate_limited(
                    &data_dir,
                    &format!("hook event={event_name} port={port} rejected/error ({err:?}) reachable={reachable} token_present={tok_present}; NOT spawning daemon"),
                );
            }
        }
    }

    if event_name == "Stop" {
        print!("{{\"decision\":\"allow\"}}");
    } else {
        print!("{{}}");
    }
    let _ = io::stdout().flush();
    0
}

/// CLI `title` command wrapping `CockpitStore::set_chat_lifecycle_title`.
pub fn run_title_cli(args: &[String], port: u16, db_path: Option<PathBuf>) -> i32 {
    let mut conv_id = env::var("ANTIGRAVITY_CONVERSATION_ID").unwrap_or_default();
    let mut status = String::new();
    let mut topic = String::new();
    let mut keep: Option<bool> = None;
    let mut no_archive = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--conversation-id" | "--id" if i + 1 < args.len() => {
                conv_id = args[i + 1].clone();
                i += 1;
            }
            "--status" if i + 1 < args.len() => {
                status = args[i + 1].clone();
                i += 1;
            }
            "--topic" if i + 1 < args.len() => {
                topic = args[i + 1].clone();
                i += 1;
            }
            "--keep" => keep = Some(true),
            "--unkeep" => keep = Some(false),
            "--no-archive" => no_archive = true,
            _ => {}
        }
        i += 1;
    }

    if status.trim().is_empty() {
        eprintln!("Usage: agy-cockpit-server title --status <work|plan|wait|chat|todo|hold|info|done|closed> [--topic \"...\"] [--conversation-id <id>] [--keep|--unkeep] [--no-archive]");
        return 2;
    }
    let resolved_db = db_path.unwrap_or_else(default_cockpit_db_path);
    let store = match CockpitStore::init(resolved_db, port) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error initializing store: {e}");
            return 1;
        }
    };
    match store.set_chat_lifecycle_title(crate::agy_hygiene::SetChatStatusRequest {
        conversation_id: conv_id,
        status,
        topic,
        keep,
        no_archive,
    }) {
        Ok(val) => {
            let prev = val.get("prev_title").and_then(Value::as_str).unwrap_or("");
            let next = val.get("title").and_then(Value::as_str).unwrap_or("");
            let renamed = val
                .get("renamed")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| crate::agy_radar_parse::topic_changed(prev, next));
            if renamed {
                println!("RENAMED {prev} -> {next}");
            } else {
                println!("OK {next}");
            }
            0
        }
        Err(e) => {
            eprintln!("title error: {e}");
            1
        }
    }
}

fn find_repo_root() -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe() {
        // target/release/agy-cockpit-server.exe -> repo root is 2 parents up
        for anc in exe.ancestors().skip(1).take(4) {
            if anc.join("plugin").join("plugin.json").is_file() {
                return Some(anc.to_path_buf());
            }
        }
    }
    if let Ok(cwd) = env::current_dir()
        && cwd.join("plugin").join("plugin.json").is_file()
    {
        return Some(cwd);
    }
    let manifest_parent = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?;
    if manifest_parent.join("plugin").join("plugin.json").is_file() {
        return Some(manifest_parent.to_path_buf());
    }
    None
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("create {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &target)?;
        } else {
            fs::copy(&p, &target).map_err(|e| format!("copy {} -> {}: {e}", p.display(), target.display()))?;
        }
    }
    Ok(())
}

/// One-command local installer: stages shadow binaries, icon, Antigravity plugin, starter `TODOS.md`, and starts daemon.
pub fn run_install(port: u16, db_path: Option<PathBuf>) -> i32 {
    let shadow_dir = agy_cockpit_bin_dir();
    let data_dir = db_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(agy_data_dir);
    let _ = fs::create_dir_all(&data_dir);

    println!("Installing AgyCockpit into {}", data_dir.display());

    // 1. Stage server + HUD binaries
    if let Ok(cur) = env::current_exe() {
        match stage_to_shadow(&cur, &shadow_dir, SERVER_BIN_NAME) {
            Ok(p) => println!("  [OK] Staged server binary: {}", p.display()),
            Err(e) => {
                eprintln!("  [ERR] Failed staging server binary: {e}");
                return 1;
            }
        }
    }
    if let Some(hud) = stage_hud_if_available(&shadow_dir) {
        println!("  [OK] Staged HUD binary: {}", hud.display());
    } else {
        println!("  [WARN] HUD binary ({HUD_BIN_NAME}) not found next to server; build workspace release to enable Desktop HUD.");
    }

    // 2. Stage favicon & plugin
    if let Some(repo) = find_repo_root() {
        let ico_src = repo.join("assets").join("favicon.ico");
        if ico_src.is_file() {
            let ico_dst = data_dir.join("favicon.ico");
            if fs::copy(&ico_src, &ico_dst).is_ok() {
                println!("  [OK] Staged icon: {}", ico_dst.display());
            }
        }
        let plugin_src = repo.join("plugin");
        let plugin_dst = gemini_plugin_dest_dir();
        if let Err(e) = copy_dir_recursive(&plugin_src, &plugin_dst) {
            eprintln!("  [ERR] Failed copying plugin: {e}");
            return 1;
        }
        if port != crate::DEFAULT_PORT {
            let mcp_cfg = plugin_dst.join("mcp_config.json");
            let updated = serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "agy-cockpit": {
                        "url": format!("http://127.0.0.1:{port}/mcp")
                    }
                }
            }))
            .unwrap_or_default();
            let _ = fs::write(&mcp_cfg, updated.as_bytes());
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let sh_hook = plugin_dst.join("hooks").join("agy_cockpit_hook.sh");
            if let Ok(meta) = fs::metadata(&sh_hook) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(&sh_hook, perms);
            }
            let hooks_cfg = plugin_dst.join("hooks.json");
            let posix_hooks = serde_json::to_string_pretty(&json!({
                "agy-cockpit-lifecycle-and-autostart": {
                    "enabled": true,
                    "SessionStart": [{ "type": "command", "command": "sh ./hooks/agy_cockpit_hook.sh", "timeout": 4 }],
                    "PreInvocation": [{ "type": "command", "command": "sh ./hooks/agy_cockpit_hook.sh", "timeout": 4 }],
                    "PostToolUse": [{
                        "matcher": "edit_file|write_file",
                        "hooks": [{ "type": "command", "command": "sh ./hooks/agy_cockpit_hook.sh", "timeout": 4 }]
                    }],
                    "Stop": [{ "type": "command", "command": "sh ./hooks/agy_cockpit_hook.sh", "timeout": 4 }]
                }
            }))
            .unwrap_or_default();
            let _ = fs::write(&hooks_cfg, posix_hooks.as_bytes());
        }
        println!("  [OK] Installed Antigravity plugin: {}", plugin_dst.display());
    } else {
        println!("  [WARN] Repo plugin/ directory not found; copy plugin/ manually into ~/.gemini/config/plugins/agy-cockpit/.");
    }

    // 3. Initialize DB, auth.token, persisted port.cfg, starter TODOS.md, and default HUD ON only on fresh installs.
    let resolved_db = db_path.unwrap_or_else(default_cockpit_db_path);
    let _ = fs::write(data_dir.join("port.cfg"), port.to_string().as_bytes());
    let _ = load_or_create_auth_token(&data_dir);
    match CockpitStore::init(resolved_db.clone(), port) {
        Ok(store) => {
            if let Ok(focus) = store.get_cockpit_focus_state() {
                println!("  [OK] TODOS.md ready: {}", focus.todos_path);
            }
            if let Ok(conn) = store.open_local_conn() {
                let _ = conn.execute(
                    "INSERT OR IGNORE INTO cockpit_prefs (key, val) VALUES ('hud_enabled', '1')",
                    [],
                );
            }
        }
        Err(e) => {
            eprintln!("  [ERR] Failed initializing cockpit.db: {e}");
            return 1;
        }
    }

    // 4. Launch detached daemon
    let rc = run_daemon_launch(port, Some(&resolved_db));
    if rc == 0 {
        for _ in 0..10 {
            if is_port_reachable(port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    println!();
    run_doctor(port, Some(resolved_db))
}

/// Concise health diagnostic check (`--doctor`).
pub fn run_doctor(port: u16, db_path: Option<PathBuf>) -> i32 {
    let data_dir = db_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(agy_data_dir);
    let shadow_dir = agy_cockpit_bin_dir();
    let server_bin = shadow_dir.join(SERVER_BIN_NAME);
    let hud_bin = shadow_dir.join(HUD_BIN_NAME);
    let auth_tok = data_dir.join("auth.token");
    let resolved_db = db_path.unwrap_or_else(default_cockpit_db_path);
    let plugin_dir = gemini_plugin_dest_dir();
    let plugin_json = plugin_dir.join("plugin.json");
    let hook_ps1 = plugin_dir.join("hooks").join("agy_cockpit_hook.ps1");
    let hook_uses_native = fs::read_to_string(&hook_ps1)
        .map(|s| s.contains("--hook"))
        .unwrap_or(false);
    let hook_log = data_dir.join("hook.log");

    println!("AgyCockpit Doctor (:{port})");
    println!(
        "  [{}] Server binary : {}",
        if server_bin.is_file() { "OK" } else { "WARN" },
        server_bin.display()
    );
    println!(
        "  [{}] HUD binary    : {}",
        if hud_bin.is_file() { "OK" } else { "WARN" },
        hud_bin.display()
    );
    println!(
        "  [{}] Auth token    : {}",
        if auth_tok.is_file() { "OK" } else { "WARN" },
        auth_tok.display()
    );
    println!(
        "  [{}] Database      : {}",
        if resolved_db.is_file() { "OK" } else { "WARN" },
        resolved_db.display()
    );
    println!(
        "  [{}] Plugin        : {}",
        if plugin_json.is_file() { "OK" } else { "WARN" },
        plugin_json.display()
    );
    println!(
        "  [{}] Hook script   : {} ({})",
        if hook_uses_native { "OK" } else { "WARN" },
        hook_ps1.display(),
        if hook_uses_native {
            "native --hook"
        } else {
            "missing or stale! re-run --install"
        }
    );
    println!(
        "  [INFO] Hook log     : {} ({})",
        hook_log.display(),
        fs::metadata(&hook_log)
            .map(|m| format!("{} bytes", m.len()))
            .unwrap_or_else(|_| "empty / no errors logged".to_string())
    );
    match http_get_health(port) {
        Ok(body) => println!("  [OK] HTTP health   : http://127.0.0.1:{port}/api/health ({body})"),
        Err(e) => println!("  [WARN] HTTP health : unreachable ({e})"),
    }
    if resolved_db.is_file()
        && let Ok(store) = CockpitStore::init(resolved_db, port)
        && let Ok(focus) = store.get_cockpit_focus_state()
    {
        println!(
            "  [{}] TODOS.md      : {}",
            if Path::new(&focus.todos_path).is_file() { "OK" } else { "WARN" },
            focus.todos_path
        );
        let paired = store
            .get_bridge_status(false, None)
            .map(|b| b.paired)
            .unwrap_or(false);
        println!(
            "  [{}] Loopback hook : {}",
            if paired { "OK" } else { "WARN" },
            if paired {
                "connected (local ConversationService session active)"
            } else {
                "waiting for 1st Antigravity message (enable 'AgyCockpit' in Plugins Manager)"
            }
        );
        println!(
            "  [INFO] Defaults    : auto_archive_done={} | close_triage_enabled={} | todo_cap={}",
            focus.auto_archive_done, focus.close_triage_enabled, focus.todo_cap
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parses_http_status_codes_safely() {
        assert_eq!(parse_http_status_code("HTTP/1.1 200 OK"), 200);
        assert_eq!(parse_http_status_code("HTTP/1.1 401 Unauthorized"), 401);
        assert_eq!(parse_http_status_code("HTTP/1.0 503 Service Unavailable"), 503);
        assert_eq!(parse_http_status_code("garbage"), 0);
    }

    #[test]
    fn never_spawns_daemon_on_http_error_or_reachable_port() {
        assert!(should_launch_daemon_on_error(
            &HookPostError::Unreachable("refused".to_string()),
            false
        ));
        assert!(!should_launch_daemon_on_error(
            &HookPostError::Unreachable("refused".to_string()),
            true
        ));
        assert!(!should_launch_daemon_on_error(
            &HookPostError::HttpStatus(401, "HTTP/1.1 401 Unauthorized".to_string()),
            false
        ));
        assert!(!should_launch_daemon_on_error(
            &HookPostError::HttpStatus(500, "HTTP/1.1 500 Internal Server Error".to_string()),
            false
        ));
        assert!(!should_launch_daemon_on_error(
            &HookPostError::Transport("timeout".to_string()),
            true
        ));
        assert!(!should_launch_daemon_on_error(
            &HookPostError::Transport("malformed".to_string()),
            false
        ));
    }

    #[test]
    fn http_post_classifies_401_as_http_status_not_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let mut buf = [0u8; 2048];
                let mut seen = Vec::new();
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    if seen.windows(4).any(|w| w == b"\r\n\r\n") && seen.ends_with(b"{}") {
                        break;
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let _ = stream.read(&mut buf);
            }
        });
        let res = http_post_json(port, "/api/bridge/hook", "", b"{}", 500);
        let _ = handle.join();
        assert!(matches!(res, Err(HookPostError::HttpStatus(401, _))));
    }

    #[test]
    fn append_hook_log_writes_and_rotates_bounded_file() {
        let dir = env::temp_dir().join(format!(
            "agy_cockpit_hook_log_test_{}_{}",
            std::process::id(),
            now_epoch_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        let log_path = dir.join("hook.log");
        let old_path = dir.join("hook.log.old");
        fs::write(&log_path, vec![b'x'; (HOOK_LOG_MAX_BYTES as usize) + 10]).expect("seed big log");

        append_hook_log(&dir, "rotated-check\nsecond-line");

        assert!(old_path.is_file());
        let content = fs::read_to_string(&log_path).expect("read rotated log");
        assert!(content.contains("rotated-check second-line"));
        let _ = fs::remove_dir_all(&dir);
    }
}
