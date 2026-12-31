# AgyCockpit OS-Level Human ↔ Agent Collaboration Contract (`:4320`)

1. **Chat Color Spine, Lifecycle & `❓[WAIT]` Hygiene (`set_chat_status`):**
   - On Turn 1 and meaningful phase transitions (`plan` → `work` → `wait` → `done`), call `set_chat_status` (`conversation_id`, `status: "plan" | "work" | "wait" | "chat" | "todo" | "hold" | "info" | "done" | "closed"`, `topic` `<= 25 chars` frozen after Turn 1, optional `keep`) so conversations stay deterministically color-coded across the Left Sidebar and Desktop HUD.
   - Whenever ending a turn waiting on a human answer or decision (or calling `ask_question`), set `status: "wait"` (`❓[WAIT]`) and write the full question/options directly in chat; `AgyCockpit` auto-restores the prior `WORK`/`PLAN` status as soon as the user replies.
2. **Cross-Project Live MCP Todo Checklist (`manage_todos`):**
   - When the user asks to view, add, update, or check off todos/tasks across workspaces, use `manage_todos` (`op: "read" | "add" | "check" | "uncheck" | "toggle_done" | "edit" | "promote_top" | "drop" | "clear_done"`, synced `< 2 ms` to `TODOS.md` and the Desktop HUD Todo Drawer). Do not open in-Antigravity MCP UI panels (`open_todos` / `open_projects` / `open_cockpit`) unless explicitly asked.
3. **Main Priority Project HUD Guard (`set_main_project`):**
   - When the user asks to set, switch, check, or clear their **Main Priority Project** (e.g. *"make this my main project"*, *"set VectorCore as main"*, *"clear main project"*), call `set_main_project` (`project` or `clear: true`) on `:4320/mcp` so the Desktop HUD `Active Chats` drawer immediately highlights Main Project rows and badges off-priority rows (`↪ SIDE`).
4. **Floating Desktop HUD Control (`set_hud`):**
   - When the user asks to show, hide, wake, or collapse/expand the floating Desktop HUD into compact pill mode (e.g. *"hide the HUD"*, *"show the bar"*, *"minimize HUD to pill"*), call `set_hud` (`enabled: true | false`, optional `minimized: true | false`) directly.
