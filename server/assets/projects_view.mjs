/**
 * ARCHITECTURAL DIRECTIVES & GUARDRAILS
 * - @file:      server/assets/projects_view.mjs
 *
 * 1. RESPONSIBILITY:
 *    - Summary:   Zone-1 Projects Switchboard (`<15ms` FTS5 conversation search, Active/Parked/Unused lifecycle cards, deterministic color spine picker), Local Settings drawer, and standalone top navigation bar.
 * 2. SCOPE & BOUNDARIES:
 *    - Allows:    ./cockpit_utils.mjs
 *    - Prohibits: Direct network calls, server/src/**, hud/**
 * 3. INVARIANTS & CONSTRAINTS:
 *    - Do:        Escape all workspace paths, titles, and FTS5 previews via `esc()` and protect the 1-chat floor contract when activating/parking projects.
 *    - Never:     Never read, store, or proxy Google OAuth tokens or model streams; never expose raw CSRF session nonces.
 * 4. DATA & MUTABILITY:
 *    - Owns:      Stateless HTML template renderers (`renderProjectsTopBar`, `renderSettingsPanel`, `renderProjectsTab`, `renderStandaloneNav`).
 * 5. VERIFICATION & SIGN-OFF:
 *    - Tests:     `node server/assets/build_cockpit.mjs` & `python -X utf8 scripts/publish_public.py --dry-run`
 */

import { SPINE_PALETTE, esc } from './cockpit_utils.mjs';

export function renderProjectsTopBar(snap, state, serverPort) {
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
              <span class="muted-xs mono">:${serverPort}</span>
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

export function renderSettingsPanel(snap, state) {
  if (!state.settingsOpen) return '';
  const focus = snap?.focus || {};
  const tdVal =
    state.settingsTodosDraft !== null ? state.settingsTodosDraft : focus.todos_path || '';
  const capVal = Number(focus.todo_cap || 20);
  const autoArc = Boolean(focus.auto_archive_done);
  const triageOn = Boolean(focus.close_triage_enabled);
  const g = snap?.token_burn?.guardrail || {};
  const slotCap = Number(g.frontier_chat_cap ?? g.carbon_chat_cap ?? 2);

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

export function renderProjectsTab(snap, state) {
  const projs = snap?.projects || [];
  const srch = snap?.search;
  const filtered = projs.filter(
    (p) => state.projFilter === 'all' || p.lifecycle === state.projFilter
  );

  const searchResultsHtml = srch
    ? `<section class="card stack">
         <div class="row-between">
           <span class="section-label">🔍 Search “${esc(srch.query)}” (${srch.matched_chats.length} chats, ${srch.matched_projects.length} projects)</span>
           <span class="pill pill-info mono">⚡ ${(srch.elapsed_us / 1000).toFixed(1)} ms</span>
         </div>
         ${
           srch.matched_chats.length === 0
             ? `<div class="muted-xs">No matching conversations in conversation_summaries.db.</div>`
             : srch.matched_chats
                 .slice(0, 20)
                 .map(
                   (h) => `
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
                 </div>`
                 )
                 .join('')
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
      ${
        filtered.length === 0
          ? `<div class="card empty-card"><div class="card-title-sm">No ${esc(state.projFilter === 'all' ? '' : state.projFilter + ' ')}projects found</div><div class="muted-xs">Open a workspace in Antigravity or switch the filter tab above to All.</div></div>`
          : filtered
              .map((p) => {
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
              })
              .join('')
      }
    </div>
  `;
}

export function renderStandaloneNav(isStandalone, state, serverPort) {
  if (!isStandalone) return '';
  const items = [
    ['radar', '🔔 Attention Radar'],
    ['projects', '🗂️ Projects Switchboard'],
    ['todos', '✓ Todos Workspace'],
  ];
  return `
    <nav class="standalone-nav" aria-label="AgyCockpit views">
      <div class="standalone-brand">
        <span>AgyCockpit</span>
        <span class="muted-xs mono">:${serverPort}</span>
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
