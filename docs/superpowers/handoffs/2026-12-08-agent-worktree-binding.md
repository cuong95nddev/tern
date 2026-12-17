# Handoff: agent ↔ worktree binding + Changes worktree list (2026-12-08)

## Task
An agent tab opened in a folder (e.g. `~/ws/talo6-ws`) that works in a worktree below it
(`.worktrees/t6ir-15794`, made by `tern --worktree create` from that tab) must show as
working there: tagged in the agents sidebar, and the Changes panel shows that worktree.
Then: the Changes panel lists the folder's worktrees (breadcrumb `Worktrees › name`),
picks one, removes one. User wants it done "đúng" (at the root, no workarounds).

## Research (refs/)
orca, t3code, herdr do NOT follow live moves. Orca binds tab→worktree at creation (env id);
its code notes Claude's hook `cwd` follows the Bash tool's `cd`. t3code binds per thread,
changed only by an explicit MCP handoff tool. We do: explicit binding first, guess as fallback.

## Done (all uncommitted on main, mixed with the sidebar redesign work; installed in /Applications)
- `crates/tern-fs/src/root_worktree.rs`: `containing(root, path)`, `place(root, path)` → Place
  {Worktree, Checkout, Neither}, `below(root)` → every Tern worktree below a folder (root worktrees
  + repos' `.worktrees`). Tests in the module.
- `crates/tern-app/src/workspace.rs`:
  - TermTab `works_in`, `hook_cwd`, `pinned`. `track_worktree` (hook cwd / edited paths; skipped when
    pinned; the folder itself is neutral, only a main checkout clears). `tab_works_in` (explicit),
    `set_works_in`. Saved in session (SavedTab::Agent `works_in: Option<(PathBuf, bool)>`,
    window_state.rs; encoded as path + "pinned").
  - Per-worktree ChangesView with own FsWatcher (`WorktreeChanges`, `worktree_changes`), since the
    folder watcher skips `.worktrees`.
  - Changes panel state: `ChangesPick` {List, Folder, Worktree}, picked per active tab
    (`changes_pick`), default = active tab's `works_in`. `changes_shown/changes_panel/shown_changes/
    pick_changes/read_below/list_worktrees`. `WorkspaceEvent::RemoveWorktree` →
    main_window `ask_remove_worktree` (existing confirm + removal).
  - Sidebar tag `wt_name` via `worktree_tag`.
- `crates/tern-app/src/worktrees_view.rs` (new): the list (template `worktrees`, `worktrees.row`,
  `worktrees.header.buttons` in templates.json).
- `crates/tern-app/src/changes_view.rs`: `crumb`, `set_crumb`, `ChangesEvent::Worktrees`, `total()` pub.
- `crates/tern-app/src/dock.rs`: `panel_header_with` (breadcrumb frame `crumb`, `buttons_from`);
  templates.json `panel_header` has the crumb.
- CLI (`agent_cli.rs`): `--worktree use [NAME|-]` (+guide text, parse test); create passes
  `work_in: true` (task --worktree passes false). UI ops in `agent_ui.rs`: `worktree_open` binds when
  work_in, `worktree_use`; `main_window::tab_works_in`.
- Verified in the debug app (screenshots): guess binding, neutral root after resume, checkout clears,
  `use x` pinned survives cd into main checkout, list/breadcrumb/open/hover-delete/confirm dialog.
  fmt, clippy -D warnings, tests (tern-app 333, tern-fs 57) pass.

## Verified live (2026-12-08, later session)
- `--worktree create demo` run by a Claude task in the debug app binds its tab: sidebar tag + Changes
  `Worktrees › demo` with the new file. `--worktree use demo` from a fresh tab binds too.
- Sidebar tag fix: the agent's title now shrinks first (shrink 1000), the tag keeps its text up to
  `agents.tab.worktree.max_width` (new element prop, default 96) and shrinks only after.
  NOT yet installed in /Applications (built in target/debug only).

## Left
- Not tested live: pressing Remove in the native
  confirm (TERN_CONTROL can't click native prompts) — removal path is the existing sidebar one.
- Session restore of `works_in` not tested live (debug app with TERN_CONTROL doesn't persist session).
- The user's "Ticket T6IR-15794" agent was made before this: it needs `tern --worktree use t6ir-15794` once.
- Windows clippy (cargo xwin) before any push; commit when the user asks.

## Testing recipe
Debug app: `scripts/dev-app-macos.sh FOLDER` with XDG_* in scratch + TERN_CONTROL socket; drive with
`printf 'cmd\n' | nc -U sock`; screenshot by window id (`screencapture -l`). Click coords are logical:
screenshot px × (1512/2552) on this display. Start agents with `target/debug/tern-app --task start claude …`
using the same env.

## Then: worktree cards (same day, uncommitted)
Spec docs/superpowers/specs/2026-12-08-worktree-cards-design.md, plan docs/superpowers/plans/2026-12-08-worktree-cards.md.
- main_window.rs render_agents: per main folder, its card (unbound tabs), then a `WorktreeCard` per worktree
  (below + member slots + main tabs with works_in), `Entry::Worktree{main,slot,path}`, `Entry::Note`,
  `collapsed_wt`. status_vars/tally take statuses.
- Changes worktree list REMOVED: worktrees_view.rs deleted, ChangesPick::List, crumb, dock panel_header_with
  (dock.rs back to HEAD), templates worktrees*. ChangesView::set_worktree → title "Changes · name".
- Workspace: worktrees_below, tab_worktree, show_changes_of, makes_worktrees (in_repo cached), worktree_tag pub(crate).
- Element agents.tab.worktree renamed agents.folder.worktree (max_width 160); new agents.note.
- Verified in debug app: unopened card + note, bound tab moves into card, + opens worktree with default tab,
  no hover background. fmt, clippy -D warnings, tests pass. Not installed; Windows clippy before push.
- Removing a worktree: its card dims and a line "◌ Removing…" shows under its name (element agents.folder.removing,
  Entry::Line, card state removing → agents.folder.removing_opacity) until done; folder name shrinks 1, tag 8; a failure leaves a line under its name (agents.error, Entry::Line)
  until the card is picked. MainWindow.removing / remove_failed. Verified live (user clicked the native prompt).
- Empty worktree cards show only their header (no "No sessions" line). Folder headers: no hover background.
