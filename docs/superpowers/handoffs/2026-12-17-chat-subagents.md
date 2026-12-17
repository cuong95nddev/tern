# Handoff: chat subagents (2026-12-17)

## Task
The native chat (Claude, then Codex) had no subagent support. A subagent's Bash
`task_started`/`task_notification` frames leaked as ⓘ notice rows, and its work
was dropped. The user asked for everything Orca and T3 Code do. The design is
T3's (one design, see memory `one-design-like-t3`) and the frame parsing is
Orca's. The refs are in `../refs/orca` and `../refs/t3code`.

## State
- Round 1 (Claude subagents) was built and INSTALLED at 16:27.
- Round 2 (Codex, sidebar badge, web Stop, waiting row) is built but NOT
  installed. The user was asked whether to install it and had not answered.
  Run `scripts/install-macos.sh` only after they say yes.
- Nothing is committed. The tree also holds other sessions' uncommitted work.
- Tests pass: tern-chat 202, tern-app 418, tern-web 48. clippy and fmt are
  clean, and `node --check` passes on chat.js.

## What was built
### tern-chat
- `model.rs` adds the following types and fields:
  - `Subagent` (tool_id, task_id, title, kind, prompt, model, background,
    state, progress, tokens, tool_uses, started, ms, result, and its own
    `transcript`).
  - `AgentState` (Running, Waiting, Completed, Failed, Stopped; `settle` latches
    once it ends).
  - `BackgroundTask` and `is_agent_task`.
  - `Entry::AgentNews` (a background agent ended).
  - `Ask.agent` (the asking subagent's task id).
  - `Transcript.agents` (nested per subagent) and `Transcript.background`.
  - Helpers: `agent`, `agent_mut`, `agent_by_task`, `agent_parent`, `tool`,
    `holder_of_mut`, `agent_state`, `running_agents`.
- `claude/fold.rs`:
  - `apply` routes frames with a `parent_tool_use_id` through
    `subagent_frame` into a child `ClaudeFold` (`child: true`, `children` map).
  - `task()` folds `task_started`, `task_progress`, `task_updated` and
    `task_notification`, so none becomes a row.
  - `background_tasks_changed` fills `t.background`.
  - `agent_result` and `agent_report`/`handback_text` read the Agent call's
    result: they strip the hand-back frame and the `agentId`/`<usage>` lines,
    and treat an async launch as "running in the background".
  - A `<task-notification>` user line becomes `AgentNews`.
  - `load_agents` reads `<session>/subagents/agent-<id>.jsonl` and `.meta.json`
    for history.
  - A summary that only repeats the agent's title is not kept as its result.
- `control.rs` adds `Control::StopTask { task_id }` and
  `ControlReply::Stopping`. Claude's wire for it is `stop_task` in
  `launch.rs`.
- `codex/app_server.rs`:
  - `sub_agent_item` handles `subAgentActivity` (started/completed) and
    `collabAgentToolCall` with tool `spawnAgent`.
  - Each child thread is folded by a child `CodexDriver` (`subthreads`,
    `children`, `sub_agent_line`, `fold_line_value`).
  - `control_line(StopTask)` sends `turn/interrupt` on the child thread.
  - Approvals from a sub-agent set `Ask.agent` and no longer push its tools
    into the main chat.
  - The title comes from the agent path (`agent_path_title`).
- `timeline.rs`:
  - New rows `Row::Agent { ix, nested }` and `Row::Agents(Vec)` (a group); new
    `Open::Agents`.
  - `kept()` keeps the call of a subagent that is still live.
  - Var builders: `agent_vars`, `agent_view_vars` (the view's header and
    foot), `background_vars`, `state_vars`.
  - Label helpers: `model_label`, `kind_label`, `display_title`, `one_line`,
    `agent_time`, `tokens_label`.
  - The Activity row shows "Waiting on N subagents".
- `summary::is_agent_tool`.
- Fixtures from real runs: `claude/fixtures/subagents.jsonl` and
  `codex/fixtures/subagent.jsonl`.

### tern-app
- Templates in `templates.json`: `chat.agent.mark`, `chat.agent`,
  `chat.agents`, `chat.agent_head`, `chat.agent_foot`, `chat.background`.
- The approval card shows an `ask_from` line.
- The sidebar rows (thread row and tab row) show a bot badge, `{subagents}`.
- Elements are in `style.rs` (`chat.agent*`, `chat.agents`,
  `chat.agent_head`/`foot`, `chat.background*`).
- `chat_view.rs`:
  - `viewing` (the subagent shown) swaps the drawn transcript via
    `shown()`/`shown_of()`.
  - Also: `view_agent`, `forget_drawn`, `view_parent`, `follow_background`
    (a ticker while background work runs), `stop_tasks`, `agent_scope`,
    `running_subagents()`.
  - New frames and buttons: `open_agent`, `agent_back`, `agent_stop`,
    `background_details`, `background_stop`, `background_stop_one`,
    `background_open`.
  - The debug command `chat-agent N|back` is wired in `workspace.rs`.
- `agents.rs`: `chat_ring_vars` shows the monitoring ring and the
  "N subagents running" tip.

### tern-web
- `chat.rs`: `agent_view` (toggle keys `Agent:<id>`, `AgentBack`,
  `Background`), `stop_tasks`, and foot vars for the view and the background
  line, with slots `background_ids` and `background_agents`.
- `bridge.rs`: message `{"t":"stoptask","task"?}`, allowed for the drive role
  only.
- Page: `chat.js` (`open_agent`, `drawHead`, background buttons),
  `index.html` (`#chat-head`), `style.css`.

## Round 3 (done, not installed)
- Codex sub-agent history on resume: `rollout::sub_agents` reads the
  parent's `SubAgentActivity` items and each sub-agent's own rollout
  (found by its thread id; only the lines from its session_meta's
  `subagent_history_start_ordinal` on, since it starts as a copy of the
  parent's). `history` shows a started one as its Agent card's call.
  `CodexDriver::load` fills `t.agents` and `know_agents` registers the
  threads, so a sub-agent's lines after the resume go to its view. The
  spawn prompt is encrypted in the rollout, so the title comes from
  `agent_path`. Fixtures: `codex/fixtures/sub_parent.jsonl`, `sub_child.jsonl`.
- Esc in the composer while a subagent's view shows goes back (like Back).
- Tests: tern-chat 205, tern-app 418, tern-web 48; clippy and fmt clean.

## Left to do
- Install rounds 2-3 once the user says yes (`scripts/install-macos.sh`).
- Nobody has seen round 2-3 in the UI. Check the Codex cards (live and
  resumed), the sidebar badge and the web Stop live.
- Nobody has checked the web subagent view on a phone.

## Notes
- Debug app: `XDG_CONFIG_HOME=/tmp/tern-dev-cfg TERN_CONTROL=target/dev.sock scripts/dev-app-macos.sh <folder>`.
  Get the window id with the Swift helper in `/tmp/tern-dev-tools/winid.swift`.
  Its session is shared with other work (a draft was typed in it), so take
  care before driving it.
