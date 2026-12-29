# Antigravity Cockpit OS-Level Human ↔ Agent Collaboration Contract (`:4320`)

1. **Cross-Project Live `ask_architect` A/B HUD (`http://127.0.0.1:4320/mcp`):**
   - On genuine **Option A vs. Option B** forks where you can continue immediately once answered, call `ask_architect` (`project`, `question` `<= 140 chars`, `option_a` & `option_b` `<= 115 chars` crisp headline + key tradeoff, `recommendation` `"Option A|B — <1-clause why>"`, `context_line`, `details` `<= 6` `\n`-separated bullets for itemized specs/risks, `conversation_id`). Execute same-turn on `status: "answered"`; stop before irreversible edits with a 2-line summary on `status: "parked"`.
2. **Cross-Project Live MCP Todo Checklist (`manage_todos`):**
   - When the user asks to view, add, update, or check off todos/tasks across workspaces, use `manage_todos` (`op: "read" | "add" | "check" | "uncheck" | "toggle_done" | "edit" | "promote_top" | "drop" | "clear_done"`, synced `< 2 ms` to `TODOS.md`, workspace `SIDETRACKS.md`, and the Desktop HUD Todo Drawer). Do not open in-Antigravity MCP UI panels (`open_todos` / `open_projects` / `open_cockpit`) unless explicitly asked.
3. **Main Priority Project HUD Guard (`set_main_project`):**
   - When the user asks to set, switch, check, or clear their **Main Priority Project** (e.g. *"make this my main project"*, *"set VectorCore as main"*, *"clear main project"*), call `set_main_project` (`project` or `clear: true`) on `:4320/mcp` so the Desktop HUD `Active Chats` drawer immediately highlights Main Project rows and badges off-priority rows (`↪ SIDE`).
4. **Chat Color Spine & Lifecycle Hygiene (`set_chat_status`):**
   - On Turn 1 and meaningful phase transitions (`plan` → `work` → `done`), call `set_chat_status` (`conversation_id`, `status: "plan" | "work" | "chat" | "todo" | "hold" | "info" | "done" | "closed"`, `topic` `<= 25 chars` frozen after Turn 1, optional `keep`) so conversations stay deterministically color-coded across the Left Sidebar and Desktop HUD.
