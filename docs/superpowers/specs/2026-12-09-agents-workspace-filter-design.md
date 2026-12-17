# Agents panel: pick the workspaces it shows

Date: 2026-12-09. Status: approved (mockup `agents-workspace-filter-b.html`, option B).

## Why
The agents sidebar lists every workspace open in the window (7+ folders, worktree cards).
The user wants to keep only the ones they care about now in the list, without closing the
others: hidden workspaces keep running.

## Approaches
- A: hide per folder on hover + "Hidden (n)" group. B: a filter button on the panel header
  with a checklist popover. C: pinned + auto (active ones). D: chips row. E: manage mode
  with switches and drag. F: initials rail.
- Picked: **B** (user, 2026-12-09). One control in the header, the list stays as it is.

## Design
- Header button `filter` (icon `funnel`), before the close button. Muted when nothing is
  hidden; selected and labelled `shown/total` (e.g. `3/7`) when some are; a red dot when an
  agent of a hidden workspace waits for the user (Blocked).
- Click: a popover (template `agents.pick`, like `window_menu`) that stays open while
  ticking: a search field (slot), one row per item with a check box, name, status dot;
  worktree cards indented under their folder; then "Only folders with activity" and
  "Show all"; a footer `n / total shown`.
- Items: each main folder of the sidebar (slots that are not grouped under another) and each
  worktree card. Ticking a folder hides/shows it with its worktree cards; a worktree row
  toggles only its card.
- Always shown, whatever was picked: the workspace active in the window (its box is locked,
  note "open"), and a hidden item with a Blocked agent (shown with a "hidden" tag until the
  agent stops waiting).
- The status strip/legend still counts every workspace (hidden ones too).
- The `~` floating row is not affected.
- State: `MainWindow.hidden: HashSet<PathBuf>` (folder or worktree paths), per window.
  Saved in the session as top-level `hide\t<path>` lines after their `window` line (older
  builds ignore them). A newly opened folder is shown (not in the set).

## Left to the builder
- Exact styles (elements `agents.pick*` in style.rs, defaults from `window_menu`).
- "Only folders with activity" = items with any agent not idle (Working, Blocked, unseen Done).
