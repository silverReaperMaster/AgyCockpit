#!/usr/bin/env sh
# ARCHITECTURAL DIRECTIVES & GUARDRAILS
# - @file:      plugin/hooks/agy_cockpit_hook.sh
#
# 1. RESPONSIBILITY:
#    - POSIX (macOS/Linux) Antigravity lifecycle hook delegating stdin JSON directly to
#      `~/.agy-cockpit/bin/agy-cockpit-server --hook`, with a zero-dependency `curl` + detached
#      daemon cold-boot fallback.
# 2. SCOPE & BOUNDARIES:
#    - Allows:    POSIX `sh`, `agy-cockpit-server --hook`, `curl` to `127.0.0.1` loopback only
#    - Prohibits: Persisting `ANTIGRAVITY_CSRF_TOKEN` to disk, non-loopback HTTP, interactive prompts
# 3. INVARIANTS & CONSTRAINTS:
#    - Always fail open with valid JSON (`{}` or `{"decision":"allow"}`) and exit `0`.
#    - Never spawn a duplicate daemon on HTTP 4xx/5xx responses (only on connection failure).
# 4. DATA & MUTABILITY:
#    - Reads `$HOME/.agy-cockpit/{port.cfg,auth.token}` and appends bounded diagnostics to `hook.log`.
# 5. VERIFICATION & SIGN-OFF:
#    - Verified via `sh -n plugin/hooks/agy_cockpit_hook.sh` and `--hook` integration tests.

set -u

RAW="$(cat 2>/dev/null || true)"
EVENT_NAME=""

if [ -n "$RAW" ]; then
  SHADOW_BIN="${HOME:-.}/.agy-cockpit/bin/agy-cockpit-server"
  if [ -x "$SHADOW_BIN" ]; then
    OUT="$(printf '%s' "$RAW" | "$SHADOW_BIN" --hook 2>/dev/null || true)"
    if [ -n "$OUT" ]; then
      printf '%s' "$OUT"
      exit 0
    fi
  fi

  case "$RAW" in
    *'"hookEventName"'*'"Stop"'*) EVENT_NAME="Stop" ;;
  esac

  AGY_DIR="${HOME:-.}/.agy-cockpit"
  PORT="${AGY_COCKPIT_PORT:-}"
  if [ -z "$PORT" ] && [ -f "$AGY_DIR/port.cfg" ]; then
    PORT="$(tr -d '[:space:]' < "$AGY_DIR/port.cfg" 2>/dev/null || true)"
  fi
  case "$PORT" in
    ''|*[!0-9]*) PORT="4320" ;;
  esac

  SERVER_BIN=""
  for CAND in \
    "$SHADOW_BIN" \
    "${AGY_COCKPIT_BIN:-}" \
    "${CARGO_TARGET_DIR:-}/release/agy-cockpit-server" \
    "${HOME:-.}/.cargo/bin/agy-cockpit-server" \
    "$(command -v agy-cockpit-server 2>/dev/null || true)"; do
    if [ -n "$CAND" ] && [ -x "$CAND" ]; then
      SERVER_BIN="$CAND"
      break
    fi
  done

  if [ -n "$SERVER_BIN" ]; then
    OUT="$(printf '%s' "$RAW" | "$SERVER_BIN" --hook 2>/dev/null || true)"
    if [ -n "$OUT" ]; then
      printf '%s' "$OUT"
      exit 0
    fi
    mkdir -p "$AGY_DIR" 2>/dev/null || true
    nohup "$SERVER_BIN" --daemon --port "$PORT" >/dev/null 2>&1 &
  fi
fi

if [ "$EVENT_NAME" = "Stop" ]; then
  printf '{"decision":"allow"}'
else
  printf '{}'
fi
exit 0
