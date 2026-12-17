# Handoff: Settings ▸ Workspaces page (2026-12-09)

Talk to the user in Vietnamese; code/comments in English; UI through the template engine
(templates.json + style.rs elements, behavior via frame/slot; template slot names must be listed in
`template/mod.rs` SLOTS). Workflow the user wants: build, fmt, clippy -D warnings (CI command:
`cargo clippy --locked --workspace --all-targets -- -D warnings`), `cargo test -p tern-app`, then
`TERN_KEEP_RUNNING=1 scripts/install-macos.sh` (user asked to install each time; they restart Tern),
then **`cargo clean`** (disk is nearly full; memory clean-after-build). Everything is UNCOMMITTED on
main, mixed with earlier uncommitted agents-sidebar work (handoffs 2026-12-07/08/09).

## Done earlier today (installed)
Agents panel: header = New Session / ⚙ popover / ✕; popover = Agents by Folder / Agents as Threads,
separator, workspace filter (no Open Workspace, no Only-Activity/Show-All/footer). Threads view: no
shelves (pinned first, then workspace/tab order; never auto-reorders); card row 1 = agent icon,
project tag (color per name: workspace::name_color, not bold, max 150px), branch as muted text
(agents.thread.branch), time at the right edge; no seen tick; pin/✕ appear over the time on hover.
New Session dialog: Folder (Choose Folder… first, 240px list), Worktree Select (None / existing /
New Worktree… → name input), Agent, Account (Claude, ≥2 accounts; dialog.pick_account.item rows).
Vendored gpui-component list now measures each section header (vendor/gpui-component/src/list/*).
Agents-panel labels no longer capped at 28 chars (workspace.rs short_label only for the tab strip).

## Task now: Settings ▸ Workspaces (user approved mockup)
Mockup: scratchpad workspaces-page.html (may be gone). Research (Orca, t3code in
/Users/cuongpham/ws/tern-ws/refs): Orca has a "Clean up workspaces" dialog with status labels and
safety (dirty → force, stop agents, keep unmerged branch); t3code has Settings→Projects
archive/remove and auto-cleanup rules (not doing auto rules yet).

Design (agreed):
- New page in the Settings window (settings_window.rs): Section::Workspaces, nav icon "folder".
  Lists folders open now (main_window::open_roots) + recent (window_state::recent_folders), grouped
  by project: git main checkout (worktree::git_dirs(f) is some → worktree::main_root), root of
  several repos (root_worktree::of(f) → rw.root; root_worktree::is_root), else the folder. Under
  each: its worktrees (worktree::list(main) minus main/prunable; root_worktree::list(root)).
- Row: checkbox, icon, name (+ tilde path for folders), chips Open / Running (jobs) / N uncommitted
  (worktree::changes, crate::worktrees::root_changes) / N unpushed (worktree::unpushed) / Merged
  (worktree::merged(main, branch); root: all repos) / Several repos / Not git, branch, last used
  (worktree::last_used, "now/5m/3h/2d"), size (background walk, cap entries). Hover actions: Open
  (main_window::open_folder), Reveal (cx.reveal_path), folder: Remove from List (close_folder(force)
  + window_state::forget_recent; files stay), worktree: Delete Worktree….
- Toolbar: search input, filters All/Open/Worktrees/Merged, refresh, "Select Merged & Clean"
  (merged, 0 changes, 0 unpushed, nothing running). Footer when selected: count, Clear, Delete/Remove….
- Confirm: native window.prompt listing each item; button "Force Delete" when any worktree has
  changes (else "Delete"/"Remove"). Then close_folder(path, true) for each, background
  crate::worktrees::remove(main,w,force) (find via worktrees::find(&p, &p.to_string_lossy())) or
  remove_root(rw, force); main_window::refresh_worktrees; report line on the page; rescan.
- Implement as its own entity (new file crates/tern-app/src/workspaces_page.rs, Render) put in the
  settings template's `extra` slot; make settings.group hide when a page has no rows (has_rows var).
- Entry points: action ManageWorkspaces (settings_window, on_action → open at section; refactor the
  debug-only `show` into a non-debug open_at), palette cmd "Manage Workspaces…", and a
  "Manage Workspaces…" row in the agents ⚙ popover (agents.pick, frame e.g. pick_manage; re-add
  the WeakEntity<PopoverState> param to MainWindow::pick_menu to dismiss it).
- Templates: settings.workspaces, settings.ws.row; style elements settings.ws.* (row, chip,
  detail, filter, footer). Icons available: folder, folder-open, git-branch, external-link, trash,
  minus, refresh-cw, check.

## Done for it so far (not built yet; unused → clippy dead-code until the page uses them)
- crates/tern-fs/src/worktree.rs: `unpushed(path)`, `last_used(path)`.
- crates/tern-app/src/window_state.rs: `forget_recent(root)`.
- crates/tern-app/src/main_window.rs: `pub fn open_roots(cx)` (before prompt_open_folder).
Existing helpers to use: main_window::close_folder(root, force, cx), open_folder(root, cx),
refresh_worktrees(cx); crate::worktrees::{find, remove, remove_root, root_changes}.

## Then
Build/check/install/clean as above, report in Vietnamese. Not tested live: everything from today
(dev app has no agents). Windows clippy (cargo xwin) before any push.

## Status (later 2026-12-09): page built and installed
- crates/tern-app/src/workspaces_page.rs (WorkspacesPage entity, scan in background, sizes counted after,
  capped at 200k entries, "+"), templates settings.workspaces / settings.ws.row, style elements settings.ws.*.
- settings_window.rs: Section::Workspaces, action ManageWorkspaces + open_workspaces()/open_at();
  settings.group hidden when has_rows is false; page rescans each time it is selected.
- Entry points: palette "Manage Workspaces…", agents ⚙ popover row (frame pick_manage; pick_menu takes the
  WeakEntity<PopoverState> to dismiss).
- Merged = branch worked_on && merged (as prune); Select Merged & Clean picks merged worktrees with 0 changes,
  0 unpushed, nothing running, then the same confirm. Force only for items with uncommitted changes.
- Checked: build, fmt, clippy -D warnings, 337 tests, looked at it in the dev app (list, chips, select + footer,
  hover actions). NOT tried live: the actual delete/remove (the only worktree there was a real Orca one).
- Uncommitted on main with the other agents-sidebar work. Windows clippy (cargo xwin) before any push.
