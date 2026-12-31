/**
 * ARCHITECTURAL DIRECTIVES & GUARDRAILS
 * - @file:      server/assets/cockpit_utils.mjs
 *
 * 1. RESPONSIBILITY:
 *    - Summary:   Pure HTML-escaping, Option A/B recommendation parsing, compact token/age formatters, and deterministic project color spine palette shared across Cockpit UI views.
 * 2. SCOPE & BOUNDARIES:
 *    - Allows:    Pure ES2022 standard primitives
 *    - Prohibits: DOM mutations, network I/O, server/src/**, hud/**
 * 3. INVARIANTS & CONSTRAINTS:
 *    - Do:        Escape all untrusted text via `esc()` before HTML interpolation and keep module strictly pure and < 850 LOC.
 *    - Never:     Never read, store, or proxy Google OAuth tokens or model streams; never expose raw CSRF session nonces.
 * 4. DATA & MUTABILITY:
 *    - Owns:      Immutable `SPINE_PALETTE` and pure formatting helpers (`esc`, `parseRecChoice`, `fmtTok`, `fmtWinPreset`, `fmtWinPresetLong`, `fmtAgeShort`).
 * 5. VERIFICATION & SIGN-OFF:
 *    - Tests:     `node server/assets/build_cockpit.mjs` & `python -X utf8 scripts/publish_public.py --dry-run`
 */

export const SPINE_PALETTE = [
  { icon: '🔴', hex: '#ef4444' },
  { icon: '🟠', hex: '#f97316' },
  { icon: '🟡', hex: '#eab308' },
  { icon: '🟢', hex: '#22c55e' },
  { icon: '🔵', hex: '#38bdf8' },
  { icon: '🟣', hex: '#a855f7' },
  { icon: '🟤', hex: '#d97706' },
];

export function esc(str) {
  return String(str ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

export function parseRecChoice(rec) {
  const low = String(rec || '').trim().toLowerCase();
  if (!low) return '';
  if (low === 'a' || low.startsWith('option a') || /^a[\s:—\-]/.test(low)) return 'a';
  if (low === 'b' || low.startsWith('option b') || /^b[\s:—\-]/.test(low)) return 'b';
  return '';
}

export function fmtTok(n) {
  const v = Number(n || 0);
  if (v >= 1_000_000_000) return `${(v / 1_000_000_000).toFixed(2)}B`;
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(2)}M`;
  if (v >= 1_000) return `${(v / 1_000).toFixed(1)}K`;
  return String(v);
}

export function fmtWinPreset(mins) {
  const m = Number(mins || 10);
  if (m === 60) return '1h';
  if (m === 240) return '4h';
  return '10m';
}

export function fmtWinPresetLong(mins) {
  const m = Number(mins || 10);
  if (m === 60) return '1 hour';
  if (m === 240) return '4 hours';
  return '10 minutes';
}

export function fmtAgeShort(secs) {
  const s = Math.max(0, Math.floor(Number(secs || 0)));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return m === 0 ? `${h}h ago` : `${h}h ${m}m ago`;
}
