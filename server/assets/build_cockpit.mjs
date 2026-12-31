/**
 * ARCHITECTURAL DIRECTIVES & GUARDRAILS
 * - @file:      server/assets/build_cockpit.mjs
 *
 * 1. RESPONSIBILITY:
 *    - Summary:   Deterministic `esbuild` bundler compiling modular `server/assets/*.mjs` sources and CSS tokens into self-contained `server/assets/cockpit.html` for MCP Apps (`ui://agy-cockpit/*`) and standalone loopback `/ui/*` routes.
 * 2. SCOPE & BOUNDARIES:
 *    - Allows:    node:fs, node:path, node:module, node:url, local esbuild, server/assets/*.mjs
 *    - Prohibits: Network fetches, runtime secret embedding, server/src/**, hud/**
 * 3. INVARIANTS & CONSTRAINTS:
 *    - Do:        Inline minified IIFE bundle cleanly with escaped `<\/script>` tags and placeholder tokens (`{{AGY_VIEW_MODE}}`, `{{AGY_SERVER_PORT}}`, `{{AGY_AUTH_TOKEN}}`).
 *    - Never:     Never read, store, or embed Google OAuth tokens, local `auth.token` secrets, `ANTIGRAVITY_CSRF_TOKEN` session nonces, or `cockpit.db` state into `cockpit.html`.
 * 4. DATA & MUTABILITY:
 *    - Owns:      Build-time generation of `server/assets/cockpit.html`.
 * 5. VERIFICATION & SIGN-OFF:
 *    - Tests:     `node server/assets/build_cockpit.mjs` & `python -X utf8 scripts/publish_public.py --dry-run`
 */

import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const searchBases = [
  __dirname,
  path.resolve(__dirname, '..', '..'),
];

let esbuildMod = null;
const nodePaths = [];
for (const base of searchBases) {
  const nm = path.join(base, 'node_modules');
  if (fs.existsSync(path.join(nm, 'esbuild'))) {
    const req = createRequire(path.join(base, 'package.json'));
    esbuildMod = req('esbuild');
    nodePaths.push(nm);
    break;
  }
}
for (const base of searchBases) {
  const nm = path.join(base, 'node_modules');
  if (fs.existsSync(nm) && !nodePaths.includes(nm)) nodePaths.push(nm);
}
if (!esbuildMod) {
  throw new Error('Could not locate esbuild in local node_modules.');
}

const clientRes = await esbuildMod.build({
  entryPoints: [path.join(__dirname, 'cockpit_app.mjs')],
  bundle: true,
  platform: 'browser',
  target: 'es2022',
  format: 'iife',
  minify: true,
  write: false,
  nodePaths,
});

const inlinedJs = clientRes.outputFiles[0].text.replace(/<\/script>/gi, '<\\/script>');

const html = `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>{{AGY_VIEW_TITLE}}</title>
  <style>
    *, *::before, *::after { box-sizing: border-box; }
    body {
      margin: 0; padding: 10px;
      background: var(--color-background-primary, #0b0f17);
      color: var(--color-text-primary, #f1f5f9);
      font-family: var(--font-sans, system-ui, -apple-system, "Segoe UI", sans-serif);
      font-size: 13px; line-height: 1.42; -webkit-font-smoothing: antialiased;
    }
    .shell { max-width: 720px; margin: 0 auto; display: flex; flex-direction: column; gap: 10px; }
    .shell-todos { max-width: 960px; margin: 0 auto; display: flex; flex-direction: column; gap: 11px; padding: 2px 4px; }
    .shell-wide { max-width: 1240px; margin: 0 auto; display: flex; flex-direction: column; gap: 12px; padding: 4px 6px; }
    .proj-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(320px, 1fr)); gap: 10px; align-items: stretch; }
    .card {
      background: var(--color-background-secondary, #131926);
      border: 1px solid var(--color-border-primary, rgba(148, 163, 184, 0.2));
      border-radius: 9px; padding: 10px 12px;
    }
    .hdr-card { display: flex; flex-direction: column; gap: 8px; padding-bottom: 8px; }
    .hdr-brand { display: flex; align-items: flex-start; gap: 9px; }
    .brand-box {
      width: 26px; height: 26px; border-radius: 6px;
      display: inline-flex; align-items: center; justify-content: center;
      background: rgba(56, 189, 248, 0.14); font-size: 14px; flex-shrink: 0;
    }
    .hdr-title { font-size: 13.5px; font-weight: 700; }
    .row-between { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 7px; }
    .row-gap { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
    .min-w-0 { min-width: 0; }
    .flex-1 { flex: 1 1 0%; }
    .truncate { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .mono { font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: 11.5px; }
    .muted-xs { font-size: 11.5px; color: var(--color-text-secondary, #94a3b8); }
    .muted-inline { color: var(--color-text-secondary, #94a3b8); }
    .warn-text { color: var(--color-text-warning, #f59e0b); }
    .live-text { color: #38bdf8; }
    .bold { font-weight: 650; }
    .anchor-line { display: flex; align-items: center; gap: 6px; margin-top: 3px; font-size: 12px; }
    .anchor-text { color: #e0f2fe; }
    .anchor-form { display: flex; align-items: center; gap: 5px; margin-top: 4px; }
    .tabs-bar {
      display: grid; grid-template-columns: repeat(2, 1fr); gap: 4px;
      padding-top: 6px; border-top: 1px solid var(--color-border-secondary, rgba(148, 163, 184, 0.14));
    }
    .tab-btn {
      appearance: none; border: 1px solid transparent; background: transparent;
      color: var(--color-text-secondary, #94a3b8);
      border-radius: 6px; padding: 5px 6px; font-size: 12px; font-weight: 600;
      cursor: pointer; display: inline-flex; align-items: center; justify-content: center; gap: 5px;
    }
    .tab-active {
      background: var(--color-background-primary, #0b0f17);
      color: var(--color-text-primary, #f8fafc);
      border-color: var(--color-border-primary, rgba(56, 189, 248, 0.4));
    }
    .tab-cnt {
      padding: 1px 6px; border-radius: 999px; font-size: 11px;
      background: rgba(148, 163, 184, 0.16);
    }
    .cnt-warn { background: rgba(245, 158, 11, 0.25); color: #fbbf24; }
    .section { display: flex; flex-direction: column; gap: 7px; }
    .section-hdr { display: flex; align-items: center; justify-content: space-between; padding: 0 2px; }
    .section-label { font-size: 11.5px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.05em; }
    .stack { display: flex; flex-direction: column; gap: 8px; }
    .ask-card, .waiting-card, .proj-card { display: flex; flex-direction: column; gap: 7px; }
    .ask-card { background: linear-gradient(180deg, rgba(56,189,248,0.08), rgba(19,25,38,0.95)); }
    .ab-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 7px; }
    @media (max-width: 460px) { .ab-grid { grid-template-columns: 1fr; } }
    .btn-ab {
      display: flex; flex-direction: column; align-items: flex-start; gap: 3px;
      text-align: left; padding: 8px 10px !important; height: 100%;
    }
    .btn-ab-a { border-color: rgba(56, 189, 248, 0.45) !important; }
    .btn-ab-b { border-color: rgba(168, 85, 247, 0.45) !important; }
    .ab-tag { font-size: 10.5px; font-weight: 700; text-transform: uppercase; color: #38bdf8; }
    .btn-ab-b .ab-tag { color: #c084fc; }
    .meta-line { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; font-size: 11.5px; color: var(--color-text-secondary, #94a3b8); }
    .proj-name { font-weight: 650; color: var(--color-text-primary, #f1f5f9); }
    .card-title { font-size: 13.5px; font-weight: 650; word-break: break-word; }
    .card-title-sm { font-size: 13px; font-weight: 650; }
    .preview-box {
      font-size: 12px; color: var(--color-text-secondary, #cbd5e1);
      background: var(--color-background-primary, rgba(11, 15, 23, 0.75));
      border: 1px solid var(--color-border-secondary, rgba(148, 163, 184, 0.15));
      border-radius: 6px; padding: 6px 9px; word-break: break-word;
    }
    .inp {
      background: var(--color-background-primary, #0b0f17);
      color: var(--color-text-primary, #f1f5f9);
      border: 1px solid var(--color-border-primary, rgba(148, 163, 184, 0.28));
      border-radius: 6px; padding: 5px 9px; font-size: 12.5px; outline: none; min-width: 0;
    }
    .inp:focus { border-color: #38bdf8; }
    .inp-xs { padding: 3px 7px; font-size: 11.5px; width: 100%; }
    .inp-select-xs { padding: 2px 6px; font-size: 11px; height: 24px; width: auto; cursor: pointer; }
    .active-chats-scroll { max-height: 260px; overflow-y: auto; padding-right: 2px; }
    .active-chat-row { border-radius: 6px; padding: 4px 6px 4px 8px; cursor: pointer; user-select: text; transition: background 0.12s ease, border-color 0.12s ease; border: 1px solid transparent; }
    .active-chat-row:hover { background: rgba(148, 163, 184, 0.08); }
    .active-chat-selected { background: rgba(56, 189, 248, 0.15) !important; border-color: rgba(56, 189, 248, 0.55); }
    .btn-group { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 5px; }
    .btn {
      appearance: none;
      border: 1px solid var(--color-border-primary, rgba(148, 163, 184, 0.26));
      background: var(--color-background-primary, #0b0f17);
      color: var(--color-text-primary, #f1f5f9);
      border-radius: 6px; padding: 5px 10px; font-size: 12px; font-weight: 550; cursor: pointer;
    }
    .btn:hover:not(:disabled) { border-color: var(--color-ring-primary, #38bdf8); }
    .btn:disabled { opacity: 0.45; cursor: default; }
    .btn-xs { padding: 3px 8px; font-size: 11.5px; }
    .btn-primary { background: rgba(56, 189, 248, 0.16); border-color: rgba(56, 189, 248, 0.45); }
    .btn-hud-on { background: rgba(34, 197, 94, 0.18); border-color: rgba(34, 197, 94, 0.55); color: #86efac; }
    .btn-pin-active { background: rgba(245, 158, 11, 0.2); border-color: rgba(245, 158, 11, 0.55); color: #fde68a; }
    .btn-done:hover:not(:disabled) { background: rgba(34, 197, 94, 0.18); border-color: rgba(34, 197, 94, 0.55); }
    .btn-ghost { background: transparent; }
    .btn-link { border: 0; background: transparent; color: var(--color-text-secondary, #94a3b8); cursor: pointer; padding: 2px 5px; }
    .pill { display: inline-flex; align-items: center; gap: 5px; padding: 1.5px 7px; border-radius: 999px; font-size: 11px; font-weight: 600; white-space: nowrap; }
    .pill-warn { background: rgba(245, 158, 11, 0.18); color: #fbbf24; }
    .pill-danger { background: rgba(239, 68, 68, 0.2); color: #f87171; }
    .pill-info { background: rgba(56, 189, 248, 0.16); color: #38bdf8; }
    .pill-live { background: rgba(56, 189, 248, 0.22); color: #7dd3fc; }
    .pill-ok { background: rgba(34, 197, 94, 0.16); color: #4ade80; }
    .pill-muted { background: rgba(148, 163, 184, 0.14); color: #94a3b8; }
    .segmented { display: inline-flex; flex-wrap: wrap; padding: 2px; border-radius: 7px; background: var(--color-background-primary, #0b0f17); border: 1px solid var(--color-border-primary, rgba(148, 163, 184, 0.22)); }
    .seg-btn { appearance: none; border: 0; background: transparent; color: var(--color-text-secondary, #94a3b8); padding: 3px 8px; border-radius: 5px; font-size: 11.5px; font-weight: 550; cursor: pointer; }
    .seg-active { background: var(--color-background-secondary, #1e293b); color: var(--color-text-primary, #f8fafc); }
    .collapsible { padding: 0; overflow: hidden; }
    .collapse-btn { width: 100%; border: 0; background: transparent; color: inherit; padding: 9px 12px; display: flex; align-items: center; justify-content: space-between; cursor: pointer; font-size: 12px; font-weight: 600; }
    .collapse-body { padding: 6px 12px 10px; border-top: 1px solid var(--color-border-secondary, rgba(148, 163, 184, 0.14)); display: flex; flex-direction: column; gap: 7px; }
    .compact-row { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 3px 0 3px 8px; }
    .compact-title { font-size: 12px; font-weight: 600; }
    .todo-row { display: flex; align-items: center; gap: 8px; padding: 4px 0 4px 8px; }
    .checklist-group { display: flex; flex-direction: column; gap: 2px; padding: 6px 8px; }
    .todo-card-row {
      display: flex; align-items: flex-start; gap: 10px; padding: 8px 10px;
      border-radius: 7px; transition: background 0.12s ease;
    }
    .todo-card-row:hover { background: rgba(148, 163, 184, 0.06); }
    .todo-row-checked { opacity: 0.72; }
    .todo-editing { align-items: center; background: rgba(56, 189, 248, 0.08); }
    .todo-chk {
      width: 20px; height: 20px; margin-top: 1px; border-radius: 6px; flex-shrink: 0;
      border: 1.8px solid rgba(148, 163, 184, 0.55); background: var(--color-background-primary, #0b0f17);
      color: #ffffff; cursor: pointer; display: inline-flex; align-items: center; justify-content: center;
      padding: 0; transition: all 0.12s ease;
    }
    .todo-chk:hover:not(:disabled) { border-color: #38bdf8; box-shadow: 0 0 0 2px rgba(56, 189, 248, 0.18); }
    .todo-chk-top { border-color: #f59e0b; background: rgba(245, 158, 11, 0.08); }
    .todo-chk-done { border-color: #22c55e; background: #16a34a; color: #ffffff; }
    .todo-body { display: flex; flex-direction: column; gap: 3px; cursor: default; }
    .todo-submeta { display: flex; flex-wrap: wrap; align-items: center; gap: 7px; font-size: 11px; }
    .todo-proj-tag {
      display: inline-flex; align-items: center; gap: 4px;
      padding: 1px 6px; border-radius: 5px; font-size: 11px; font-weight: 600;
      background: rgba(148, 163, 184, 0.12); color: var(--color-text-secondary, #cbd5e1);
    }
    .todo-code {
      font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: 11.5px;
      padding: 1px 5px; border-radius: 4px; background: rgba(56, 189, 248, 0.12); color: #bae6fd;
    }
    .conv-chip {
      appearance: none; border: 1px solid rgba(56, 189, 248, 0.35); background: rgba(56, 189, 248, 0.12);
      color: #7dd3fc; border-radius: 999px; padding: 1px 7px; font-size: 11px; font-weight: 600;
      cursor: pointer; display: inline-flex; align-items: center; gap: 3px; vertical-align: baseline;
    }
    .conv-chip:hover { background: rgba(56, 189, 248, 0.22); }
    .ok-text { color: #4ade80; }
    .empty-line { padding: 6px 4px; }
    .chk-btn { border: 0; background: transparent; color: #38bdf8; font-size: 14px; cursor: pointer; padding: 2px 4px; }
    .todo-text { font-size: 13px; line-height: 1.44; word-break: break-word; }
    .todo-done { font-size: 12.5px; line-height: 1.44; text-decoration: line-through; color: var(--color-text-secondary, #64748b); word-break: break-word; }
    .meter-track { width: 100%; height: 5px; border-radius: 999px; background: rgba(148, 163, 184, 0.16); overflow: hidden; }
    .meter-fill { height: 100%; background: #38bdf8; transition: width 0.2s ease; }
    .meter-warn { background: #f59e0b; }
    .pulse-dot { width: 7px; height: 7px; border-radius: 50%; background: #38bdf8; display: inline-block; animation: pulse 1.5s infinite ease-in-out; }
    @keyframes pulse { 0%, 100% { opacity: 1; } 50% { opacity: 0.3; } }
    .empty-card { text-align: center; padding: 16px 12px; }
    .ok-title { font-size: 13px; font-weight: 650; color: #4ade80; margin-bottom: 2px; }
    .warn-card { border-color: rgba(245, 158, 11, 0.45); }
    .toast { background: var(--color-background-secondary, #1e293b); border: 1px solid rgba(56, 189, 248, 0.5); border-radius: 7px; padding: 6px 10px; font-size: 12px; display: flex; align-items: center; justify-content: space-between; gap: 8px; }
    .footer-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; padding: 2px; }
    .burn-table { width: 100%; border-collapse: collapse; font-size: 11px; }
    .burn-table th, .burn-table td { padding: 2px 4px; border-bottom: 1px solid rgba(148, 163, 184, 0.1); text-align: left; }
    .burn-table th { color: var(--color-text-secondary, #94a3b8); font-weight: 600; }
    .burn-table .r { text-align: right; }
    .standalone-nav {
      display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px;
      background: var(--color-background-secondary, #111827);
      border: 1px solid var(--color-border-primary, rgba(148, 163, 184, 0.22));
      border-radius: 9px; padding: 6px 10px;
    }
    .standalone-brand { font-size: 12.5px; font-weight: 700; color: #e2e8f0; display: inline-flex; align-items: center; gap: 6px; }
    .standalone-tabs { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; }
  </style>
</head>
<body>
  <div id="app"></div>
  <script>window.AGY_BOOTSTRAP = { viewMode: "{{AGY_VIEW_MODE}}", serverPort: "{{AGY_SERVER_PORT}}", authToken: "{{AGY_AUTH_TOKEN}}" };</script>
  <script>${inlinedJs}</script>
</body>
</html>
`;

const outPath = path.join(__dirname, 'cockpit.html');
fs.writeFileSync(outPath, html, 'utf8');
console.log(`Bundled ${outPath} (${html.length} bytes)`);
