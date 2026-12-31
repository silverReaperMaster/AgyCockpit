//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_transcript_scan.rs
//!
//! 1. RESPONSIBILITY:
//!    - Read-only `brain/*/.system_generated/logs/transcript.jsonl` file discovery, buffered turn/token parser, and relative model quota-weight pricing helpers.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `ParsedTurn`, `CachedTranscript`, `discover_transcript_files`, `parse_transcript_file`, `model_family`, `human_model_name`, `api_equiv_cost`, `weighted_effective_tokens_from_cost`, `is_high_tier_model`, and `compute_cache_hit_pct`.
//!    - Excludes: Multi-window bucket aggregation (`agy_token_burn_agg.rs`) and `TokenBurnCache` state (`agy_token_burn.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Read `transcript.jsonl` strictly read-only via `64 KiB` buffered streaming without deserializing non-token JSON lines unless extracting the initial `USER_INPUT` label.
//!    - Never read or store user credentials, OAuth tokens, or raw prompt bodies beyond a sanitized `56`-char label preview.
//! 4. DATA & MUTABILITY:
//!    - Pure functional scanner returning owned `CachedTranscript` records keyed by `(file_len, modified_ms)`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `cost_and_model_family_match_python_rates` unit tests.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::agy_radar_parse::parse_rfc3339_ms;

const REFERENCE_INPUT_RATE: f64 = 3.00;

/// Relative quota-pressure weights per 1M tokens `(fresh_in, cache_read_10pct, output)`.
const MODEL_RATES: &[(&str, (f64, f64, f64), &str)] = &[
    ("carbon", (4.00, 0.40, 20.00), "Gemini Frontier"),
    ("neon", (3.00, 0.30, 15.00), "Gemini 4 Neon"),
    ("hydrogen", (0.50, 0.05, 2.50), "Gemini 4 Hydrogen"),
    ("helium", (3.00, 0.30, 15.00), "Gemini Helium"),
    ("opus", (15.00, 1.50, 75.00), "Claude Opus"),
    ("sonnet", (3.00, 0.30, 15.00), "Claude Sonnet"),
    ("haiku", (0.80, 0.08, 4.00), "Claude Haiku"),
    ("gemini-2.5-pro", (1.25, 0.13, 10.00), "Gemini 2.5 Pro"),
    ("gemini-2.5-flash", (0.30, 0.03, 2.50), "Gemini 2.5 Flash"),
    ("gpt-5", (5.00, 0.50, 20.00), "GPT-5"),
    ("o3", (10.00, 1.00, 40.00), "o3"),
];
const DEFAULT_RATE: (f64, f64, f64) = (3.00, 0.30, 15.00);

#[derive(Debug, Clone)]
pub(crate) struct ParsedTurn {
    pub ts_ms: Option<u64>,
    pub raw_model: String,
    pub fresh_in: u64,
    pub cache_read: u64,
    pub out: u64,
    pub cost: f64,
    pub is_carbon: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedTranscript {
    pub conv_id: String,
    pub file_len: u64,
    pub modified_ms: u64,
    pub label: String,
    pub activity_ts_ms: Vec<u64>,
    pub turns: Vec<ParsedTurn>,
}

pub(crate) fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub(crate) fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub(crate) fn is_high_tier_model(raw_model: &str, is_carbon: bool) -> bool {
    let low = raw_model.to_ascii_lowercase();
    is_carbon
        || low.contains("high")
        || low.contains("opus")
        || low.contains("o3")
        || low.contains("gpt-5")
        || low.contains("ultra")
        || (low.contains("pro") && !low.contains("flash"))
}

pub(crate) fn compute_cache_hit_pct(fresh_in: u64, cache_read: u64) -> f64 {
    let denom = fresh_in.saturating_add(cache_read);
    if denom == 0 {
        0.0
    } else {
        round1((cache_read as f64 / denom as f64) * 100.0)
    }
}

pub fn model_family(raw_model: &str) -> (&str, (f64, f64, f64)) {
    let low = raw_model.to_ascii_lowercase();
    for &(key, rate, label) in MODEL_RATES {
        if low.contains(key) {
            return (label, rate);
        }
    }
    if raw_model.trim().is_empty() {
        ("Unknown", DEFAULT_RATE)
    } else {
        (raw_model, DEFAULT_RATE)
    }
}

pub fn human_model_name(raw_model: &str) -> String {
    let low = raw_model.to_ascii_lowercase();
    let (fam, _) = model_family(raw_model);
    let tier = if low.contains("xhigh") {
        " (xHigh)"
    } else if low.contains("high") {
        " (High)"
    } else if low.contains("medium") {
        " (Medium)"
    } else if low.contains("low") {
        " (Low)"
    } else {
        ""
    };
    if !tier.is_empty() && fam != raw_model {
        format!("{fam}{tier}")
    } else {
        fam.to_string()
    }
}

pub fn api_equiv_cost(raw_model: &str, fresh_in: u64, cache_read: u64, out: u64) -> f64 {
    let (_, (r_in, r_cache, r_out)) = model_family(raw_model);
    (fresh_in as f64 * r_in + cache_read as f64 * r_cache + out as f64 * r_out) / 1_000_000.0
}

/// Model-weighted effective tokens normalized to standard 1x input rate (`Neon`/`Helium` = $3/1M).
pub fn weighted_effective_tokens_from_cost(cost_usd: f64) -> u64 {
    (cost_usd * (1_000_000.0 / REFERENCE_INPUT_RATE))
        .round()
        .max(0.0) as u64
}

pub(crate) fn discover_transcript_files(brain_dir: &Path) -> Vec<(PathBuf, String, u64, u64)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(brain_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let conv_id = entry.file_name().to_string_lossy().to_string();
        let path = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        out.push((path, conv_id, meta.len(), modified_ms));
    }
    out
}

fn extract_user_label(content: &str) -> String {
    let inner = if let Some(s) = content.find("<USER_REQUEST>") {
        let after = &content[s + "<USER_REQUEST>".len()..];
        if let Some(e) = after.find("</USER_REQUEST>") {
            &after[..e]
        } else {
            after
        }
    } else {
        content
    };
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in inner.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
        if out.chars().count() >= 56 {
            break;
        }
    }
    out.trim().to_string()
}

fn extract_created_at_ms(line: &str) -> Option<u64> {
    let idx = line.find("\"created_at\"")?;
    let rest = line[idx + 12..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    let end = rest.find('"')?;
    parse_rfc3339_ms(&rest[..end])
}

pub(crate) fn parse_transcript_file(
    path: &Path,
    conv_id: String,
    file_len: u64,
    modified_ms: u64,
) -> Option<CachedTranscript> {
    let file = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let mut label = String::new();
    let mut activity_ts_ms = Vec::new();
    let mut turns = Vec::new();

    for line in reader.lines().map_while(Result::ok) {
        if let Some(ts) = extract_created_at_ms(&line) {
            activity_ts_ms.push(ts);
        }
        if label.is_empty()
            && line.contains("\"USER_INPUT\"")
            && let Ok(v) = serde_json::from_str::<Value>(&line)
            && let Some(c) = v.get("content").and_then(Value::as_str)
        {
            let candidate = extract_user_label(c);
            if !candidate.is_empty() {
                label = candidate;
            }
        }
        if !line.contains("\"input_tokens\"") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let fresh_in = obj
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = obj
            .get("cache_read_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let out = obj
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if fresh_in == 0 && cache_read == 0 && out == 0 {
            continue;
        }
        let raw_model = obj
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let cost = api_equiv_cost(&raw_model, fresh_in, cache_read, out);
        let ts_ms = obj
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms);
        let is_carbon = {
            let low = raw_model.to_ascii_lowercase();
            low.contains("carbon")
                || low.contains("opus")
                || (low.contains("neon") && (low.contains("xhigh") || low.contains("high")))
        };
        turns.push(ParsedTurn {
            ts_ms,
            raw_model,
            fresh_in,
            cache_read,
            out,
            cost,
            is_carbon,
        });
    }

    Some(CachedTranscript {
        conv_id,
        file_len,
        modified_ms,
        label,
        activity_ts_ms,
        turns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_and_model_family_match_python_rates() {
        assert_eq!(
            human_model_name("gemini-carbon (High)"),
            "Gemini Frontier (High)"
        );
        assert_eq!(
            human_model_name("Gemini Neon (Medium)"),
            "Gemini 4 Neon (Medium)"
        );
        assert_eq!(
            human_model_name("Gemini Hydrogen (Low)"),
            "Gemini 4 Hydrogen (Low)"
        );
        let c = api_equiv_cost("gemini-carbon (High)", 1_000_000, 1_000_000, 1_000_000);
        assert!((c - 24.40).abs() < 1e-6);
    }
}
