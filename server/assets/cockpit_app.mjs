/**
 * ARCHITECTURAL DIRECTIVES & GUARDRAILS
 * - @file:      server/assets/cockpit_app.mjs
 *
 * 1. RESPONSIBILITY:
 *    - Summary:   Tri-View MCP Apps client shell (`projects.html` Switchboard, `todos.html` Todo Checklist, and `radar.html` Attention Radar) managing JSON-RPC `/mcp` tool calls, debounced SSE live sync, and DOM event delegation.
 * 2. SCOPE & BOUNDARIES:
 *    - Allows:    @modelcontextprotocol/ext-apps/app-with-deps, ./cockpit_utils.mjs, ./projects_view.mjs, ./radar_view.mjs, ./todos_view.mjs
 *    - Prohibits: External third-party network calls, server/src/**, hud/**
 * 3. INVARIANTS & CONSTRAINTS:
 *    - Do:        Defer auto-sync refreshes while the user is actively typing in inputs, merge `fast_todos_only` snapshots non-destructively, and send `X-Agy-Token` strictly to same-origin loopback `/mcp`.
 *    - Never:     Never read, store, or proxy Google OAuth tokens or model streams; never return or persist raw `ANTIGRAVITY_CSRF_TOKEN` session nonces.
 * 4. DATA & MUTABILITY:
 *    - Owns:      In-memory `state` store, MCP `App` client instance, and `EventSource` SSE listener lifecycle.
 * 5. VERIFICATION & SIGN-OFF:
 *    - Tests:     `node server/assets/build_cockpit.mjs` & `python -X utf8 scripts/publish_public.py --dry-run`
 */

import {
  App,
  applyDocumentTheme,
  applyHostStyleVariables,
} from '@modelcontextprotocol/ext-apps/app-with-deps';
import { esc } from './cockpit_utils.mjs';
import {
  renderProjectsTab,
  renderProjectsTopBar,
  renderSettingsPanel,
  renderStandaloneNav,
} from './projects_view.mjs';
import { renderRadarTab, renderRadarTopBar } from './radar_view.mjs';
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
  viewMode: RAW_VIEW_MODE,
  tab: RAW_VIEW_MODE === 'projects' ? 'projects' : RAW_VIEW_MODE === 'todos' ? 'todos' : 'radar',
  projFilter: 'active',
  searchQuery: '',
  todoFilter: 'all',
  todoProjFilter: '',
  todoTopCheck: false,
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
        ? 'AgyCockpit Projects'
        : RAW_VIEW_MODE === 'todos'
          ? 'AgyCockpit Todos'
          : 'AgyCockpit Attention Radar',
    version: '0.1.0',
  },
  {}
);

function setToast(msg) {
  state.toast = msg || '';
  render();
}

let pendingSyncKind = null;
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

function render() {
  const root = document.getElementById('app');
  if (!root) return;
  const snap = state.snap;
  const isProjectsView = state.viewMode === 'projects';
  const isTodosView = state.viewMode === 'todos';

  let topBar = '';
  if (isProjectsView) topBar = renderProjectsTopBar(snap, state, SERVER_PORT);
  else if (isTodosView) topBar = renderTodosTopBar(snap, state, SERVER_PORT);
  else topBar = renderRadarTopBar(snap, state, SERVER_PORT);

  let tabBody = '';
  if (state.loading && !snap) {
    const label = isProjectsView
      ? 'Projects Switchboard'
      : isTodosView
        ? 'Todo Checklist'
        : 'Attention Radar';
    tabBody = `<div class="card empty-card"><div class="card-title-sm">Connecting to AgyCockpit :${SERVER_PORT} ${label}…</div></div>`;
  } else if (isProjectsView) {
    tabBody = renderProjectsTab(snap, state);
  } else if (isTodosView || state.tab === 'todos') {
    tabBody = renderTodosWorkspace(snap, state);
  } else {
    tabBody = renderRadarTab(snap, state);
  }

  const shellClass = isProjectsView ? 'shell-wide' : isTodosView ? 'shell-todos' : 'shell';

  root.innerHTML = `
    <div class="${shellClass}">
      ${renderStandaloneNav(IS_STANDALONE, state, SERVER_PORT)}
      ${topBar}
      ${renderSettingsPanel(snap, state)}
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
    callCockpit(
      'cockpit_todos',
      {
        op: 'add',
        text: item.text,
        top_focus: Boolean(item.top_focus),
      },
      '__undo_drop__'
    );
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
  inpTodosCfg?.addEventListener('input', (e) => {
    state.settingsTodosDraft = e.target.value;
  });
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
  inpFocus?.addEventListener('input', (e) => {
    state.focusDraft = e.target.value;
  });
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
  root.querySelectorAll('[data-slot-cap]').forEach((b) => {
    b.addEventListener('click', () => {
      const cap = Number(b.getAttribute('data-slot-cap'));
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
    callCockpit(
      'cockpit_close_triage',
      { op: 'close_selected', conversation_ids: ids },
      '__close_triage__'
    );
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
        content: {
          type: 'text',
          text: 'Print clickable conversation:// jump links for my current Waiting threads from AgyCockpit (1 compact list only).',
        },
      });
      setToast('Requested jump links in active chat.');
    } catch (e) {
      setToast(String(e));
    }
  });

  wireTodosEvents(root, state, { callCockpit, copyText, setToast, render, app });

  const inpSearch = document.getElementById('inpProjSearch');
  inpSearch?.addEventListener('input', (e) => {
    state.searchQuery = e.target.value;
  });
  const runSearch = () =>
    callCockpit('cockpit_refresh', { search_query: state.searchQuery }, '__search__');
  inpSearch?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') runSearch();
  });
  document.getElementById('btnRunSearch')?.addEventListener('click', runSearch);
  document.getElementById('btnClearSearch')?.addEventListener('click', () => {
    state.searchQuery = '';
    callCockpit('cockpit_refresh', { search_query: '' }, '__search__');
  });
  root.querySelectorAll('[data-pfilter]').forEach((b) => {
    b.addEventListener('click', () => {
      state.projFilter = b.getAttribute('data-pfilter');
      render();
    });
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
    if (args?.filter && ['all', 'top', 'queue', 'done'].includes(args.filter)) {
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
    const es = new EventSource(sseUrl, { withCredentials: IS_STANDALONE });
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
    const defaultRefreshTool =
      state.viewMode === 'todos' ? 'cockpit_todos_refresh' : 'cockpit_refresh';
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
