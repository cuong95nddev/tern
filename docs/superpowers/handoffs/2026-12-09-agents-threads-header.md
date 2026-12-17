# Handoff: agents panel — threads view, filter, New Session, header cleanup (2026-12-09)

Talk to the user in Vietnamese; code/comments in English; UI through the template engine
(templates.json + style.rs elements, behavior via frame/slot). The user tests themselves after an
install: build, fmt, clippy -D warnings, tests, then `TERN_KEEP_RUNNING=1 scripts/install-macos.sh`
(user asked to install; they restart Tern). Everything below is UNCOMMITTED on main, mixed with the
earlier uncommitted sidebar/worktree work (see handoffs 2026-12-07, 2026-12-08).

## Done this session (all installed)
1. Viewer header "Reveal in Finder" button (viewer.rs `reveal` frame, templates.json file header).
2. Workspace filter (funnel) on the agents header: `MainWindow.hidden` (paths), `pick_rows`,
   `shows()` (active / Blocked stay, tagged "hidden"), popover template `agents.pick`, search,
   "Only Folders with Activity", "Show All", drag a folder row to reorder. Session: top-level
   `hide\t<path>` lines after `window` (window_state.rs, test `hide_lines_belong_to_their_window`).
   Spec specs/2026-12-09-agents-workspace-filter-design.md.
3. Threads view (t3code-style), spec specs/2026-12-09-agents-threads-view-design.md:
   header buttons `view_folders`/`view_threads` (window_state::agents_threads, file `agents-view`);
   render_agents builds `Thread` rows then shelves Pinned/Working/Recent (SHELVES, RECENT_SHOWN=8,
   closed_shelves, shelf_more); templates `agents.thread` (agent icon slot top-left, project, status,
   title, say/doing, worktree row when `thread_wt`), `agents.shelf`, `agents.more`.
   Pins persisted per workspace: Workspace.pinned, is_pinned/toggle_pin, SavedWorkspace.pinned
   (`\t\tpinned\t<tab indices>`). Workspace::tab_since, new_tab_running.
4. New Session dialog (header chat button `new_session`, ⌘⌥N action NewSession):
   ask_new_session in main_window.rs — Folder = searchable Select combobox (FolderItem,
   folder_items, template `new_session.option`, groups Open/Recent + CHOOSE_FOLDER → native picker),
   New worktree switch (git only) + name input, agent buttons (session_agents: Claude, Codex if
   registered, Shell), footer `dialog.new_session.footer`. start_session / make_worktree_then /
   new_tab_in. SessionRow (branch via tern_fs::worktree::branch_of), SessionPick.
5. Clock: terminal_view set_hook_status sets status_since from hook main_agent.since
   (agents::instant_of_epoch_ms) so running/finished time survives restart and "seen";
   chat_view keeps status_since on Done→None.
6. dirs::data(): debug builds on macOS honor XDG_DATA_HOME (dev app no longer pollutes real
   recent/session). Release-only dead-code warnings gated with #[cfg(debug_assertions)]
   (arrange.rs, floating.rs, git_log_view.rs, chat_view.rs, main_window toggle_floating).
   Icons added to file_icons ExtraIcons: Funnel, House, MessageSquarePlus, Pin.

## Header cleanup — DONE, installed (2026-12-09)
Header: new_session, pick (settings icon), close. Popover `agents.pick` begins with frames
`pick_folders`/`pick_threads`/`pick_open` + separator; pick_menu takes the popover's
WeakEntity<PopoverState> to dismiss on Open Workspace…. Not tested live.

## Was left (now done)
Agents header shows only 3 icons: chat (new_session), settings, ✕.
- Remove the "Open Workspace…" (folder-plus) header button and the view_folders/view_threads buttons
  and the funnel from the header.
- The funnel button becomes a settings icon (`settings` bundled) opening the existing popover
  (`agents.pick`, MainWindow::pick_menu) extended with: view switch (Folders / Threads),
  "Open Workspace…" (dispatch OpenFolder), then the workspace checklist as now.
  Keep the "n/total" badge + red alert dot on the settings button when filtering.
- Templates: `agents.header.buttons` in crates/tern-app/src/templates.json; frames handled in
  render_agents' header closure (`pick`, `view_folders`, `view_threads`, `open`, `new_session`, `close`).
Then build/clippy/test, install, report in Vietnamese.

## Not tested live
Threads view, pins, worktree from dialog, restart clock. Windows clippy (cargo xwin) before any push.
Mockups: scratchpad agents-sidebar-t3.html (may be gone).
