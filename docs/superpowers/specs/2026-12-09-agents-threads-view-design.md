# Agents panel: Threads view + New Session dialog

Date: 2026-12-09. Approved from mockup `agents-sidebar-t3.html` (variant "Threads + dòng xem trước").

## Why
The user wants a t3code-style flat agent list besides the folder view, switchable, and one
place to start a session anywhere (any folder, optionally in a new worktree).

## Design
- Header: two buttons `view_folders` / `view_threads` (global, saved in state file `agents-view`).
- Threads view (`MainWindow::render_agents`, `threads`): every shown agent (respecting the
  workspace picker and state filter) is a card (template `agents.thread`): folder initial + name,
  state/time, title, latest words, worktree tag + agent icon. Shelves (`agents.shelf`):
  Pinned (pins, in memory), Working (Blocked first), Recent (most recent first, 8 then
  "Show N more").
- The header's terminal button became `new_session` (message-square-plus): dialog
  `dialog.new_session`: search, Open folders (home first), Recent folders not open, Choose
  Folder…, New worktree switch (git only) + name, agent (Claude, Codex if known, Shell), Start.
  Start opens the folder if needed (`open_folder`), or makes the worktree
  (`make_worktree_then`), then a tab of that agent there.

## Left / not done
- Pins are not saved across restarts.
- The folder list shows paths, not branches.
