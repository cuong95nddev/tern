# Floating workspace

## Intent

Every Tern tab belongs to a folder (`Workspace.root`), and a window with no
folder shows only Welcome. There is no way to open a shell, or start Claude, for
work that has no folder: a quick question, a one-off script, work across many
repos. Today the only way is to open `~` as a folder (`⌘O`), which is a
workaround: it takes a sidebar row and replaces the folder you were looking at.

Orca solves this with its "Floating Workspace" (`refs/orca`,
`src/shared/constants.ts:81`, `src/shared/floating-workspace-worktree.ts`): one
global workspace with no repo, shown as a panel over the current one, toggled by
`Mod+Alt+A`, its cwd a setting that defaults to `~`. Tern gets the same.

## Goals

- One floating workspace for the whole app, not tied to a folder.
- `⌘⌥A` (Windows/Linux: `ctrl-alt-a` through the usual `platform.rs`
  translation) toggles it as a panel over the content of the focused window.
  The folder underneath stays as it was.
- Inside it is a full `Workspace`: shell, agent (Claude, ...) and chat tabs,
  splits, tab groups, `⌘T` / `⌘⇧T` / the File menu's New ... Tab, agent status.
- Its terminals start in a configurable folder, default `~`.
- Its tabs, splits and agent sessions survive a restart like any workspace's.
- Agents running in it show in the agents sidebar, so a working or blocked
  agent there is visible while the panel is hidden.

## Non-goals

- A system-wide hotkey or a separate always-on-top window (Quake/iTerm style).
  Possible later on top of the same workspace.
- More than one floating workspace.
- Side panels (explorer, changes, git log, services, ...) inside the panel:
  for `~` they are noise. Only the center (tabs and panes) is drawn.

## Anti-goals

- A second, simplified tab system for the panel. It must be the real
  `Workspace`, so everything that works in a folder's tabs works there.
- Hiding the panel ends or pauses its terminals. Hidden means not drawn;
  everything keeps running.
- The floating workspace showing up as a folder: in the workspace list, in
  `⌘⌥←/→`, in recent folders, in Welcome.

## Approaches

Where the panel lives (decided):

- **A. Inside the Tern window** (picked): the shortcut works while Tern has
  focus; the panel is drawn over the window's content. Self-contained in
  `MainWindow` and the template engine, same as Orca.
- B. A separate window with a global hotkey: works from any app, but needs
  per-OS global hotkey registration and an always-on-top window. Deferred.

How it is built (decided):

- **1. One floating `Workspace` for the whole app** (picked): held by the app,
  not by a window. Toggling it in a window shows it there, moving it from the
  window that showed it before with `Workspace::rehost` (already used when a
  workspace's tab is torn off into a new window). An agent running in it is
  reachable from every window, and the session saves one set of tabs.
- 2. One per window: no moving, but a second window can't reach the Claude
  you started in the first, and each window saves its own set. Rejected.
- 3. A plain stack of terminal tabs instead of a `Workspace`: loses splits,
  chats, agent status, and duplicates tab handling. Rejected (anti-goal).

## Design

### The workspace

- A global (e.g. `struct Floating(Option<Entity<Workspace>>)` plus which
  window shows it) created lazily: on the first toggle, or at startup when the
  saved session has one.
- Its root is the `floating.cwd` setting, default `~` (home). A folder that no
  longer exists falls back to home. `spawn_config` sets `cwd` from `root`, so
  nothing changes there.
- It is never in a window's `slots`: not counted by `NextWorkspace`/
  `PrevWorkspace`, `CloseWorkspace`, the title, recent folders or Welcome.
- Its layout shows only the center: the side docks and their strips are not
  drawn and their panels are not created if that can be avoided.
- Closing its last tab leaves it empty, not destroyed. The panel then shows
  the pane's empty state (new shell / new Claude / new agent).

### The panel

- Toggled by a new `ToggleFloating` action bound to `cmd-alt-a` (context
  `None`, like `NextWorkspace`) and by a View menu item "Floating Workspace".
- Toggling in window W:
  - hidden: show it in W (`rehost` first if it was last in another window),
    focus its active tab;
  - shown in W: hide it and focus W's active workspace again;
  - shown in another window: move it to W (that window stops drawing it).
- Drawn by the `window` template as an overlay over the `workspace`/`welcome`
  area (a new `floating` slot, shown when a `floating` var is true), so it works
  over Welcome too. Look, size, margin, shadow and dim are in the template and
  theme tokens; the default is a centered panel of about 80% of the content area
  with a dimmed backdrop. Clicking the backdrop hides it.
- A header strip in the panel with the folder it runs in and a close button,
  also from the template.
- While shown, it holds keyboard focus; the workspace underneath does not get
  keys.

### Sidebar

- When the floating workspace has agent tabs (`Workspace::sidebar_tabs`), the
  agents sidebar shows a "Floating" row above the folders, with its agents
  under it like a folder's. Clicking one shows the panel in that window and
  focuses that tab. With no agents, no row.

### Persistence

- The session file gets a separate floating entry (a `SavedWorkspace` without
  its own window), written by `save_session` and read by `restore_session`, so
  agents and shells come back with their daemon sessions (`mux`).
- Whether the panel was shown is not restored: it starts hidden.
- The "drop folders that no longer exist" rule on load does not drop it; it falls
  back to home instead.

### Settings

- `floating.cwd`: the folder its new terminals start in. Empty means home.
  When it changes, new tabs use it; running tabs are left alone.

### Lifecycle (author's calls)

- **Created** when the first window opens (restored or new), in that window,
  hidden, from the saved session's floating entry if there is one. Restored
  agents are live and in the sidebar from the start, before any toggle.
  With no saved entry, it is created on first toggle.
- **The window showing it closes**: the workspace stays alive and hidden,
  still owned by the app; the next toggle in another window `rehost`s it there.
  Its terminals do not end (unlike a closed folder workspace's): ending them
  is closing its tabs. When the last window closes, Tern behaves as today
  (terminals keep running in the background), and the floating entry is saved.
- **Torn-off tab** from the floating workspace: not supported in the first
  version (the drag-out does nothing).

### Where it counts (author's call)

It is out of the *folder* lists only: `slots`, workspace switching, title,
recent folders, Welcome. Everything app-wide treats it like any workspace:
`all_workspaces()`-style iterators, `mux_ids` (so startup adoption doesn't
take its sessions as orphans), the running-jobs check on quit, control/MCP
commands, `tern --task` wake and notifications, the context guard. The builder
adds it to those iterators explicitly, in one helper, rather than spreading
`if floating` checks.

### Keys while the panel is shown (author's call)

- Workspace actions go to the floating workspace: `⌘T`, `⌘⇧T`, `⌘W` (closes
  its tab), splits, tab switching, New Claude/Agent/Chat Tab, find.
- Window actions go to the window: `⌘O`, `⌘N`, `⌘⌥←/→` and clicking a folder in
  the sidebar hide the panel, then act as today.
- `⌘P` / `⌘⇧F` (file palette, project search) are not available in it: they
  have no project.

### Home as a root (author's call)

Its root is usually `~`, which must never be scanned. For the floating
workspace: no trigram search index, no file watcher on the root, no LSP, no
explorer/changes/git models. File and diff tabs still open (a terminal link,
`tern` opening a file) and show the file without project features.

### Sidebar row in every window (author's call)

The "Floating" row shows in every window's agents sidebar. Clicking it or one
of its agents in window B moves the panel to B and shows it.

### `floating.cwd` changes (author's call)

The setting is the workspace's root. Changing it updates the root and the
header; new tabs start there; running tabs stay where they are.

## Constraints

- UI through the template engine (`crates/tern-app/src/template/`,
  `templates.json`): the overlay, header and sidebar row are templates; code
  attaches behavior via `frame`/`slot`. No hand-built `div()` UI.
- Keybindings and menus also on Windows (`platform.rs` translation, `menus.rs`).
- Folder trust: Claude in `~` asks to trust that folder like any other. No
  special case.

## Left to the builder

- Exact names of the global, action, slot, setting key and session-file
  keyword.
- How to turn off side docks for one workspace (a flag on `Workspace`, or an
  empty arrangement).
- How the panel's size and position are expressed in the template.
- Whether daemon sessions adopted at startup with no cwd (today put in a
  workspace for home, `main_window.rs:378`) go to the floating workspace
  instead. That fits well, but it's optional.
- How `tern --task` / control commands run from an agent in the floating
  workspace resolve "your folder" (the floating root): it must work, and how it
  works is up to the builder.
