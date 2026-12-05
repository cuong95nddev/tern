# Handoff: root worktrees + tree-view agents sidebar (2026-12-05)

Talk to the user in Vietnamese; code and comments in English. UI only through the template engine
(`crates/tern-app/src/template/`, built-ins in `crates/tern-app/src/templates.json`).

## Context

The user works in `~/ws/talo6-ws`, a folder that is no git repository but holds several
(`talo6-dct-backend`, `talo6-dct-frontend`, `ir-automation-playwright`), with one agent at its root.
Per-repo worktrees showed as flat, same-named rows at the bottom of the agents sidebar.

## Done (committed on main, NOT pushed)

- `d3ffd5b` sidebar: a worktree whose repo isn't open shows in the open folder holding it (`main_window::group_for`).
- `68d98f1` spec `docs/superpowers/specs/2026-12-05-root-worktrees-design.md` (T3 Code "task folder" approach; prior art
  Orca/Herdr/T3 reviewed there). Plan: `docs/superpowers/plans/2026-12-05-root-worktrees.md`.
- `5aca6f7` `crates/tern-fs/src/root_worktree.rs`: ROOT/.worktrees/NAME mirrors the root (worktree per chosen repo, one
  branch, symlinks to other entries; unchosen repos never reachable; all-or-nothing create; `owner()`, `of()`, `find_root()`).
- `c79c1be` CLI: `tern --worktree create [--repos A,B] | add | ls | rm | prune` and `--task start --worktree` from a root
  (`crates/tern-app/src/worktrees.rs`, `agent_cli.rs`).
- `6406ffd` UI: root worktree cards, New Worktree dialog with repo checklist (`dialog.worktree.repo`), remove prompt,
  per-repo setups; also fixed a pre-existing panic (refresh_worktrees called inside a MainWindow update).

## Done: tree-view agents sidebar, user picked mockup "G1" (committed after 6406ffd)

Mockups (scratch, may be gone): `/private/tmp/claude-501/s/021859234333/scratchpad/sidebar-tree-messages.html`.
G1 = tree with indent guides: folder row (chevron, folder icon, name, dim "N worktrees") → its agents → one row per
worktree (branch icon + name only; NO repo rows under it, NO branch text) → that worktree's agents with the 2-line
latest message + tool line (existing `agents.recent` / `agents.recent.tool`). Indent 16px per level.

Changed files (uncommitted):
- `crates/tern-app/src/main_window.rs` `render_agents`: cards/group header replaced by tree rows; `Entry::Group` and
  `folded_groups` removed (folding = `collapsed` of the folder's workspace); `new_worktree` button now on
  `Entry::Folder`; scopes get a `guides` list (depth); worktree rows use var `wt`, `closed`, `repo` (only for a
  per-repo worktree of another repo), `toggle` (has agents).
- `crates/tern-app/src/templates.json`: `agents` item list (folder / wt / tab), `agents.folder` (left chevron + count when
  `count`, new_worktree button), new `agents.wt`, `agents.guide`, `agents.tab` wraps new `agents.tab.body` with guides;
  `agents.group` / `agents.card*` templates removed.
- `crates/tern-app/src/style.rs`: `agents.group`/`agents.card*` elements replaced by `agents.wt`, `agents.guide`;
  `agents.group.count` kept (dim suffix).

Builds; `cargo test -p tern-app --bin tern-app` 332 passed.

### Finished in the follow-up session
1. Worktree name kept, repo suffix shrinks first (`shrink: 1000`).
2. Guides not drawn: an `each` node is a box whose layout defaults to column, so the guides stacked with zero
   height. The `each` of guides is now `"layout": "row"`.
3. Checked in the debug app: guides at 2 levels, agent under a worktree, selected highlight, folder and worktree
   chevrons, + new tab, drag reorder of folders. Not checked: the 2-line latest message (needs a signed-in agent).
   Floating workspace tabs still have no guides.
4. fmt, clippy (workspace, -D warnings), workspace tests pass. Windows clippy (cargo xwin) not run yet: run it before
   any push.

## How to see the debug app (isolated)
Build `cargo build -p tern-app`; write a session file at `$H/Library/Application Support/dev.tern/session` with
`H=/private/tmp/claude-501/s/021859234333/scratchpad/home` (lines: `window 1 <uuid> 0 33 1200 900 windowed` then
`\t<folder>` per workspace), run `HOME=$H TERN_SESSION=1 TERN_CONTROL=$SP/dev.sock target/debug/tern-app` as a
backgrounded command, find its window id (CGWindowList Swift helper by pid) and `screencapture -x -o -l <id>`.
Clicks: `printf 'click X Y\n' | nc -U -w 2 $SP/dev.sock` (points; screenshot px × 1440/2476). Native macOS prompt
sheets can't be clicked this way. A temp root with repos backend/frontend/tools/e2e was at `$SP/e2e/proj`.
Never install or restart the user's real Tern unless asked.
