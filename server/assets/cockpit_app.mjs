/**
 * ARCHITECTURAL DIRECTIVES & GUARDRAILS
 * - @file:      server/assets/cockpit_app.mjs
 *
 * 1. RESPONSIBILITY:
 *    - Summary:   Tri-View MCP Apps UI (`projects.html` Switchboard, `todos.html` Todo Checklist, and `radar.html` Attention Radar).
 * 3. INVARIANTS & CONSTRAINTS:
 *    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
 *    - Never:     Never commit local pairing tokens or cockpit.db state into Git.
 */

import {
  App,
  applyDocumentTheme,
  applyHostStyleVariables,
} from '@modelcontextprotocol/ext-apps/app-with-deps';
import {
  renderTodosTopBar,
  renderTodosWorkspace,
  wireTodosEvents,
} from './todos_view.mjs';

const BOOT =
  typeof window !== 'undefined' && window.AGY_BOOTSTRAP
    ? window.AGY_BOOTSTRAP
    : {};

const RAW_MODE_TOKEN = BOOT.viewMode || 'radar';

const RAW_VIEW_MODE =
  RAW_MODE_TOKEN === 'projects'
    ? 'projects'
    : RAW_MODE_TOKEN === 'todos'
      ? 'todos'
      : 'radar';

const RAW_PORT_TOKEN = BOOT.serverPort ?? '';
const SERVER_PORT = /^\d+$/.test(String(RAW_PORT_TOKEN)) ? Number(RAW_PORT_TOKEN) : 4320;
const RAW_AUTH_TOKEN = String(BOOT.authToken || '');
const AUTH_TOKEN = RAW_AUTH_TOKEN && !RAW_AUTH_TOKEN.startsWith('{{AGY_') ? RAW_AUTH_TOKEN : '';
const IS_STANDALONE = typeof window !== 'undefined' && window.parent === window;
let standaloneRpcSeq = 0;

const state = {
  viewMode: RAW_VIEW_MODE, // 'radar' | 'projects' | 'todos'
  tab: RAW_VIEW_MODE === 'projects' ? 'projects' : RAW_VIEW_MODE === 'todos' ? 'todos' : 'radar',
  projFilter: 'active',
  searchQuery: '',
  todoFilter: 'all', // 'all' | 'top' | 'queue' | 'sidetracks' | 'done'
  todoProjFilter: '',
  todoTopCheck: false,
  todoTargetProj: '',
  todoTagProj: '',
  todoDraft: '',
  editingTodoId: null,
  editingTodoText: '',
  focusDraft: '',
  askNotes: {},
  triageUnchecked: {},
  showManualTriage: false,
  settingsOpen:
    IS_STANDALONE &&
    typeof window !== 'undefined' &&
    new URLSearchParams(window.location.search).get('settings') === '1',
  settingsTodosDraft: null,
  colorPickerProjId: null,
  confirmClearDoneUntil: 0,
  undoDropItem: null,
  selectedActiveChatId: null,
  expandedChildChats: {},
  openSections: { running: true, parked: false, burn: false },
  loading: true,
  busyKey: null,
  radarStale: false,
  snap: null,
  toast: '',
  canMessageChat: false,
};

const app = new App(
  {
    name:
      RAW_VIEW_MODE === 'projects'
        ? 'Antigravity Projects'
        : RAW_VIEW_MODE === 'todos'
          ? 'Antigravity Todos'
          : 'Attention Radar',
    version: '0.1.0',
  },
  {}
);

function esc(str) {
  return String(str ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function setToast(msg) {
  state.toast = msg || '';
  render();
}

let pendingSyncKind = null; // null | 'todos' | 'full'
let syncDebounceTimer = null;
let sseConnected = false;
let sseEverOpened = false;

function isUserEditingOrTyping() {
  return Boolean(
    state.busyKey ||
      state.editingTodoId ||
      document.activeElement?.matches('input, textarea')
  );
}

function flushPendingAutoSync() {
  if (!pendingSyncKind || document.visibilityState !== 'visible' || isUserEditingOrTyping()) {
    return;
  }
  const kind = pendingSyncKind;
  pendingSyncKind = null;
  if (kind === 'todos') {
    callCockpit('cockpit_todos_refresh', {}, '__poll__', true);
  } else {
    state.radarStale = false;
    callCockpit('cockpit_refresh', { search_query: state.searchQuery }, '__poll__', true);
  }
}

function scheduleAutoSync(kind) {
  if (kind === 'full' || !pendingSyncKind) {
    pendingSyncKind = kind;
  }
  if (syncDebounceTimer) clearTimeout(syncDebounceTimer);
  syncDebounceTimer = setTimeout(() => {
    syncDebounceTimer = null;
    flushPendingAutoSync();
  }, 120);
}

function applySnapshot(snap) {
  if (!snap) return;
  state.loading = false;
  state.busyKey = null;
  if (snap.fast_todos_only && state.snap && !state.snap.fast_todos_only) {
    state.snap = {
      ...state.snap,
      focus: snap.focus || state.snap.focus,
      asks: snap.asks || state.snap.asks,
      todos: snap.todos || state.snap.todos,
      notice: snap.notice,
    };
  } else {
    if (!snap.fast_todos_only) state.radarStale = false;
    state.snap = snap;
  }
  if (snap.notice) state.toast = snap.notice;
  render();
  if (pendingSyncKind && !isUserEditingOrTyping()) {
    setTimeout(flushPendingAutoSync, 40);
  }
}

async function callCockpit(name, args = {}, busyKey = '__refresh__', silent = false) {
  if (!silent) {
    state.busyKey = busyKey;
    render();
  }
  try {
    let res;
    if (IS_STANDALONE) {
      const headers = { 'Content-Type': 'application/json' };
      if (AUTH_TOKEN) headers['X-Agy-Token'] = AUTH_TOKEN;
      const httpRes = await fetch('/mcp', {
        method: 'POST',
        headers,
        credentials: 'same-origin',
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: ++standaloneRpcSeq,
          method: 'tools/call',
          params: { name, arguments: args },
        }),
      });
      if (!httpRes.ok) {
        throw new Error(`HTTP ${httpRes.status} from /mcp`);
      }
      const rpcJson = await httpRes.json();
      if (rpcJson?.error) {
        throw new Error(rpcJson.error.message || 'MCP error');
      }
      res = rpcJson?.result;
    } else {
      res = await app.callServerTool({ name, arguments: args });
    }
    if (res?.structuredContent) {
      applySnapshot(res.structuredContent);
    } else if (res?.isError) {
      state.busyKey = null;
      const errTxt = res?.content?.[0]?.text || 'Tool error';
      setToast(errTxt);
    }
  } catch (err) {
    state.loading = false;
    state.busyKey = null;
    if (!silent) {
      setToast(`${err instanceof Error ? err.message : String(err)}`);
    }
  }
}

async function copyText(txt, label) {
  try {
    await navigator.clipboard.writeText(txt);
    setToast(`Copied ${label}`);
  } catch {
    setToast(txt);
  }
}

function renderRadarTopBar(snap) {
  const focus = snap?.focus || {};
  const realAsks = (snap?.asks || []).filter((a) => a.ask_id !== 'sys-close-triage');
  const triageDue = snap?.close_triage?.due && (snap?.close_triage?.candidates?.length || 0) > 0 ? 1 : 0;
  const asksCount = realAsks.length + (snap?.waiting?.length || 0) + triageDue;
  const todosCount = snap?.todos?.active_count || 0;
  const todosCap = snap?.todos?.cap || 20;
  const hudOn = Boolean(focus.hud_enabled);

  return `
    <header class="card hdr-card">
      <div class="row-between">
        <div class="hdr-brand min-w-0 flex-1">
          <span class="brand-box">🔔</span>
          <div class="min-w-0 flex-1">
            <div class="row-gap">
              <span class="hdr-title">Attention Radar</span>
              <span class="muted-xs mono">:${SERVER_PORT}</span>
              ${
                asksCount > 0
                  ? `<span class="pill pill-warn">${asksCount} Need You</span>`
                  : `<span class="pill pill-ok">✓ Clear</span>`
              }
            </div>
            ${
              focus.focus_text
                ? `<div class="anchor-line">
                     <span class="anchor-text truncate" title="${esc(focus.focus_text)}">🎯 <b>${esc(focus.focus_text)}</b> <span class="muted-xs">(${focus.focus_elapsed_mins || 0}m)</span></span>
                     <button class="btn-link" data-focus-op="clear_focus" title="Clear North-Star Focus Anchor">✕</button>
                   </div>`
                : `<div class="anchor-form">
                     <input id="inpFocusAnchor" class="inp inp-xs" placeholder="🎯 Set North-Star Focus Anchor…" value="${esc(state.focusDraft)}" />
                     <button id="btnSetFocus" class="btn btn-xs btn-primary">Lock</button>
                   </div>`
            }
          </div>
        </div>
        <div class="btn-group">
          <button id="btnToggleSettings" class="btn btn-xs ${state.settingsOpen ? 'btn-primary' : 'btn-ghost'}" title="Configure TODOS.md, active cap, opt-in auto-archive, and frontier slot cap">
            ⚙️ Settings
          </button>
          <button id="btnToggleHud" class="btn btn-xs ${hudOn ? 'btn-hud-on' : 'btn-ghost'}" title="Toggle Desktop Zero-Focus-Steal HUD (WS_EX_NOACTIVATE)">
            🖥️ HUD: ${hudOn ? 'ON' : 'OFF'}
          </button>
        </div>
      </div>

      <nav class="tabs-bar">
        <button class="tab-btn ${state.tab === 'radar' ? 'tab-active' : ''}" data-tab="radar">
          🔔 Radar &amp; Asks <span class="tab-cnt ${asksCount > 0 ? 'cnt-warn' : ''}">${asksCount}</span>
        </button>
        <button class="tab-btn ${state.tab === 'todos' ? 'tab-active' : ''}" data-tab="todos">
          ☑ Focus Todos <span class="tab-cnt">${todosCount}/${todosCap}</span>
        </button>
      </nav>
    </header>
  `;
}

function renderProjectsTopBar(snap) {
  const projs = snap?.projects || [];
  const act = snap?.active_projects_count || 0;
  const prk = snap?.parked_projects_count || 0;
  const unu = snap?.unused_projects_count || 0;
  const totalChats = snap?.total_chats_indexed || 0;
  const staleDone = snap?.stale_done_count || 0;

  return `
    <header class="card hdr-card">
      <div class="row-between">
        <div class="hdr-brand min-w-0 flex-1">
          <span class="brand-box">🗂️</span>
          <div class="min-w-0 flex-1">
            <div class="row-gap">
              <span class="hdr-title">Projects Switchboard</span>
              <span class="muted-xs mono">:${SERVER_PORT}</span>
              <span class="pill pill-ok">⚡ ${act} Active</span>
              <span class="pill pill-muted">⏸ ${prk} Parked</span>
              <span class="pill pill-muted">○ ${unu} Unused</span>
              <span class="pill pill-info">${totalChats} Chats Indexed</span>
            </div>
            <div class="muted-xs" style="margin-top:3px;">
              Toggle which of your ${projs.length} configured projects stay visible in Antigravity's Left Sidebar (1-chat floor protected) vs. cleanly parked.
            </div>
          </div>
        </div>
        <div class="btn-group">
          <button id="btnToggleSettings" class="btn btn-xs ${state.settingsOpen ? 'btn-primary' : 'btn-ghost'}" title="Configure TODOS.md, active cap, opt-in auto-archive, and frontier slot cap">
            ⚙️ Settings
          </button>
          <button id="btnSweepDone" class="btn btn-xs btn-ghost" ${state.busyKey === '__sweep__' ? 'disabled' : ''} title="Archive >5h DONE chats while preserving 1 anchor chat per Active project">
            🧹 Sweep &gt;5h Done (${staleDone})
          </button>
        </div>
      </div>
    </header>
  `;
}

function parseRecChoice(rec) {
  const low = String(rec || '').trim().toLowerCase();
  if (!low) return '';
  if (low === 'a' || low.startsWith('option a') || /^a[\s:—\-]/.test(low)) return 'a';
  if (low === 'b' || low.startsWith('option b') || /^b[\s:—\-]/.test(low)) return 'b';
  return '';
}

function renderAskCard(a) {
  const busy = state.busyKey === a.ask_id;
  const dis = busy ? 'disabled' : '';
  const noteVal = state.askNotes[a.ask_id] || '';
  const recChoice = parseRecChoice(a.recommendation);
  const detailLines = String(a.details || '')
    .replace(/\\r\\n/g, '\n')
    .replace(/\\n/g, '\n')
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  return `
    <div class="card ask-card" style="border-left: 4px solid ${esc(a.spine_hex)};">
      <div class="row-between">
        <div class="meta-line">
          <span>${esc(a.proj_icon)}</span>
          <span class="proj-name">${esc(a.project)}</span>
          ${
            a.live_waiting
              ? `<span class="pill pill-live"><span class="pulse-dot"></span> LIVE</span>`
              : `<span class="pill pill-warn">⏸ PARKED</span>`
          }
        </div>
        <button class="btn-link" data-ask-id="${esc(a.ask_id)}" data-ask-choice="dismiss" ${dis} title="Dismiss">✕</button>
      </div>
      <div class="card-title">${esc(a.question)}</div>
      ${a.context_line ? `<div class="muted-xs mono">${esc(a.context_line)}</div>` : ''}
      ${a.recommendation ? `<div class="muted-xs warn-text">★ Rec: ${esc(a.recommendation)}</div>` : ''}
      ${
        detailLines.length > 0
          ? `<div class="preview-box" style="display:flex;flex-direction:column;gap:3px;">
               ${detailLines.map((line) => `<div>${esc(line)}</div>`).join('')}
             </div>`
          : ''
      }
      <div class="ab-grid">
        <button class="btn btn-ab btn-ab-a" data-ask-id="${esc(a.ask_id)}" data-ask-choice="a" ${dis}>
          <span class="ab-tag">Option A${recChoice === 'a' ? ' ★ Recommended' : ''}</span>
          <span>${esc(a.option_a)}</span>
        </button>
        <button class="btn btn-ab btn-ab-b" data-ask-id="${esc(a.ask_id)}" data-ask-choice="b" ${dis}>
          <span class="ab-tag">Option B${recChoice === 'b' ? ' ★ Recommended' : ''}</span>
          <span>${esc(a.option_b)}</span>
        </button>
      </div>
      <div class="row-gap">
        <input class="inp inp-xs flex-1" data-ask-note="${esc(a.ask_id)}" placeholder="Optional 1-line steering note…" value="${esc(noteVal)}" />
        ${
          a.live_waiting
            ? `<button class="btn btn-xs btn-ghost" data-ask-id="${esc(a.ask_id)}" data-ask-choice="park" ${dis}>⏸ Park</button>`
            : ''
        }
      </div>
    </div>
  `;
}

function renderCloseTriageCard(triage) {
  const cands = triage?.candidates || [];
  if (!cands.length || (!triage?.due && !state.showManualTriage)) return '';
  const busy = state.busyKey === '__close_triage__';
  const dis = busy ? 'disabled' : '';
  const selectedIds = cands.filter((c) => !state.triageUnchecked[c.id]).map((c) => c.id);

  return `
    <section class="section">
      <div class="card ask-card" style="border-left: 4px solid #38bdf8;">
        <div class="row-between">
          <div class="meta-line">
            <span>🧹</span>
            <span class="proj-name">Close Idle Chats? (${cands.length} untouched &ge; 1h)</span>
            <span class="pill pill-info">${triage?.due ? '4h Check' : 'On-Demand'}</span>
          </div>
          <button id="btnTriageSnoozeTop" class="btn-link" ${dis} title="Snooze 4h">✕</button>
        </div>
        <div class="muted-xs">
          Only <b>✓[DONE]</b> &amp; <b>💬[CHAT]</b> idle &ge; 1h are listed (<b>⚡WORK / 📐PLAN / 📋TODO / ⏸HOLD</b> exempt • Active 1-chat floor protected).
        </div>
        <div class="stack">
          ${cands.map((c) => {
            const checked = !state.triageUnchecked[c.id];
            return `
              <div class="compact-row" style="border-left: 3px solid ${esc(c.spine_hex)};">
                <button class="chk-btn" data-triage-chk="${esc(c.id)}" ${dis} title="${checked ? 'Uncheck to keep visible' : 'Check to close & archive'}">
                  ${checked ? '✓' : '○'}
                </button>
                <div class="min-w-0 flex-1">
                  <div class="compact-title truncate">${esc(c.proj_icon)} <span class="mono muted-xs">${esc(c.status_badge)}</span> ${esc(c.topic)}</div>
                  <div class="muted-xs">${esc(c.proj_name)} • ${esc(c.age_label)}</div>
                </div>
                <button class="btn btn-xs btn-ghost" data-copy-conv="${esc(c.id)}" data-copy-title="${esc(c.full_title)}" title="Copy conversation:// link">🔗</button>
              </div>
            `;
          }).join('')}
        </div>
        <div class="row-between" style="padding-top: 4px;">
          <button id="btnTriageCloseSelected" class="btn btn-xs btn-primary" ${dis || selectedIds.length === 0 ? 'disabled' : ''}>
            ✓ Close &amp; Archive (${selectedIds.length})
          </button>
          <button id="btnTriageSnooze" class="btn btn-xs btn-ghost" ${dis}>
            ⏳ Snooze 4h
          </button>
        </div>
      </div>
    </section>
  `;
}

function fmtTok(n) {
  const v = Number(n || 0);
  if (v >= 1_000_000_000) return `${(v / 1_000_000_000).toFixed(2)}B`;
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(2)}M`;
  if (v >= 1_000) return `${(v / 1_000).toFixed(1)}K`;
  return String(v);
}

function fmtWinPreset(mins) {
  const m = Number(mins || 10);
  if (m === 60) return '1h';
  if (m === 240) return '4h';
  return '10m';
}

function fmtWinPresetLong(mins) {
  const m = Number(mins || 10);
  if (m === 60) return '1 hour';
  if (m === 240) return '4 hours';
  return '10 minutes';
}

function fmtAgeShort(secs) {
  const s = Math.max(0, Math.floor(Number(secs || 0)));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return m === 0 ? `${h}h ago` : `${h}h ${m}m ago`;
}

function renderTokenBurnCard(burn) {
  if (!burn) return '';
  const g = burn.guardrail || {};
  const status = g.status || 'GREEN_OK';
  const activeCarbon = g.active_carbon_count || 0;
  const cap = g.carbon_chat_cap || 2;
  const winMins = g.active_window_mins || 10;
  const winLabel = fmtWinPreset(winMins);
  const winLong = fmtWinPresetLong(winMins);
  const isAlarm = status === 'RED_CARBON_ALARM';
  const pillCls = isAlarm
    ? 'pill-danger'
    : status === 'YELLOW_CARBON_FULL'
      ? 'pill-warn'
      : 'pill-ok';
  const borderCol = isAlarm
    ? '#ef4444'
    : status === 'YELLOW_CARBON_FULL'
      ? '#f59e0b'
      : '#22c55e';
  const activeChats = (burn.active_chats && burn.active_chats.length > 0) ? burn.active_chats : (burn.active_carbon_chats || []);
  const activeTotal = Math.max(g.active_chats_10m || 0, activeChats.length, activeCarbon);
  const w5 = burn.win_5h || {};
  const w24 = burn.win_24h || {};
  const w7 = burn.win_7d || {};
  const wAll = burn.win_all || {};
  const models = burn.models_24h || [];
  const compact = burn.compact_candidates || [];
  const open = isAlarm || Boolean(state.openSections.burn);
  const busy = state.busyKey === '__burn__' ? 'disabled' : '';

  return `
    <section class="card collapsible" style="border-left: 3px solid ${borderCol};">
      <div class="row-between" style="padding: 8px 10px 8px 12px;">
        <button class="collapse-btn" style="padding: 0; width: auto; flex: 1; justify-content: flex-start; gap: 7px;" data-collapse="burn">
          <span class="pill ${pillCls}">${isAlarm ? '⚠' : '●'} Act:${activeTotal} (&le;${winLabel}) • Frontier:${activeCarbon}/${cap}</span>
          <span class="mono muted-xs">• 5h <b>${w5.turns || 0}t</b> (${Number(w5.cache_hit_pct || 0).toFixed(0)}% hit)</span>
          ${compact.length > 0 ? `<span class="pill pill-warn">⚡ ${compact.length} /compact</span>` : ''}
        </button>
        <div class="btn-group">
          <select id="selActiveWindow" class="inp inp-select-xs" ${busy} title="Active chats time window (Frontier alarm stays ≤10m)">
            <option value="10" ${winMins === 10 ? 'selected' : ''}>10 min</option>
            <option value="60" ${winMins === 60 ? 'selected' : ''}>1 hour</option>
            <option value="240" ${winMins === 240 ? 'selected' : ''}>4 hours</option>
          </select>
          <button class="btn btn-xs btn-ghost" data-carbon-cap="${Math.max(1, cap - 1)}" ${busy || cap <= 1 ? 'disabled' : ''} title="Decrease Frontier slot cap">−</button>
          <span class="muted-xs mono" title="Max concurrent Frontier chats (Carbon / Neon High / Opus)">cap:${cap}</span>
          <button class="btn btn-xs btn-ghost" data-carbon-cap="${Math.min(10, cap + 1)}" ${busy || cap >= 10 ? 'disabled' : ''} title="Increase Frontier slot cap">+</button>
          <button class="btn-link muted-xs" data-collapse="burn">${open ? '▾' : '▸'}</button>
        </div>
      </div>
      ${
        open
          ? `<div class="collapse-body">
              ${
                activeChats.length > 0
                  ? `<div class="stack" style="gap: 4px;">
                      <div class="muted-xs bold ${isAlarm ? 'warn-text' : ''}">
                        ${isAlarm ? `⚠ Frontier Slot Limit (Act:${activeTotal} &le;${winLabel} • Frontier ${activeCarbon}/${cap} &le;10m) — move sub-tasks to a fast model:` : `Active Chats &le;${winLabel} (${activeTotal} total • Frontier ${activeCarbon}/${cap} &le;10m):`}
                      </div>
                      <div class="stack active-chats-scroll" style="gap: 4px;">
                      ${activeChats
                        .map((c) => {
                          const ageS = Number(c.last_turn_age_secs || 0);
                          const ageLabel = fmtAgeShort(ageS);
                          const rowBorder = c.is_carbon ? borderCol : '#38bdf8';
                          const isSelected = state.selectedActiveChatId === c.conversation_id;
                          const selMark = isSelected ? '<span class="live-text bold" style="margin-right:3px;">▸</span>' : '';
                          const tags = `${selMark}${c.is_carbon ? '<span class="pill pill-warn" style="padding:0 4px;font-size:10px;">C</span> ' : ''}${c.is_running ? '<span class="live-text bold" style="font-size:10px;">● LIVE</span> ' : ''}`;
                          const evSuffix = c.events_10m && c.events_10m !== c.turns_10m ? ` (${c.events_10m}ev)` : '';
                          const childCnt = Number(c.running_child_count || 0);
                          const children = Array.isArray(c.running_children) ? c.running_children : [];
                          const childrenOpen = childCnt > 0 && Boolean(state.expandedChildChats[c.conversation_id]);
                          const childPill = childCnt > 0
                            ? `<button class="btn btn-xs btn-ghost" style="padding:0 6px;border-color:rgba(56,189,248,0.55);color:#bae6fd;" data-toggle-chat-children="${esc(c.conversation_id)}" title="Show / hide running child subagents">${childrenOpen ? '▾' : '▸'} ${childCnt} child</button>`
                            : '';
                          const childList = childrenOpen && children.length > 0
                            ? `<div class="stack" style="gap:2px;margin-top:4px;padding-left:12px;border-left:1px solid rgba(100,116,139,0.45);">
                                ${children
                                  .map(
                                    (ch) => `
                                  <div class="row-between muted-xs mono" style="gap:6px;">
                                    <span class="truncate flex-1">↳ <b>${esc(ch.agent_name || 'child')}</b> ${esc(ch.label)}</span>
                                    <span>${esc(ch.model || 'Pending')}</span>
                                    <span class="live-text">RUN</span>
                                  </div>`
                                  )
                                  .join('')}
                              </div>`
                            : '';
                          return `
                        <div class="compact-row active-chat-row ${isSelected ? 'active-chat-selected' : ''}" data-select-active-chat="${esc(c.conversation_id)}" style="border-left: 2px solid ${rowBorder};flex-direction:column;align-items:stretch;">
                          <div class="row-between" style="gap:6px;width:100%;">
                            <div class="min-w-0 flex-1">
                              <div class="compact-title truncate">${tags}${esc(c.label)}</div>
                              <div class="muted-xs mono">${esc(c.model)}${c.is_running ? ' • LIVE' : ''} • ${c.turns_10m}t${evSuffix} in ${winLabel} • ${ageLabel}</div>
                            </div>
                            <div class="btn-group">
                              ${childPill}
                              <button class="btn btn-xs btn-ghost" data-copy-conv="${esc(c.conversation_id)}" data-copy-title="${esc(c.label)}" title="Copy conversation:// link">🔗</button>
                            </div>
                          </div>
                          ${childList}
                        </div>`;
                        })
                        .join('')}
                      </div>
                    </div>`
                  : `<div class="muted-xs">✓ Zero top-level chats active in the last ${winLong} (${burn.transcript_files || 0} transcripts, ${burn.scan_elapsed_ms || 0}ms).</div>`
              }
              <table class="burn-table mono">
                <thead>
                  <tr><th>Win</th><th class="r">Turns</th><th class="r">Fresh</th><th class="r">Cache</th><th class="r">Hit%</th><th class="r">Out</th><th class="r" title="Weighted effective tokens">Eff</th></tr>
                </thead>
                <tbody>
                  ${[
                    ['5h', w5],
                    ['24h', w24],
                    [`${burn.days_window || 7}d`, w7],
                    ['all', wAll],
                  ]
                    .map(
                      ([k, b]) => `
                    <tr>
                      <td><b>${esc(k)}</b></td>
                      <td class="r">${b.turns || 0}</td>
                      <td class="r">${fmtTok(b.fresh_in)}</td>
                      <td class="r">${fmtTok(b.cache_read)}</td>
                      <td class="r">${Number(b.cache_hit_pct || 0).toFixed(1)}%</td>
                      <td class="r">${fmtTok(b.out)}</td>
                      <td class="r"><b>${Number(b.api_equiv_usd || 0).toFixed(1)}</b></td>
                    </tr>`
                    )
                    .join('')}
                </tbody>
              </table>
              ${
                models.length > 0
                  ? `<div class="stack" style="gap: 4px; padding-top: 3px;">
                      <div class="muted-xs bold">Last 24h by Model (Carbon share: ${Number(g.carbon_24h_weight_pct || 0).toFixed(1)}%)</div>
                      ${models
                        .slice(0, 6)
                        .map(
                          (m) => `
                        <div class="row-between mono" style="font-size: 11px;">
                          <span class="truncate flex-1">${esc(m.model)}</span>
                          <span class="muted-xs">${m.turns}t</span>
                          <span>${Number(m.weight_pct || 0).toFixed(1)}%</span>
                          <b>${Number(m.api_equiv_usd || 0).toFixed(1)}wt</b>
                        </div>`
                        )
                        .join('')}
                    </div>`
                  : ''
              }
              ${
                compact.length > 0
                  ? `<div class="stack" style="gap: 4px; padding-top: 3px;">
                      <div class="muted-xs bold warn-text">⚡ /compact Candidates (&lt;24h, &ge;50t or &ge;150K avg ctx)</div>
                      ${compact
                        .map(
                          (c) => `
                        <div class="compact-row" style="border-left: 2px solid #f59e0b;">
                          <div class="min-w-0 flex-1">
                            <div class="compact-title truncate">${esc(c.label)}</div>
                            <div class="muted-xs mono">${c.turns}t (C:${c.carbon_turns}) • avg ${fmtTok(c.avg_context)} • ${Number(c.api_equiv_usd || 0).toFixed(1)}wt</div>
                          </div>
                          <button class="btn btn-xs btn-ghost" data-copy-conv="${esc(c.conversation_id)}" data-copy-title="${esc(c.label)}" title="Copy conversation:// link">🔗</button>
                        </div>`
                        )
                        .join('')}
                    </div>`
                  : ''
              }
            </div>`
          : ''
      }
    </section>
  `;
}

function renderRadarTab(snap) {
  const asks = (snap?.asks || []).filter((a) => a.ask_id !== 'sys-close-triage');
  const triage = snap?.close_triage || { due: false, candidates: [] };
  const waiting = snap?.waiting || [];
  const running = snap?.running || [];
  const parked = snap?.parked_threads || [];
  const lsErr = snap?.ls_error;

  const closeTriageHtml = renderCloseTriageCard(triage);
  const tokenBurnHtml = renderTokenBurnCard(snap?.token_burn);

  const asksHtml = asks.length
    ? `<section class="section">
         <div class="section-hdr"><span class="section-label live-text">⚡ Agent A/B Decisions (${asks.length})</span></div>
         <div class="stack">${asks.map(renderAskCard).join('')}</div>
       </section>`
    : '';

  const waitingHtml = waiting.length === 0
    ? `<div class="card empty-card">
         <div class="ok-title">✓ Zero Chats Waiting On You</div>
         <div class="muted-xs">Deep-focus or recharge guilt-free.</div>
       </div>`
    : waiting.map((t) => {
        const dis = state.busyKey === t.id ? 'disabled' : '';
        return `
          <div class="card waiting-card" style="border-left: 4px solid ${esc(t.spine_hex)};">
            <div class="row-between">
              <div class="meta-line">
                <span>${esc(t.proj_icon)}</span>
                <span class="proj-name">${esc(t.proj_name)}</span>
                <span>•</span>
                <span class="mono">${esc(t.status_badge)}</span>
                <span>•</span>
                <span>${esc(t.age_label)}</span>
              </div>
              <span class="pill ${t.has_error_tail ? 'pill-danger' : 'pill-warn'}">${esc(t.ask_type)}</span>
            </div>
            <div class="card-title">${esc(t.topic)}</div>
            <div class="preview-box">“${esc(t.preview)}”</div>
            <div class="row-between">
              <div class="btn-group">
                <button class="btn btn-xs ${t.pinned ? 'btn-pin-active' : 'btn-primary'}" data-thread-id="${esc(t.id)}" data-thread-act="toggle_pin" ${dis}>
                  📌 ${t.pinned ? 'Pinned' : 'Pin Top'}
                </button>
                <button class="btn btn-xs btn-ghost" data-copy-conv="${esc(t.id)}" data-copy-title="${esc(t.full_title)}">🔗 Link</button>
              </div>
              <div class="btn-group">
                <button class="btn btn-xs btn-ghost" data-thread-id="${esc(t.id)}" data-thread-act="todo" ${dis} title="Queue as clean spec-ready TODO">📋 Todo</button>
                <button class="btn btn-xs btn-ghost" data-thread-id="${esc(t.id)}" data-thread-act="hold" ${dis}>⏸ Hold</button>
                <button class="btn btn-xs btn-ghost" data-thread-id="${esc(t.id)}" data-thread-act="done" ${dis} title="Stage 1 Soft Done (stays visible for review)">✓ Done</button>
                <button class="btn btn-xs btn-done" data-thread-id="${esc(t.id)}" data-thread-act="close" ${dis} title="Stage 2 Confirmed Close (archive immediately, 1-chat floor safe)">✓ Close</button>
              </div>
            </div>
          </div>
        `;
      }).join('');

  return `
    ${lsErr ? `<div class="card warn-card muted-xs">⚠️ ${esc(lsErr)}</div>` : ''}
    ${tokenBurnHtml}
    ${asksHtml}
    ${closeTriageHtml}
    <section class="section">
      <div class="section-hdr">
        <span class="section-label warn-text">● Waiting On Your Reply (${waiting.length})</span>
        ${
          state.canMessageChat && waiting.length > 0
            ? `<button id="btnDropLinks" class="btn btn-xs btn-ghost">💬 Drop Jump Links</button>`
            : ''
        }
      </div>
      <div class="stack">${waitingHtml}</div>
    </section>

    <section class="card collapsible">
      <button class="collapse-btn" data-collapse="running">
        <span><span class="pulse-dot"></span> ⚡ Running Automatically (${running.length})</span>
        <span class="muted-xs">${state.openSections.running ? '▾' : '▸'}</span>
      </button>
      ${
        state.openSections.running
          ? `<div class="collapse-body">${
              running.length === 0
                ? `<div class="muted-xs">No active background turns.</div>`
                : running.map((t) => `
                    <div class="compact-row" style="border-left: 3px solid ${esc(t.spine_hex)};">
                      <div class="min-w-0 flex-1">
                        <div class="compact-title">${esc(t.proj_icon)} ${esc(t.topic)} <span class="muted-xs">(${esc(t.proj_name)})</span></div>
                      </div>
                      <span class="pill pill-info">Running</span>
                    </div>`).join('')
            }</div>`
          : ''
      }
    </section>

    <section class="card collapsible">
      <button class="collapse-btn" data-collapse="parked">
        <span class="muted-inline">📋 Queued &amp; ⏸️ Parked Threads (${parked.length})</span>
        <span class="muted-xs">${state.openSections.parked ? '▾' : '▸'}</span>
      </button>
      ${
        state.openSections.parked
          ? `<div class="collapse-body">${
              parked.length === 0
                ? `<div class="muted-xs">No quiet open threads.</div>`
                : parked.map((t) => `
                    <div class="compact-row" style="border-left: 3px solid ${esc(t.spine_hex)};">
                      <div class="min-w-0 flex-1">
                        <div class="compact-title">${esc(t.proj_icon)} <span class="mono muted-xs">${esc(t.status_badge)}</span> ${esc(t.topic)}</div>
                        <div class="muted-xs truncate">${esc(t.preview)}</div>
                      </div>
                      <div class="btn-group">
                        <button class="btn btn-xs btn-ghost" data-thread-id="${esc(t.id)}" data-thread-act="work">↑ Work</button>
                        <button class="btn btn-xs btn-ghost" data-thread-id="${esc(t.id)}" data-thread-act="done" title="Soft Done (keep visible)">✓</button>
                        <button class="btn btn-xs btn-done" data-thread-id="${esc(t.id)}" data-thread-act="close" title="Confirmed Close (archive now)">✕ Close</button>
                      </div>
                    </div>`).join('')
            }</div>`
          : ''
      }
    </section>

    <footer class="footer-bar">
      <span class="muted-xs">✓ ${snap?.done_visible_count || 0} recent DONE visible (1-chat floor protected)</span>
      <div class="btn-group">
        ${
          !triage.due && (triage.candidates?.length || 0) > 0
            ? `<button id="btnToggleManualTriage" class="btn btn-xs btn-ghost" title="Review >=1h idle DONE & CHAT threads now">
                 🧹 &ge;1h Idle (${triage.candidates.length})
               </button>`
            : ''
        }
        <button id="btnSweepDone" class="btn btn-xs btn-ghost" ${state.busyKey === '__sweep__' ? 'disabled' : ''}>
          🧹 Sweep &gt;5h Done (${snap?.stale_done_count || 0})
        </button>
      </div>
    </footer>
  `;
}

const SPINE_PALETTE = [
  { icon: '🔴', hex: '#ef4444' },
  { icon: '🟠', hex: '#f97316' },
  { icon: '🟡', hex: '#eab308' },
  { icon: '🟢', hex: '#22c55e' },
  { icon: '🔵', hex: '#38bdf8' },
  { icon: '🟣', hex: '#a855f7' },
  { icon: '🟤', hex: '#d97706' },
];

function renderSettingsPanel(snap) {
  if (!state.settingsOpen) return '';
  const focus = snap?.focus || {};
  const tdVal = state.settingsTodosDraft !== null ? state.settingsTodosDraft : (focus.todos_path || '');
  const capVal = Number(focus.todo_cap || 20);
  const autoArc = Boolean(focus.auto_archive_done);
  const triageOn = Boolean(focus.close_triage_enabled);
  const slotCap = Number(snap?.token_burn?.guardrail?.carbon_chat_cap || 2);

  return `
    <section class="card stack" style="border-color: rgba(56, 189, 248, 0.35);">
      <div class="row-between">
        <span class="section-label">⚙️ Local Settings (saved to ~/.agy-cockpit/cockpit.db)</span>
        <button id="btnCloseSettings" class="btn-link">✕</button>
      </div>
      <div class="row-gap">
        <span class="muted-xs" style="min-width:92px;">TODOS.md path</span>
        <input id="inpSettingsTodosPath" class="inp inp-xs flex-1 mono" value="${esc(tdVal)}" placeholder="~/.agy-cockpit/TODOS.md" />
        <button id="btnSaveTodosPath" class="btn btn-xs btn-primary">Save</button>
      </div>
      <div class="row-between">
        <div class="row-gap">
          <span class="muted-xs">Todo active cap:</span>
          <select id="selSettingsTodoCap" class="inp inp-select-xs">
            ${[10, 20, 50, 100].map((v) => `<option value="${v}" ${capVal === v ? 'selected' : ''}>${v}</option>`).join('')}
          </select>
        </div>
        <div class="row-gap">
          <span class="muted-xs">Frontier slot cap:</span>
          <select id="selSettingsSlotCap" class="inp inp-select-xs">
            ${[1, 2, 3, 4, 5, 6, 8, 10].map((v) => `<option value="${v}" ${slotCap === v ? 'selected' : ''}>${v}</option>`).join('')}
          </select>
        </div>
      </div>
      <div class="row-between">
        <button id="btnToggleAutoArchive" class="btn btn-xs ${autoArc ? 'btn-hud-on' : 'btn-ghost'}" title="Background sweep archives >5h DONE chats while protecting the Active 1-chat floor">
          Auto-Archive &gt;5h DONE: ${autoArc ? 'ON' : 'OFF'}
        </button>
        <button id="btnToggleCloseTriage" class="btn btn-xs ${triageOn ? 'btn-hud-on' : 'btn-ghost'}" title="Prompt every 4h to close explicitly tagged DONE/CHAT threads idle >=1h">
          4h Idle Close-Triage: ${triageOn ? 'ON' : 'OFF'}
        </button>
      </div>
    </section>
  `;
}

function renderProjectsTab(snap) {
  const projs = snap?.projects || [];
  const srch = snap?.search;
  const filtered = projs.filter((p) => state.projFilter === 'all' || p.lifecycle === state.projFilter);

  const searchResultsHtml = srch
    ? `<section class="card stack">
         <div class="row-between">
           <span class="section-label">🔍 Search “${esc(srch.query)}” (${srch.matched_chats.length} chats, ${srch.matched_projects.length} projects)</span>
           <span class="pill pill-info mono">⚡ ${(srch.elapsed_us / 1000).toFixed(1)} ms</span>
         </div>
         ${
           srch.matched_chats.length === 0
             ? `<div class="muted-xs">No matching conversations in conversation_summaries.db.</div>`
             : srch.matched_chats.slice(0, 20).map((h) => `
                 <div class="compact-row" style="border-left: 3px solid ${esc(h.spine_hex)};">
                   <div class="min-w-0 flex-1">
                     <div class="compact-title">${esc(h.proj_icon)} ${esc(h.title || 'Untitled')} <span class="muted-xs">(${esc(h.proj_name)} • ${h.step_count} steps${h.archived ? ' • Archived' : ''})</span></div>
                     <div class="muted-xs truncate">${esc(h.preview)}</div>
                   </div>
                   <div class="btn-group">
                     ${
                       h.archived
                         ? `<button class="btn btn-xs btn-primary" data-thread-id="${esc(h.conversation_id)}" data-thread-act="unarchive" title="Restore to Left Sidebar">Unarchive</button>`
                         : ''
                     }
                     <button class="btn btn-xs btn-ghost" data-copy-conv="${esc(h.conversation_id)}" data-copy-title="${esc(h.title || h.conversation_id)}">🔗 Link</button>
                   </div>
                 </div>`).join('')
         }
       </section>`
    : '';

  return `
    <div class="card stack">
      <div class="row-gap">
        <input id="inpProjSearch" class="inp flex-1" placeholder="🔍 Search all ${projs.length} projects &amp; ${snap?.total_chats_indexed || 0} chats (<15ms FTS5)…" value="${esc(state.searchQuery)}" />
        <button id="btnRunSearch" class="btn btn-primary">Search</button>
        ${state.searchQuery ? `<button id="btnClearSearch" class="btn btn-ghost">✕</button>` : ''}
      </div>
      <div class="row-between">
        <div class="segmented">
          <button class="seg-btn ${state.projFilter === 'active' ? 'seg-active' : ''}" data-pfilter="active">Active (${snap?.active_projects_count || 0})</button>
          <button class="seg-btn ${state.projFilter === 'parked' ? 'seg-active' : ''}" data-pfilter="parked">Parked (${snap?.parked_projects_count || 0})</button>
          <button class="seg-btn ${state.projFilter === 'unused' ? 'seg-active' : ''}" data-pfilter="unused">Unused (${snap?.unused_projects_count || 0})</button>
          <button class="seg-btn ${state.projFilter === 'all' ? 'seg-active' : ''}" data-pfilter="all">All (${projs.length})</button>
        </div>
      </div>
    </div>

    ${searchResultsHtml}

    <div class="${state.viewMode === 'projects' ? 'proj-grid' : 'stack'}">
      ${filtered.length === 0 ? `<div class="card empty-card"><div class="card-title-sm">No ${esc(state.projFilter === 'all' ? '' : state.projFilter + ' ')}projects found</div><div class="muted-xs">Open a workspace in Antigravity or switch the filter tab above to All.</div></div>` : filtered.map((p) => {
        const dis = state.busyKey === p.agy_project_id ? 'disabled' : '';
        const isAct = p.lifecycle === 'active';
        const pickerOpen = state.colorPickerProjId === p.agy_project_id;
        return `
          <div class="card proj-card" style="border-left: 4px solid ${esc(p.spine_hex)};">
            <div class="row-between">
              <div class="min-w-0 flex-1">
                <div class="row-gap">
                  <button class="btn-link" style="padding:0 2px;font-size:14px;" data-toggle-color-picker="${esc(p.agy_project_id)}" title="Pick project color spine">${esc(p.color_icon)}</button>
                  <span class="card-title-sm">${esc(p.name)}</span>
                  <span class="pill ${isAct ? 'pill-ok' : 'pill-muted'}">${esc(p.lifecycle.toUpperCase())}</span>
                  ${p.waiting_chats > 0 ? `<span class="pill pill-warn">${p.waiting_chats} waiting</span>` : ''}
                  ${p.running_chats > 0 ? `<span class="pill pill-info">${p.running_chats} running</span>` : ''}
                </div>
                ${
                  pickerOpen
                    ? `<div class="row-gap" style="margin:4px 0 2px;">
                         ${SPINE_PALETTE.map((c) => `<button class="btn-link" style="padding:2px 4px;font-size:15px;border-radius:5px;${c.hex.toLowerCase() === String(p.spine_hex || '').toLowerCase() ? 'outline:1px solid #38bdf8;' : ''}" data-pick-proj-color="${esc(p.agy_project_id)}" data-pick-icon="${esc(c.icon)}" data-pick-hex="${esc(c.hex)}" title="Set ${esc(c.hex)}">${esc(c.icon)}</button>`).join('')}
                       </div>`
                    : ''
                }
                <div class="muted-xs truncate mono">${esc(p.workspace_path || p.agy_project_id)}</div>
                <div class="muted-xs">
                  <b>${p.visible_chats}</b> in sidebar / <b>${p.total_chats}</b> total chats
                  ${p.latest_title ? ` • Latest: “${esc(p.latest_title.slice(0, 46))}”` : ''}
                </div>
              </div>
              <div class="btn-group">
                ${
                  isAct
                    ? `<button class="btn btn-xs btn-ghost" data-proj-id="${esc(p.agy_project_id)}" data-proj-state="parked" ${dis} title="Archive idle chats so resting project hides from Left Sidebar">⏸ Park</button>`
                    : `<button class="btn btn-xs btn-primary" data-proj-id="${esc(p.agy_project_id)}" data-proj-state="active" ${dis} title="Unarchive latest anchor chat & enforce 1-chat floor in Left Sidebar">⚡ Activate</button>`
                }
              </div>
            </div>
          </div>
        `;
      }).join('')}
    </div>
  `;
}

function renderStandaloneNav() {
  if (!IS_STANDALONE) return '';
  const items = [
    ['radar', '🔔 Attention Radar'],
    ['projects', '🗂️ Projects Switchboard'],
    ['todos', '✓ Todos Workspace'],
  ];
  return `
    <nav class="standalone-nav" aria-label="AgyCockpit views">
      <div class="standalone-brand">
        <span>AgyCockpit</span>
        <span class="muted-xs mono">:${SERVER_PORT}</span>
      </div>
      <div class="standalone-tabs">
        ${items
          .map(
            ([view, label]) =>
              `<button class="btn btn-xs ${state.viewMode === view ? 'btn-primary' : 'btn-ghost'}" data-nav-view="${view}">${label}</button>`
          )
          .join('')}
      </div>
    </nav>
  `;
}

function render() {
  const root = document.getElementById('app');
  if (!root) return;
  const snap = state.snap;
  const isProjectsView = state.viewMode === 'projects';
  const isTodosView = state.viewMode === 'todos';

  let topBar = '';
  if (isProjectsView) topBar = renderProjectsTopBar(snap);
  else if (isTodosView) topBar = renderTodosTopBar(snap, state, SERVER_PORT);
  else topBar = renderRadarTopBar(snap);

  let tabBody = '';
  if (state.loading && !snap) {
    const label = isProjectsView ? 'Projects Switchboard' : isTodosView ? 'Todo Checklist' : 'Attention Radar';
    tabBody = `<div class="card empty-card"><div class="card-title-sm">Connecting to AgyCockpit :${SERVER_PORT} ${label}…</div></div>`;
  } else if (isProjectsView) {
    tabBody = renderProjectsTab(snap);
  } else if (isTodosView || state.tab === 'todos') {
    tabBody = renderTodosWorkspace(snap, state);
  } else {
    tabBody = renderRadarTab(snap);
  }

  const shellClass = isProjectsView ? 'shell-wide' : isTodosView ? 'shell-todos' : 'shell';

  root.innerHTML = `
    <div class="${shellClass}">
      ${renderStandaloneNav()}
      ${topBar}
      ${renderSettingsPanel(snap)}
      ${
        state.toast
          ? `<div class="toast"><span class="truncate">${esc(state.toast)}</span><div class="btn-group">${state.undoDropItem ? `<button id="btnUndoDrop" class="btn btn-xs btn-primary">↩ Undo</button>` : ''}<button id="btnCloseToast" class="btn-link">✕</button></div></div>`
          : ''
      }
      ${tabBody}
    </div>
  `;

  root.querySelectorAll('[data-nav-view]').forEach((b) => {
    b.addEventListener('click', () => {
      const next = b.getAttribute('data-nav-view');
      if (!next || next === state.viewMode) return;
      state.viewMode = next;
      state.tab = next;
      const titles = {
        radar: 'Attention Radar',
        projects: 'Projects Switchboard',
        todos: 'Todos Workspace',
      };
      document.title = titles[next] || 'AgyCockpit';
      if (typeof window !== 'undefined' && window.history?.replaceState) {
        window.history.replaceState(null, '', `/ui/${next}`);
      }
      render();
      if (next !== 'todos' && (!state.snap || state.snap.fast_todos_only)) {
        callCockpit('cockpit_refresh', { search_query: state.searchQuery });
      }
    });
  });

  document.getElementById('btnCloseToast')?.addEventListener('click', () => {
    state.undoDropItem = null;
    setToast('');
  });
  document.getElementById('btnUndoDrop')?.addEventListener('click', () => {
    const item = state.undoDropItem;
    state.undoDropItem = null;
    if (!item) return;
    callCockpit('cockpit_todos', {
      op: 'add',
      text: item.text,
      top_focus: Boolean(item.top_focus),
      target_project_id: item.target_project_id || '',
    }, '__undo_drop__');
  });
  document.getElementById('btnToggleSettings')?.addEventListener('click', () => {
    state.settingsOpen = !state.settingsOpen;
    if (!state.settingsOpen) state.settingsTodosDraft = null;
    render();
  });
  document.getElementById('btnCloseSettings')?.addEventListener('click', () => {
    state.settingsOpen = false;
    state.settingsTodosDraft = null;
    render();
  });
  const inpTodosCfg = document.getElementById('inpSettingsTodosPath');
  inpTodosCfg?.addEventListener('input', (e) => { state.settingsTodosDraft = e.target.value; });
  document.getElementById('btnSaveTodosPath')?.addEventListener('click', () => {
    const nextPath = (state.settingsTodosDraft ?? state.snap?.focus?.todos_path ?? '').trim();
    state.settingsTodosDraft = null;
    callCockpit('cockpit_config', { todos_path: nextPath }, '__cfg__');
  });
  document.getElementById('selSettingsTodoCap')?.addEventListener('change', (e) => {
    callCockpit('cockpit_config', { todo_cap: Number(e.target.value) }, '__cfg__');
  });
  document.getElementById('selSettingsSlotCap')?.addEventListener('change', (e) => {
    callCockpit('cockpit_token_burn_refresh', { cap: Number(e.target.value) }, '__burn__');
  });
  document.getElementById('btnToggleAutoArchive')?.addEventListener('click', () => {
    const next = !Boolean(state.snap?.focus?.auto_archive_done);
    callCockpit('cockpit_config', { auto_archive_done: next }, '__cfg__');
  });
  document.getElementById('btnToggleCloseTriage')?.addEventListener('click', () => {
    const next = !Boolean(state.snap?.focus?.close_triage_enabled);
    callCockpit('cockpit_config', { close_triage_enabled: next }, '__cfg__');
  });
  root.querySelectorAll('[data-toggle-color-picker]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const pid = btn.getAttribute('data-toggle-color-picker');
      state.colorPickerProjId = state.colorPickerProjId === pid ? null : pid;
      render();
    });
  });
  root.querySelectorAll('[data-pick-proj-color]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const pid = btn.getAttribute('data-pick-proj-color');
      const icon = btn.getAttribute('data-pick-icon');
      const hex = btn.getAttribute('data-pick-hex');
      state.colorPickerProjId = null;
      callCockpit(
        'cockpit_config',
        { projects: [{ agy_project_id: pid, color_icon: icon, spine_hex: hex }] },
        pid
      );
    });
  });
  document.getElementById('btnToggleHud')?.addEventListener('click', () => {
    const next = !Boolean(state.snap?.focus?.hud_enabled);
    callCockpit('cockpit_focus', { op: 'set_hud', hud_enabled: next }, '__hud__');
  });

  const inpFocus = document.getElementById('inpFocusAnchor');
  inpFocus?.addEventListener('input', (e) => { state.focusDraft = e.target.value; });
  inpFocus?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && state.focusDraft.trim()) {
      const txt = state.focusDraft.trim();
      state.focusDraft = '';
      callCockpit('cockpit_focus', { op: 'set_focus', text: txt }, '__focus__');
    }
  });
  document.getElementById('btnSetFocus')?.addEventListener('click', () => {
    if (!state.focusDraft.trim()) return;
    const txt = state.focusDraft.trim();
    state.focusDraft = '';
    callCockpit('cockpit_focus', { op: 'set_focus', text: txt }, '__focus__');
  });

  root.querySelectorAll('[data-focus-op]').forEach((b) => {
    b.addEventListener('click', () =>
      callCockpit('cockpit_focus', { op: b.getAttribute('data-focus-op') }, '__focus__')
    );
  });
  root.querySelectorAll('[data-tab]').forEach((b) => {
    b.addEventListener('click', () => {
      const nextTab = b.getAttribute('data-tab');
      state.tab = nextTab;
      render();
      if (nextTab === 'radar' && (state.snap?.fast_todos_only || state.radarStale)) {
        state.radarStale = false;
        callCockpit('cockpit_refresh', { search_query: state.searchQuery }, '__poll__', true);
      }
    });
  });
  root.querySelectorAll('[data-collapse]').forEach((b) => {
    b.addEventListener('click', () => {
      const k = b.getAttribute('data-collapse');
      state.openSections[k] = !state.openSections[k];
      render();
    });
  });

  root.querySelectorAll('[data-ask-note]').forEach((inp) => {
    inp.addEventListener('input', (e) => {
      state.askNotes[inp.getAttribute('data-ask-note')] = e.target.value;
    });
  });
  root.querySelectorAll('[data-ask-choice]').forEach((b) => {
    b.addEventListener('click', () => {
      const id = b.getAttribute('data-ask-id');
      const choice = b.getAttribute('data-ask-choice');
      const note = state.askNotes[id] || '';
      delete state.askNotes[id];
      callCockpit('cockpit_resolve', { ask_id: id, choice, note }, id);
    });
  });

  root.querySelectorAll('[data-thread-act]').forEach((b) => {
    b.addEventListener('click', () => {
      const cid = b.getAttribute('data-thread-id');
      const action = b.getAttribute('data-thread-act');
      callCockpit('cockpit_thread', { conversation_id: cid, action }, cid);
    });
  });
  root.querySelectorAll('[data-copy-conv]').forEach((b) => {
    b.addEventListener('click', (e) => {
      e.stopPropagation();
      const cid = b.getAttribute('data-copy-conv');
      const t = b.getAttribute('data-copy-title');
      copyText(`[${t}](conversation://${cid})`, t);
    });
  });
  root.querySelectorAll('[data-toggle-chat-children]').forEach((b) => {
    b.addEventListener('click', (e) => {
      e.stopPropagation();
      const cid = b.getAttribute('data-toggle-chat-children');
      if (!cid) return;
      state.expandedChildChats[cid] = !state.expandedChildChats[cid];
      render();
    });
  });
  root.querySelectorAll('[data-select-active-chat]').forEach((row) => {
    row.addEventListener('click', () => {
      const sel = typeof window !== 'undefined' ? window.getSelection?.() : null;
      if (sel && String(sel).length > 0) return;
      const cid = row.getAttribute('data-select-active-chat');
      state.selectedActiveChatId = state.selectedActiveChatId === cid ? null : cid;
      render();
    });
  });
  const selActiveWin = document.getElementById('selActiveWindow');
  selActiveWin?.addEventListener('click', (e) => e.stopPropagation());
  selActiveWin?.addEventListener('change', (e) => {
    const mins = Number(e.target.value);
    state.openSections.burn = true;
    callCockpit('cockpit_token_burn_refresh', { window_mins: mins }, '__burn__');
  });
  document.getElementById('btnSweepDone')?.addEventListener('click', () =>
    callCockpit('cockpit_sweep', {}, '__sweep__')
  );
  root.querySelectorAll('[data-carbon-cap]').forEach((b) => {
    b.addEventListener('click', () => {
      const cap = Number(b.getAttribute('data-carbon-cap'));
      if (cap >= 1 && cap <= 10) {
        callCockpit('cockpit_token_burn_refresh', { cap }, '__burn__');
      }
    });
  });
  document.getElementById('btnToggleManualTriage')?.addEventListener('click', () => {
    state.showManualTriage = !state.showManualTriage;
    render();
  });
  root.querySelectorAll('[data-triage-chk]').forEach((b) => {
    b.addEventListener('click', () => {
      const id = b.getAttribute('data-triage-chk');
      if (state.triageUnchecked[id]) delete state.triageUnchecked[id];
      else state.triageUnchecked[id] = true;
      render();
    });
  });
  document.getElementById('btnTriageCloseSelected')?.addEventListener('click', () => {
    const cands = state.snap?.close_triage?.candidates || [];
    const ids = cands.filter((c) => !state.triageUnchecked[c.id]).map((c) => c.id);
    if (!ids.length) return;
    state.triageUnchecked = {};
    state.showManualTriage = false;
    callCockpit('cockpit_close_triage', { op: 'close_selected', conversation_ids: ids }, '__close_triage__');
  });
  const snoozeTriage = () => {
    state.showManualTriage = false;
    callCockpit('cockpit_close_triage', { op: 'snooze', snooze_hours: 4 }, '__close_triage__');
  };
  document.getElementById('btnTriageSnooze')?.addEventListener('click', snoozeTriage);
  document.getElementById('btnTriageSnoozeTop')?.addEventListener('click', snoozeTriage);
  document.getElementById('btnDropLinks')?.addEventListener('click', async () => {
    if (!state.canMessageChat) return;
    try {
      await app.sendMessage({
        role: 'user',
        content: { type: 'text', text: 'Print clickable conversation:// jump links for my current Waiting threads from Antigravity Cockpit (1 compact list only).' },
      });
      setToast('Requested jump links in active chat.');
    } catch (e) {
      setToast(String(e));
    }
  });

  wireTodosEvents(root, state, { callCockpit, copyText, setToast, render, app });

  const inpSearch = document.getElementById('inpProjSearch');
  inpSearch?.addEventListener('input', (e) => { state.searchQuery = e.target.value; });
  const runSearch = () => callCockpit('cockpit_refresh', { search_query: state.searchQuery }, '__search__');
  inpSearch?.addEventListener('keydown', (e) => { if (e.key === 'Enter') runSearch(); });
  document.getElementById('btnRunSearch')?.addEventListener('click', runSearch);
  document.getElementById('btnClearSearch')?.addEventListener('click', () => {
    state.searchQuery = '';
    callCockpit('cockpit_refresh', { search_query: '' }, '__search__');
  });
  root.querySelectorAll('[data-pfilter]').forEach((b) => {
    b.addEventListener('click', () => { state.projFilter = b.getAttribute('data-pfilter'); render(); });
  });
  root.querySelectorAll('[data-proj-state]').forEach((b) => {
    b.addEventListener('click', () => {
      const pid = b.getAttribute('data-proj-id');
      const lifecycle = b.getAttribute('data-proj-state');
      callCockpit('cockpit_project', { agy_project_id: pid, lifecycle }, pid);
    });
  });
}

app.ontoolinput = ({ arguments: args }) => {
  if (state.viewMode === 'projects') {
    if (args?.filter && ['active', 'parked', 'unused', 'all'].includes(args.filter)) {
      state.projFilter = args.filter;
    }
    if (typeof args?.search_query === 'string') {
      state.searchQuery = args.search_query;
    }
  } else if (state.viewMode === 'todos') {
    if (args?.filter && ['all', 'top', 'queue', 'sidetracks', 'done'].includes(args.filter)) {
      state.todoFilter = args.filter;
    }
    if (typeof args?.project === 'string') {
      state.todoProjFilter = args.project;
    }
  } else if (args?.tab && ['radar', 'todos'].includes(args.tab)) {
    state.tab = args.tab;
  }
  state.loading = true;
  render();
};

app.ontoolresult = (result) => {
  if (result?.structuredContent) {
    applySnapshot(result.structuredContent);
  } else if (state.viewMode === 'todos') {
    callCockpit('cockpit_todos_refresh', {});
  } else {
    callCockpit('cockpit_refresh', { search_query: state.searchQuery });
  }
};

app.onhostcontextchanged = (ctx) => {
  if (ctx?.theme) applyDocumentTheme(ctx.theme);
  if (ctx?.styles?.variables) applyHostStyleVariables(ctx.styles.variables);
};

render();

function startLiveSyncListeners(sseUrl) {
  const handleVisibilityOrFocus = () => {
    if (document.visibilityState === 'visible') {
      const kind = state.viewMode === 'todos' ? 'todos' : 'full';
      scheduleAutoSync(kind);
    }
  };
  document.addEventListener('visibilitychange', handleVisibilityOrFocus);
  window.addEventListener('focus', handleVisibilityOrFocus);
  document.addEventListener('focusout', () => {
    if (pendingSyncKind) setTimeout(flushPendingAutoSync, 50);
  });

  if (typeof EventSource !== 'undefined') {
    const es = new EventSource(sseUrl, { withCredentials: true });
    es.addEventListener('open', () => {
      sseConnected = true;
      sseEverOpened = true;
    });
    const onSseUpdate = (evName) => () => {
      if (evName === 'server_hello' && !state.snap) return;
      if (state.viewMode === 'todos') {
        scheduleAutoSync('todos');
      } else if (state.tab === 'todos' && evName === 'cockpit_updated') {
        state.radarStale = true;
        scheduleAutoSync('todos');
      } else {
        scheduleAutoSync('full');
      }
    };
    for (const evName of [
      'server_hello',
      'cockpit_updated',
      'token_burn_updated',
      'ask_opened',
      'ask_resolved',
      'bridge_sessions_updated',
      'hud_visibility',
    ]) {
      es.addEventListener(evName, onSseUpdate(evName));
    }
    es.addEventListener('error', () => {
      sseConnected = false;
      if (!sseEverOpened) {
        es.close();
      }
    });
  }

  const pollIntervalMs = state.viewMode === 'todos' ? 2500 : 6000;
  setInterval(() => {
    if (sseConnected) return;
    if (document.visibilityState === 'visible' && !isUserEditingOrTyping()) {
      if (state.viewMode === 'todos' || state.tab === 'todos') {
        callCockpit('cockpit_todos_refresh', {}, '__poll__', true);
      } else {
        callCockpit('cockpit_refresh', { search_query: state.searchQuery }, '__poll__', true);
      }
    }
  }, pollIntervalMs);
}

(async () => {
  try {
    const defaultRefreshTool = state.viewMode === 'todos' ? 'cockpit_todos_refresh' : 'cockpit_refresh';
    if (IS_STANDALONE) {
      state.canMessageChat = false;
      render();
      await callCockpit(defaultRefreshTool, {});
      startLiveSyncListeners('/api/events');
      return;
    }

    await app.connect();
    const ctx = app.getHostContext();
    if (ctx?.theme) applyDocumentTheme(ctx.theme);
    if (ctx?.styles?.variables) applyHostStyleVariables(ctx.styles.variables);
    state.canMessageChat = Boolean(app.getHostCapabilities()?.message);
    render();

    setTimeout(() => {
      if (!state.snap) callCockpit(defaultRefreshTool, {});
    }, 250);

    const sseUrl = AUTH_TOKEN
      ? `http://127.0.0.1:${SERVER_PORT}/api/events?token=${encodeURIComponent(AUTH_TOKEN)}`
      : `http://127.0.0.1:${SERVER_PORT}/api/events`;
    startLiveSyncListeners(sseUrl);
  } catch (err) {
    state.loading = false;
    setToast(`MCP App init error: ${err instanceof Error ? err.message : String(err)}`);
  }
})();
