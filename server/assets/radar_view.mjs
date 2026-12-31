/**
 * ARCHITECTURAL DIRECTIVES & GUARDRAILS
 * - @file:      server/assets/radar_view.mjs
 *
 * 1. RESPONSIBILITY:
 *    - Summary:   Zone-3 Attention Radar HTML view renderers (`renderRadarTopBar`, `renderAskCard`, `renderCloseTriageCard`, `renderTokenBurnCard`, `renderRadarTab`).
 * 2. SCOPE & BOUNDARIES:
 *    - Allows:    ./cockpit_utils.mjs
 *    - Prohibits: Direct network calls, server/src/**, hud/**
 * 3. INVARIANTS & CONSTRAINTS:
 *    - Do:        Escape all dynamic fields via `esc()`, preserve 1-chat floor warnings on close-triage cards, and avoid hardcoded internal model codenames.
 *    - Never:     Never read, store, or proxy Google OAuth tokens or model streams; never expose raw CSRF session nonces.
 * 4. DATA & MUTABILITY:
 *    - Owns:      Stateless HTML template renderers for Attention Radar cards and Frontier slot telemetry.
 * 5. VERIFICATION & SIGN-OFF:
 *    - Tests:     `node server/assets/build_cockpit.mjs` & `python -X utf8 scripts/publish_public.py --dry-run`
 */

import {
  esc,
  fmtAgeShort,
  fmtTok,
  fmtWinPreset,
  fmtWinPresetLong,
  parseRecChoice,
} from './cockpit_utils.mjs';

export function renderRadarTopBar(snap, state, serverPort) {
  const focus = snap?.focus || {};
  const realAsks = (snap?.asks || []).filter((a) => a.ask_id !== 'sys-close-triage');
  const triageDue =
    snap?.close_triage?.due && (snap?.close_triage?.candidates?.length || 0) > 0 ? 1 : 0;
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
              <span class="muted-xs mono">:${serverPort}</span>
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

export function renderAskCard(a, state) {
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

export function renderCloseTriageCard(triage, state) {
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
          ${cands
            .map((c) => {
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
            })
            .join('')}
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

export function renderTokenBurnCard(burn, state) {
  if (!burn) return '';
  const g = burn.guardrail || {};
  const status = g.status || 'GREEN_OK';
  const activeFrontier = g.active_frontier_count ?? g.active_carbon_count ?? 0;
  const cap = g.frontier_chat_cap ?? g.carbon_chat_cap ?? 2;
  const winMins = g.active_window_mins || 10;
  const winLabel = fmtWinPreset(winMins);
  const winLong = fmtWinPresetLong(winMins);
  const isAlarm = status === 'RED_CARBON_ALARM' || status === 'RED_FRONTIER_ALARM';
  const isFull = status === 'YELLOW_CARBON_FULL' || status === 'YELLOW_FRONTIER_FULL';
  const pillCls = isAlarm ? 'pill-danger' : isFull ? 'pill-warn' : 'pill-ok';
  const borderCol = isAlarm ? '#ef4444' : isFull ? '#f59e0b' : '#22c55e';
  const activeChats =
    burn.active_chats && burn.active_chats.length > 0
      ? burn.active_chats
      : burn.active_frontier_chats || burn.active_carbon_chats || [];
  const activeTotal = Math.max(g.active_chats_10m || 0, activeChats.length, activeFrontier);
  const w5 = burn.win_5h || {};
  const w24 = burn.win_24h || {};
  const w7 = burn.win_7d || {};
  const wAll = burn.win_all || {};
  const models = burn.models_24h || [];
  const compact = burn.compact_candidates || [];
  const open = isAlarm || Boolean(state.openSections.burn);
  const busy = state.busyKey === '__burn__' ? 'disabled' : '';
  const frontierSharePct = Number(
    g.frontier_24h_weight_pct ?? g.carbon_24h_weight_pct ?? 0
  ).toFixed(1);

  return `
    <section class="card collapsible" style="border-left: 3px solid ${borderCol};">
      <div class="row-between" style="padding: 8px 10px 8px 12px;">
        <button class="collapse-btn" style="padding: 0; width: auto; flex: 1; justify-content: flex-start; gap: 7px;" data-collapse="burn">
          <span class="pill ${pillCls}">${isAlarm ? '⚠' : '●'} Act:${activeTotal} (&le;${winLabel}) • Frontier:${activeFrontier}/${cap}</span>
          <span class="mono muted-xs">• 5h <b>${w5.turns || 0}t</b> (${Number(w5.cache_hit_pct || 0).toFixed(0)}% hit)</span>
          ${compact.length > 0 ? `<span class="pill pill-warn">⚡ ${compact.length} /compact</span>` : ''}
        </button>
        <div class="btn-group">
          <select id="selActiveWindow" class="inp inp-select-xs" ${busy} title="Active chats time window (Frontier alarm stays ≤10m)">
            <option value="10" ${winMins === 10 ? 'selected' : ''}>10 min</option>
            <option value="60" ${winMins === 60 ? 'selected' : ''}>1 hour</option>
            <option value="240" ${winMins === 240 ? 'selected' : ''}>4 hours</option>
          </select>
          <button class="btn btn-xs btn-ghost" data-slot-cap="${Math.max(1, cap - 1)}" ${busy || cap <= 1 ? 'disabled' : ''} title="Decrease Frontier slot cap">−</button>
          <span class="muted-xs mono" title="Max concurrent Frontier chats (Opus / Gemini Pro / GPT-5 / o3)">cap:${cap}</span>
          <button class="btn btn-xs btn-ghost" data-slot-cap="${Math.min(10, cap + 1)}" ${busy || cap >= 10 ? 'disabled' : ''} title="Increase Frontier slot cap">+</button>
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
                        ${isAlarm ? `⚠ Frontier Slot Limit (Act:${activeTotal} &le;${winLabel} • Frontier ${activeFrontier}/${cap} &le;10m) — move sub-tasks to a fast model:` : `Active Chats &le;${winLabel} (${activeTotal} total • Frontier ${activeFrontier}/${cap} &le;10m):`}
                      </div>
                      <div class="stack active-chats-scroll" style="gap: 4px;">
                      ${activeChats
                        .map((c) => {
                          const ageS = Number(c.last_turn_age_secs || 0);
                          const ageLabel = fmtAgeShort(ageS);
                          const isFront = Boolean(c.is_frontier ?? c.is_carbon);
                          const rowBorder = isFront ? borderCol : '#38bdf8';
                          const isSelected = state.selectedActiveChatId === c.conversation_id;
                          const selMark = isSelected
                            ? '<span class="live-text bold" style="margin-right:3px;">▸</span>'
                            : '';
                          const tags = `${selMark}${isFront ? '<span class="pill pill-warn" style="padding:0 4px;font-size:10px;">F</span> ' : ''}${c.is_running ? '<span class="live-text bold" style="font-size:10px;">● LIVE</span> ' : ''}`;
                          const evSuffix =
                            c.events_10m && c.events_10m !== c.turns_10m
                              ? ` (${c.events_10m}ev)`
                              : '';
                          const childCnt = Number(c.running_child_count || 0);
                          const children = Array.isArray(c.running_children)
                            ? c.running_children
                            : [];
                          const childrenOpen =
                            childCnt > 0 && Boolean(state.expandedChildChats[c.conversation_id]);
                          const childPill =
                            childCnt > 0
                              ? `<button class="btn btn-xs btn-ghost" style="padding:0 6px;border-color:rgba(56,189,248,0.55);color:#bae6fd;" data-toggle-chat-children="${esc(c.conversation_id)}" title="Show / hide running child subagents">${childrenOpen ? '▾' : '▸'} ${childCnt} child</button>`
                              : '';
                          const childList =
                            childrenOpen && children.length > 0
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
                      <div class="muted-xs bold">Last 24h by Model (Frontier share: ${frontierSharePct}%)</div>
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
                        .map((c) => {
                          const fTurns = c.frontier_turns ?? c.carbon_turns ?? 0;
                          return `
                        <div class="compact-row" style="border-left: 2px solid #f59e0b;">
                          <div class="min-w-0 flex-1">
                            <div class="compact-title truncate">${esc(c.label)}</div>
                            <div class="muted-xs mono">${c.turns}t (F:${fTurns}) • avg ${fmtTok(c.avg_context)} • ${Number(c.api_equiv_usd || 0).toFixed(1)}wt</div>
                          </div>
                          <button class="btn btn-xs btn-ghost" data-copy-conv="${esc(c.conversation_id)}" data-copy-title="${esc(c.label)}" title="Copy conversation:// link">🔗</button>
                        </div>`;
                        })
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

export function renderRadarTab(snap, state) {
  const asks = (snap?.asks || []).filter((a) => a.ask_id !== 'sys-close-triage');
  const triage = snap?.close_triage || { due: false, candidates: [] };
  const waiting = snap?.waiting || [];
  const running = snap?.running || [];
  const parked = snap?.parked_threads || [];
  const lsErr = snap?.ls_error;

  const closeTriageHtml = renderCloseTriageCard(triage, state);
  const tokenBurnHtml = renderTokenBurnCard(snap?.token_burn, state);

  const asksHtml = asks.length
    ? `<section class="section">
         <div class="section-hdr"><span class="section-label live-text">⚡ Agent A/B Decisions (${asks.length})</span></div>
         <div class="stack">${asks.map((a) => renderAskCard(a, state)).join('')}</div>
       </section>`
    : '';

  const waitingHtml =
    waiting.length === 0
      ? `<div class="card empty-card">
         <div class="ok-title">✓ Zero Chats Waiting On You</div>
         <div class="muted-xs">Deep-focus or recharge guilt-free.</div>
       </div>`
      : waiting
          .map((t) => {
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
          })
          .join('');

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
                : running
                    .map(
                      (t) => `
                    <div class="compact-row" style="border-left: 3px solid ${esc(t.spine_hex)};">
                      <div class="min-w-0 flex-1">
                        <div class="compact-title">${esc(t.proj_icon)} ${esc(t.topic)} <span class="muted-xs">(${esc(t.proj_name)})</span></div>
                      </div>
                      <span class="pill pill-info">Running</span>
                    </div>`
                    )
                    .join('')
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
                : parked
                    .map(
                      (t) => `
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
                    </div>`
                    )
                    .join('')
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
