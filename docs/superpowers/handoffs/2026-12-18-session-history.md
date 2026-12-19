# Handoff: Session History panel (2026-12-18)

Talk to the user in Vietnamese; code and comments in English. UI goes through the
template engine (`templates.json` + frames), never hand-built `div()`.

## Task

The user asked for a session history page "like Orca / T3", then said "cứ làm theo Orca
luôn" (just follow Orca). Orca's "Agent Session History" (refs/orca, `aiVault` in code)
was the model. T3 has no native history browser (it imports per project), so it was not
followed.

## State

Everything is **uncommitted and NOT installed** (do not run install-macos.sh unless asked).
The dev app ("Tern Dev", `scripts/dev-app-macos.sh`) is running for the user with their
real config. Tests: `cargo test -p tern-app` 427 pass, `-p tern-chat` 209 pass; clippy clean.
Another Claude session works in the same tree (`link_text.rs`, chat links): don't touch
its files.

## What is built

- **Data** `crates/tern-chat/src/history.rs`: `scan(sources, depth, scope)` reads
  Claude `<config>/projects/*/*.jsonl` and Codex `<home>/sessions/**/rollout-*.jsonl`
  (titles from `session_index.jsonl`; sub-agent rollouts skipped). It keeps a
  path+mtime+size cache (static), parses in parallel threads, and reads only the first
  and last 1 MB of files over 8 MB (`messages: None` for those). Cold scan ~0.4 s
  release, warm ~7 ms. Ignored test `real_scan` times it on this machine.
  Only `accounts::default_dir()` is scanned: every Claude account symlinks `projects` there.
  `sessions::saved` uses it for Codex too, so `/resume` lists Codex sessions.
- **Panel** `crates/tern-app/src/history_view.rs`: part `history` in the right dock
  (hidden at first; listed in `NEW_WIDGETS`/`HIDDEN_AT_FIRST`, `PARTS`, `SLOTS`, dock icon
  `rotate-ccw-clock`, letter R, title "Session History").
  - It has two levels. It opens on the sessions of the folder or worktree the active tab
    works in: Workspace `render` calls `history.set_current(changes_shown → worktree or
    root)`. The crumb's ← goes to "All folders": one row per folder (`folder_key`: Tern
    worktree, else the git root, else the cwd), with each worktree nested under its repo.
    The current folder is highlighted. A click opens that folder.
  - A search in the outer list looks in every folder.
  - View menu (`menu.history_view`): agents Claude/Codex, Group By Project/Agent/None,
    Sort Updated/Created.
  - Rows: title, age, 2-line "You:/Claude:" preview, then a meta line
    (agent · msgs · model|folder · branch). A click expands to show the first prompt, the
    path, and Resume in Chat / Terminal / View Log. A double click resumes in chat.
    The right-click menu is `menu.history_session`: resume ×2, View Log, Reveal, Open
    Working Folder, Copy ID / Resume Command / Log Path, Delete… (to Trash, after confirm).
  - In a tab, the search box sits in the title bar (`panel_header` "search" slot, like the
    explorer). Otherwise it sits in the `history.search.row`.
  - `style.rs`: `HEADER` lost `tabbed_margin`; it moved to a new `HEADER_MARGIN` group,
    and every other header uses `&[HEADER, HEADER_MARGIN]`. `history.header` uses
    margin 8 so the search box lines up with the rows. A style prop must not appear twice
    in one element: the test `every_default_resolves` fails if it does.
- **Resume elsewhere**: `WorkspaceEvent::OpenSession` goes to `MainWindow::open_session`,
  which runs `open_folder` and then `Workspace::open_saved_session`. The floating
  workspace uses `main_window::open_session`. A tab that already shows the session comes
  forward instead.
- **Pane breadcrumb** (user request): the colored monogram avatar was removed before the
  project name. `/ <worktree>` (the active tab's worktree) was added in
  `pane_tab_bar.lead` and the pane header. Both cut with … (`pane_header.project`
  max 180, `pane_header.worktree` max 160). The `worktree` var is set in
  `Workspace::project_vars`.
- `settings.rs` template docs updated for `history*`.

## Verified live (dev app, scratch XDG dirs)

These were seen working: open the panel; inner/outer navigation; open a worktree; search
across folders; resume a Claude session in chat here; resume a Codex session in another
folder (it opened that workspace); the context menu; the new spacing (inner view).

Second pass (same day), in a separate "Tern Test" app bundle with a scratch `HOME`,
`CLAUDE_CONFIG_DIR` and fake sessions:
- Delete: the `.jsonl` and the folder of the same name beside it (Claude's sub-agents,
  tool results) both go to the Trash (`Session::files`, tested), and the list reads again.
- Resume in Terminal: a terminal tab runs `claude --resume ID` in the right workspace.
- "All folders": current folder highlighted, worktree nested under its repo, long names cut.
- Resuming a worktree's session opens the worktree's workspace.
- Breadcrumb fixed: a workspace that is a Tern worktree (`REPO/.worktrees/NAME`) now reads
  `REPO / NAME /` (was `NAME /`); the project name no longer shrinks (its max_width cuts
  it), only the worktree does; `pane_tab_bar.lead` max_width 200 → 380 (it hid the worktree).

New debug control commands (control.rs): `history-show`, `history-state` (reads first if
the panel was never drawn), `history-resume IX chat|term`, `history-delete IX` (no prompt).

Tips: a second debug Tern needs its own `HOME` (the instance lock is under
~/Library/Caches/dev.tern). Don't `cp` over `target/debug/Tern Dev.app`'s binary while the
user's dev app runs; copy into another bundle. An occluded window isn't redrawn, so
screencapture shows stale frames: use that instance's own `tern --shot` (render_to_image)
with the same env instead.

## Left

- The `/ worktree` crumb in a repo workspace whose tab is bound to a worktree (not a
  worktree workspace) is untested live.
- vs Orca, not done: full-text search, persisted view options, subagent list, hand off,
  drag to tab, other agents (Gemini, OpenCode…).
- Folder counts in "All folders" count only the newest 250 sessions overall
  ("Show more sessions" reads more).
- Before any push: CI checks + Windows clippy (`cargo xwin`), per memory.
