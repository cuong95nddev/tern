# Agents panel: Threads / Folders switch

Mockup: /tmp/tern-mockups/agents-group-folders.html (picked with the user, 2026-12-17).

## Why

The by-folder view of the agents panel was still in the code but only reachable from
Settings > Agents "Threads in the sidebar". The user wants it back as a mode of the panel itself,
grouping agents by folder and worktree, in the same look as the threads view.

## Design (as decided)

- The Projects menu (`agents.pick`) starts with a **Group: Threads / Folders** switch
  (`pick_threads` / `pick_folders`, saved by `window_state::set_agents_threads`). The Settings row is gone.
- Folders: the old by-folder view, flat: one group per folder and one per worktree (no nesting).
  Group head = open-folder icon + folder name, then a branch icon + worktree name (muted) for a
  worktree. No status dot, no count, no colored initial. Hover: the existing buttons and fold chevron.
- Each agent under a group is a thread card (`agents.thread` with `in_folder`): no folder line,
  only Close on hover, not indented.
- Thread cards, both modes: the agent's icon (in its color) before the title; no "Working / Done /
  Approval" words, the state icon says it.
- Threads mode: the card's last line is an open-folder icon + the folder name in the project's
  color, then branch icon + worktree/branch (muted).

## Approaches considered

1. Restyle the old by-folder view (picked): keeps its worktree cards, context menus, worktree
   removal and workspace drag.
2. Group the threads view's cards by (folder, worktree): one card machinery, but loses those
   features or needs them rebuilt.
