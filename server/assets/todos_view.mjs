/**
 * ARCHITECTURAL DIRECTIVES & GUARDRAILS
 * - @file:      server/assets/todos_view.mjs
 *
 * 1. RESPONSIBILITY:
 *    - Summary:   Dedicated `ui://agy-cockpit/todos.html` Todo Checklist MCP App view (`open_todos`) and tactile checkbox renderer.
 * 3. INVARIANTS & CONSTRAINTS:
 *    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
 *    - Never:     Never commit local pairing tokens or cockpit.db state into Git.
 */

function esc(str) {
  return String(str ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/**
 * Formats todo text into crisp HTML:
 * - extracts `[Label](conversation://<uuid>)` into zero-hop copyable chat badges
 * - formats `**bold**` and `` `code` `` spans cleanly
 */
function formatTodoRichText(rawText) {
  const convLinks = [];
  const stripped = String(rawText ?? '').replace(
    /\[((?:[^\[\]]|\[[^\]]*\])+)\]\(conversation:\/\/([a-f0-9-]+)\)/gi,
    (_, label, cid) => {
      convLinks.push({ label, cid });
      return `⟦CONV_${convLinks.length - 1}⟧`;
    }
  );

  let html = esc(stripped)
    .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
    .replace(/`([^`]+)`/g, '<code class="todo-code">$1</code>');

  convLinks.forEach((lnk, idx) => {
    const chip = `<button class="conv-chip" data-copy-conv="${esc(lnk.cid)}" data-copy-title="${esc(lnk.label)}" title="Copy conversation://${esc(lnk.cid)} link">🔗 ${esc(lnk.label)}</button>`;
    html = html.replace(`⟦CONV_${idx}⟧`, chip);
  });

  return html;
}

export function renderTodosTopBar(snap, state, serverPort = 4320) {
  const td = snap?.todos || {};
  const focus = snap?.focus || {};
  const topCnt = td.top_focus?.length || 0;
  const topCap = td.top_cap || 3;
  const actCnt = td.active_count || 0;
  const actCap = td.cap || 20;
  const sideCnt = td.sidetracks?.length || 0;
  const doneCnt = td.recent_done?.length || 0;
  const hudOn = Boolean(focus.hud_enabled);

  return `
    <header class="card hdr-card">
      <div class="row-between">
        <div class="hdr-brand min-w-0 flex-1">
          <span class="brand-box">☑</span>
          <div class="min-w-0 flex-1">
            <div class="row-gap">
              <span class="hdr-title">Todo Checklist</span>
              <span class="muted-xs mono">:${serverPort}</span>
              <span class="pill ${topCnt > 0 ? 'pill-warn' : 'pill-muted'}">🔥 ${topCnt}/${topCap} Top Focus</span>
              <span class="pill pill-info">📋 ${actCnt}/${actCap} Active</span>
              ${sideCnt > 0 ? `<span class="pill pill-muted">🧭 ${sideCnt} Project Sparks</span>` : ''}
              ${doneCnt > 0 ? `<span class="pill pill-ok">✓ ${doneCnt} Done</span>` : ''}
            </div>
            ${
              focus.focus_text
                ? `<div class="anchor-line">
                     <span class="anchor-text truncate" title="${esc(focus.focus_text)}">🎯 North-Star: <b>${esc(focus.focus_text)}</b> <span class="muted-xs">(${focus.focus_elapsed_mins || 0}m)</span></span>
                     <button class="btn-link" data-focus-op="clear_focus" title="Clear North-Star Focus Anchor">✕</button>
                   </div>`
                : `<div class="muted-xs" style="margin-top:3px;">
                     Synced live (&lt;2ms) across Antigravity MCP chats (<code>manage_todos</code>), <code>TODOS.md</code>, and Monitor-2 HUD.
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
    </header>
  `;
}

function renderChecklistRow(item, state) {
  const dis = state.busyKey === item.id ? 'disabled' : '';
  const isEditing = state.editingTodoId === item.id;
  const chkClass = item.done
    ? 'todo-chk todo-chk-done'
    : item.top_focus
      ? 'todo-chk todo-chk-top'
      : 'todo-chk';

  if (isEditing) {
    return `
      <div class="todo-card-row todo-editing" style="border-left: 3px solid ${esc(item.spine_hex)};">
        <input id="inpTodoEditActive" class="inp flex-1" data-edit-id="${esc(item.id)}" value="${esc(state.editingTodoText)}" />
        <div class="btn-group">
          <button class="btn btn-xs btn-primary" data-todo-save-edit="${esc(item.id)}">Save</button>
          <button class="btn btn-xs btn-ghost" id="btnTodoCancelEdit">Cancel</button>
        </div>
      </div>
    `;
  }

  const showProjBadge =
    item.source_kind === 'sidetrack' ||
    (item.project_name && item.project_name !== 'Personal Queue');

  return `
    <div class="todo-card-row ${item.done ? 'todo-row-checked' : ''}" style="border-left: 3px solid ${esc(item.spine_hex)};">
      <button
        class="${chkClass}"
        data-todo-op="toggle_done"
        data-todo-id="${esc(item.id)}"
        ${dis}
        aria-checked="${item.done ? 'true' : 'false'}"
        title="${item.done ? 'Uncheck to reopen task' : 'Check off completed task'}"
      >
        ${
          item.done
            ? `<svg viewBox="0 0 16 16" width="12" height="12" fill="none"><path d="M3.2 8.4L6.5 11.6L12.8 4.6" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round"/></svg>`
            : ''
        }
      </button>

      <div class="min-w-0 flex-1 todo-body" data-todo-dbl-edit="${esc(item.id)}" data-todo-raw="${esc(item.text)}">
        <div class="${item.done ? 'todo-done' : 'todo-text'}">
          ${item.top_focus && !item.done ? `<span class="top-flame" title="Top 3 Focus">🔥</span> ` : ''}${formatTodoRichText(item.text)}
        </div>
        <div class="todo-submeta">
          ${
            showProjBadge
              ? `<span class="todo-proj-tag">${esc(item.project_icon)} ${esc(item.project_name)}${item.source_kind === 'sidetrack' ? ' · SIDETRACKS.md' : ''}</span>`
              : `<span class="todo-proj-tag">🎯 TODOS.md</span>`
          }
          <span class="mono muted-xs">${esc(item.id)}</span>
        </div>
      </div>

      <div class="btn-group todo-actions">
        ${
          !item.done
            ? `<button class="btn btn-xs btn-ghost" data-anchor-text="${esc(item.text)}" data-anchor-proj="${esc(item.project_name)}" title="Lock as North-Star Focus Anchor on HUD">🎯</button>
               <button class="btn btn-xs ${item.top_focus ? 'btn-pin-active' : 'btn-ghost'}" data-todo-op="promote_top" data-todo-id="${esc(item.id)}" ${dis} title="${item.top_focus ? 'Move back to Queue' : 'Promote to 🔥 Top 3 Focus'}">🔥</button>
               <button class="btn btn-xs btn-ghost" data-todo-start-edit="${esc(item.id)}" data-todo-raw="${esc(item.text)}" title="Edit item text">✏️</button>`
            : ''
        }
        ${
          state.canMessageChat && !item.done
            ? `<button class="btn btn-xs btn-ghost" data-todo-send-chat="${esc(item.text)}" data-todo-send-id="${esc(item.id)}" title="Ask active chat to work on this task & check it off">💬 Run</button>`
            : !item.done
              ? `<button class="btn btn-xs btn-ghost" data-copy-task="${esc(item.text)}" data-copy-task-id="${esc(item.id)}" title="Copy task prompt for any Antigravity chat">📋</button>`
              : ''
        }
        <button class="btn btn-xs btn-ghost" data-todo-op="drop" data-todo-id="${esc(item.id)}" data-todo-drop-text="${esc(item.text)}" data-todo-drop-top="${item.top_focus ? '1' : '0'}" data-todo-drop-proj="${item.source_kind === 'sidetrack' ? esc(item.project_id) : ''}" ${dis} title="Drop item (undoable from toast)">✕</button>
      </div>
    </div>
  `;
}

export function renderTodosWorkspace(snap, state) {
  const td = snap?.todos || {};
  const topList = td.top_focus || [];
  const queueList = td.queue || [];
  const sideList = td.sidetracks || [];
  const doneList = td.recent_done || [];
  const activeProjs = (snap?.projects || []).filter((p) => p.lifecycle === 'active' && p.workspace_path);
  const pct = Math.min(100, Math.round(((td.active_count || 0) / (td.cap || 20)) * 100));

  const projFilter = (state.todoProjFilter || '').trim().toLowerCase();
  const matchProj = (item) =>
    !projFilter || (item.project_name || '').toLowerCase() === projFilter;

  const fTop = topList.filter(matchProj);
  const fQueue = queueList.filter(matchProj);
  const fSide = sideList.filter(matchProj);
  const fDone = doneList.filter(matchProj);

  const projMap = new Map();
  [...topList, ...queueList, ...sideList, ...doneList].forEach((it) => {
    const key = (it.project_name || '').trim();
    if (key && key !== 'Personal Queue' && !projMap.has(key.toLowerCase())) {
      projMap.set(key.toLowerCase(), { name: key, icon: it.project_icon || '▫️' });
    }
  });
  const distinctProjects = Array.from(projMap.values());

  const bucket = state.todoFilter || 'all';
  const showTop = bucket === 'all' || bucket === 'top';
  const showQueue = bucket === 'all' || bucket === 'queue';
  const showSide = bucket === 'all' || bucket === 'sidetracks';
  const showDone = bucket === 'done' || (bucket === 'all' && fDone.length > 0);

  return `
    <div class="card stack">
      <div class="row-between">
        <span class="section-label">☑ Zero-Guilt Focus Cap (${td.active_count || 0} / ${td.cap || 20})</span>
        <span class="muted-xs truncate mono" title="${esc(td.todos_path)}">${td.configured ? esc(td.todos_path) : 'TODOS.md not seeded yet'}</span>
      </div>
      <div class="meter-track"><div class="meter-fill ${pct >= 95 ? 'meter-warn' : ''}" style="width: ${pct}%;"></div></div>

      <div class="row-gap">
        <input id="inpTodoAdd" class="inp flex-1" placeholder="➕ Add a todo task or spark (press Enter)…" value="${esc(state.todoDraft)}" />
        <button id="btnTodoTopToggle" class="btn ${state.todoTopCheck ? 'btn-pin-active' : 'btn-ghost'}" title="Add directly into 🔥 Top 3 Focus">🔥 Top 3</button>
        <button id="btnTodoAdd" class="btn btn-primary">Add Task</button>
      </div>

      <div class="row-between">
        <div class="row-gap">
          <span class="muted-xs">Destination:</span>
          <button class="btn btn-xs ${state.todoTargetProj === '' && !state.todoTagProj ? 'btn-primary' : 'btn-ghost'}" data-target-proj="" data-tag-proj="">🎯 TODOS.md</button>
          ${activeProjs.slice(0, 6).map((p) => {
            const isTag = state.todoTagProj === p.name && state.todoTargetProj === '';
            return `
              <button class="btn btn-xs ${isTag ? 'btn-primary' : 'btn-ghost'}" data-target-proj="" data-tag-proj="${esc(p.name)}" title="Add to TODOS.md tagged [${esc(p.name)}]">
                ${esc(p.color_icon)} ${esc(p.name.slice(0, 14))}
              </button>
            `;
          }).join('')}
        </div>
        ${
          activeProjs.length > 0
            ? `<div class="row-gap">
                 <span class="muted-xs">Park Spark:</span>
                 ${activeProjs.slice(0, 4).map((p) => `
                   <button class="btn btn-xs ${state.todoTargetProj === p.agy_project_id ? 'btn-pin-active' : 'btn-ghost'}" data-target-proj="${esc(p.agy_project_id)}" data-tag-proj="" title="Park into ${esc(p.name)}/SIDETRACKS.md">
                     🧭 ${esc(p.color_icon)}
                   </button>
                 `).join('')}
               </div>`
            : ''
        }
      </div>
    </div>

    <div class="row-between">
      <div class="segmented">
        <button class="seg-btn ${bucket === 'all' ? 'seg-active' : ''}" data-todo-filter="all">All (${fTop.length + fQueue.length + fSide.length})</button>
        <button class="seg-btn ${bucket === 'top' ? 'seg-active' : ''}" data-todo-filter="top">🔥 Top 3 (${fTop.length}/3)</button>
        <button class="seg-btn ${bucket === 'queue' ? 'seg-active' : ''}" data-todo-filter="queue">📋 Queue (${fQueue.length})</button>
        <button class="seg-btn ${bucket === 'sidetracks' ? 'seg-active' : ''}" data-todo-filter="sidetracks">🧭 Sidetracks (${fSide.length})</button>
        <button class="seg-btn ${bucket === 'done' ? 'seg-active' : ''}" data-todo-filter="done">✓ Done (${fDone.length})</button>
      </div>
      <div class="row-gap">
        ${
          distinctProjects.length > 0
            ? `<div class="btn-group">
                 <button class="btn btn-xs ${!projFilter ? 'btn-primary' : 'btn-ghost'}" data-todo-pfilter="">All Lanes</button>
                 ${distinctProjects.slice(0, 6).map((p) => `
                   <button class="btn btn-xs ${projFilter === p.name.toLowerCase() ? 'btn-primary' : 'btn-ghost'}" data-todo-pfilter="${esc(p.name)}">
                     ${esc(p.icon)} ${esc(p.name.slice(0, 12))}
                   </button>
                 `).join('')}
               </div>`
            : ''
        }
        ${
          doneList.length > 0
            ? (() => {
                const armed = state.confirmClearDoneUntil && Date.now() <= state.confirmClearDoneUntil;
                return `<button id="btnClearDoneTodos" class="btn btn-xs ${armed ? 'btn-pin-active' : 'btn-ghost'}" title="Clear all checked-off items from Recently Done (2-click confirm)">${armed ? `🧹 Confirm Clear (${doneList.length})?` : `🧹 Clear Done (${doneList.length})`}</button>`;
              })()
            : ''
        }
      </div>
    </div>

    ${
      showTop
        ? `<section class="section">
             <div class="section-hdr">
               <span class="section-label warn-text">🔥 Top 3 Focus (${fTop.length}/${td.top_cap || 3})</span>
               <span class="muted-xs">Double-click text or ✏️ to edit • 🎯 locks HUD Focus</span>
             </div>
             <div class="card checklist-group">
               ${fTop.length ? fTop.map((it) => renderChecklistRow(it, state)).join('') : `<div class="muted-xs empty-line">No Top 3 Focus items — promote any task with 🔥.</div>`}
             </div>
           </section>`
        : ''
    }

    ${
      showQueue
        ? `<section class="section">
             <div class="section-hdr"><span class="section-label">📋 Active Checklist (${fQueue.length})</span></div>
             <div class="card checklist-group">
               ${fQueue.length ? fQueue.map((it) => renderChecklistRow(it, state)).join('') : `<div class="muted-xs empty-line">Active queue is clear.</div>`}
             </div>
           </section>`
        : ''
    }

    ${
      showSide
        ? `<section class="section">
             <div class="section-hdr">
               <span class="section-label">🧭 Active Project Sidetracks (${fSide.length})</span>
               <span class="muted-xs">Checking off moves to Recently Done &amp; cleans SIDETRACKS.md</span>
             </div>
             <div class="card checklist-group">
               ${fSide.length ? fSide.map((it) => renderChecklistRow(it, state)).join('') : `<div class="muted-xs empty-line">Zero unchecked bullets across Active projects' SIDETRACKS.md.</div>`}
             </div>
           </section>`
        : ''
    }

    ${
      showDone
        ? `<section class="section">
             <div class="section-hdr">
               <span class="section-label ok-text">✓ Completed (${fDone.length})</span>
               <span class="muted-xs">Click ☑ checkbox to uncheck &amp; reopen</span>
             </div>
             <div class="card checklist-group">
               ${fDone.length ? fDone.map((it) => renderChecklistRow(it, state)).join('') : `<div class="muted-xs empty-line">No recently completed tasks yet.</div>`}
             </div>
           </section>`
        : ''
    }
  `;
}

export function wireTodosEvents(root, state, { callCockpit, copyText, setToast, render, app }) {
  const inpTodo = document.getElementById('inpTodoAdd');
  inpTodo?.addEventListener('input', (e) => { state.todoDraft = e.target.value; });
  const submitTodo = () => {
    const txt = state.todoDraft.trim();
    if (!txt) return;
    state.todoDraft = '';
    callCockpit(
      'cockpit_todos',
      {
        op: 'add',
        text: txt,
        top_focus: state.todoTopCheck,
        project: state.todoTargetProj ? '' : (state.todoTagProj || ''),
        target_project_id: state.todoTargetProj || '',
      },
      '__todo_add__'
    );
  };
  inpTodo?.addEventListener('keydown', (e) => { if (e.key === 'Enter') submitTodo(); });
  document.getElementById('btnTodoAdd')?.addEventListener('click', submitTodo);
  document.getElementById('btnTodoTopToggle')?.addEventListener('click', () => {
    state.todoTopCheck = !state.todoTopCheck;
    render();
  });

  root.querySelectorAll('[data-target-proj]').forEach((b) => {
    b.addEventListener('click', () => {
      state.todoTargetProj = b.getAttribute('data-target-proj') || '';
      state.todoTagProj = b.getAttribute('data-tag-proj') || '';
      render();
    });
  });

  root.querySelectorAll('[data-todo-filter]').forEach((b) => {
    b.addEventListener('click', () => {
      state.todoFilter = b.getAttribute('data-todo-filter') || 'all';
      render();
    });
  });

  root.querySelectorAll('[data-todo-pfilter]').forEach((b) => {
    b.addEventListener('click', () => {
      state.todoProjFilter = b.getAttribute('data-todo-pfilter') || '';
      render();
    });
  });

  document.getElementById('btnClearDoneTodos')?.addEventListener('click', () => {
    const now = Date.now();
    if (state.confirmClearDoneUntil && now <= state.confirmClearDoneUntil) {
      state.confirmClearDoneUntil = 0;
      callCockpit('cockpit_todos', { op: 'clear_done' }, '__clear_done__');
    } else {
      state.confirmClearDoneUntil = now + 4500;
      render();
      setTimeout(() => {
        if (state.confirmClearDoneUntil && Date.now() > state.confirmClearDoneUntil) {
          state.confirmClearDoneUntil = 0;
          render();
        }
      }, 4600);
    }
  });

  root.querySelectorAll('[data-todo-op]').forEach((b) => {
    b.addEventListener('click', () => {
      const id = b.getAttribute('data-todo-id');
      const op = b.getAttribute('data-todo-op');
      if (op === 'drop') {
        const dropText = b.getAttribute('data-todo-drop-text') || '';
        const dropTop = b.getAttribute('data-todo-drop-top') === '1';
        const dropProj = b.getAttribute('data-todo-drop-proj') || '';
        if (dropText) {
          state.undoDropItem = { text: dropText, top_focus: dropTop, target_project_id: dropProj };
        }
      }
      callCockpit('cockpit_todos', { op, item_id: id }, id);
    });
  });

  const beginEdit = (id, raw) => {
    state.editingTodoId = id;
    state.editingTodoText = raw || '';
    render();
    const inp = document.getElementById('inpTodoEditActive');
    if (inp) {
      inp.focus();
      inp.setSelectionRange(inp.value.length, inp.value.length);
    }
  };

  root.querySelectorAll('[data-todo-start-edit]').forEach((b) => {
    b.addEventListener('click', () =>
      beginEdit(b.getAttribute('data-todo-start-edit'), b.getAttribute('data-todo-raw'))
    );
  });
  root.querySelectorAll('[data-todo-dbl-edit]').forEach((el) => {
    el.addEventListener('dblclick', () =>
      beginEdit(el.getAttribute('data-todo-dbl-edit'), el.getAttribute('data-todo-raw'))
    );
  });

  const inpEdit = document.getElementById('inpTodoEditActive');
  const commitEdit = (id) => {
    const clean = (state.editingTodoText || '').trim();
    state.editingTodoId = null;
    state.editingTodoText = '';
    if (!clean) {
      render();
      return;
    }
    callCockpit('cockpit_todos', { op: 'edit', item_id: id, text: clean }, id);
  };
  inpEdit?.addEventListener('input', (e) => { state.editingTodoText = e.target.value; });
  inpEdit?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') commitEdit(inpEdit.getAttribute('data-edit-id'));
    if (e.key === 'Escape') {
      state.editingTodoId = null;
      state.editingTodoText = '';
      render();
    }
  });
  root.querySelectorAll('[data-todo-save-edit]').forEach((b) => {
    b.addEventListener('click', () => commitEdit(b.getAttribute('data-todo-save-edit')));
  });
  document.getElementById('btnTodoCancelEdit')?.addEventListener('click', () => {
    state.editingTodoId = null;
    state.editingTodoText = '';
    render();
  });

  root.querySelectorAll('[data-anchor-text]').forEach((b) => {
    b.addEventListener('click', () => {
      callCockpit(
        'cockpit_focus',
        {
          op: 'set_focus',
          text: b.getAttribute('data-anchor-text'),
          project: b.getAttribute('data-anchor-proj') || '',
        },
        '__focus__'
      );
    });
  });

  root.querySelectorAll('[data-copy-task]').forEach((b) => {
    b.addEventListener('click', () => {
      const txt = b.getAttribute('data-copy-task');
      const id = b.getAttribute('data-copy-task-id');
      copyText(
        `Execute todo \`${id}\` (${txt}) and mark it checked via \`manage_todos({ op: "check", item_id: "${id}" })\` when verified.`,
        'AI task prompt'
      );
    });
  });

  root.querySelectorAll('[data-todo-send-chat]').forEach((b) => {
    b.addEventListener('click', async () => {
      if (!state.canMessageChat) return;
      const txt = b.getAttribute('data-todo-send-chat');
      const id = b.getAttribute('data-todo-send-id');
      try {
        await app.sendMessage({
          role: 'user',
          content: {
            type: 'text',
            text: `Execute todo \`${id}\`: ${txt}\nWhen finished and verified, check it off via \`manage_todos\` (\`op: "check", item_id: "${id}"\`).`,
          },
        });
        setToast(`Sent task ${id} to active chat.`);
      } catch (e) {
        setToast(String(e));
      }
    });
  });
}
