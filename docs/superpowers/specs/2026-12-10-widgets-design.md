# Widgets: always-on panel drag, widget manager, Workspace Status widget

Date: 2026-12-10. Status: approved in conversation, pending doc review.

## Why

The user wants a small at-a-glance widget for the current workspace (changes and running
services, like t3 code's workspace popover but as a one-line strip like Usage/System), and a
way to put such widgets anywhere in the layout without entering layout edit mode. Today panels
only drag in View ▸ Edit Layout (`dock::editing`, `Draw::no_drag` in `template/draw.rs`), and
there is no place that lists widgets: Usage and System are just panels placed by the default
layout and toggled from the tool strip/View menu.

## Three parts, built in this order

### 1. Panels drag any time; edit mode only changes the structure

- Dragging a panel or widget (tab, header handle) works always, unless `layout.locked`.
- Always allowed drops: inside an existing panel group (stack onto a part, its edges inside the
  group, before/after in a dock), moving to another existing group, reordering.
- Edit mode only: adding groups (the seams' "+" buttons, `Change::AddGroup`), dropping on a panel
  group's outer sides (`Drop::Edge` on a group, which makes a new group), closing groups.
- Resizing keeps its current rule (whatever `locked` allows today).
- This reverses the 2026-10 decision "panels only drag in edit mode" (memory panel-groups-work):
  the user now wants drag always, structure changes still gated.

### 2. Widgets and the widget manager

- **Widget** = a small part (one line high) flagged as a widget in its part definition
  (templates.json). Initial widgets: `usage`, `system`, `workspace_status` (new). Panels stay
  panels (explorer, changes, services, …).
- A widget can be placed in **any** container (panel group) — every grouped dock accepts the
  widget kind in addition to panels.
- One instance per widget: it is either shown in the layout or put away (its existing
  `show_*` flag false).
- **Put away**: on hover a widget shows a small ✕; clicking it hides the widget (back in the manager).
- **Manager**: a "Widgets" button in the title bar (template `title_bar`, frame `buttons`) opens a
  popover (the View menu gets a Workspace Status toggle like System/Usage) (template `widgets.manager`, gpui-component
  `Popover` like `agents.pick`):
  - one row per widget: drag handle, icon, name, "shown" check when it is in the layout;
  - drag a row out and drop it on any container (same drop zones as a panel drag); the popover
    hides when the drag starts;
  - click a hidden row → shows it where it last was (the arrangement keeps its place), or in the
    footer row (the group holding usage/system in the default layout) if it never had one;
  - click a shown row → puts it away.
- Not shown for the floating workspace (`~`).
- With the title bar merged (macOS default, `title_bar.merged`), there is no title bar: the same
  widget rows (template `widgets.list`) appear as a "Widgets" section in the window menu (template
  `window_menu`, the ☰ button of the top-right pane, which already lists Panels with switches);
  widgets leave its "Panels" list. Unmerged, the title bar's Widgets button opens a popover
  holding `widgets.list`.

### 3. Workspace Status widget (`workspace_status`)

One line, like G in the mockups:

```
± 5  +412 −188   ● 2  :5173 :8080
```

- `± N`: changed files (all repos of the workspace, from `ChangesView`), muted `± 0` when clean;
  the whole Changes half hidden when the folder holds no git repo.
- `+A −D`: total lines added/removed (`git diff --numstat HEAD` per repo, run with each
  ChangesView refresh; untracked files count in N but not in the line totals).
- `● N`: running services (from `ServicesView` rows); green dot when N>0, grey otherwise.
- Ports of running services; truncated when the line is full.
- Click the Changes half → show/focus the Changes panel; click the Services half → Services
  panel; click a port → open `http://localhost:PORT`.
- Default: in the footer row of the default layout beside Usage and System.
- Template `workspace_status` in templates.json (styled like `system`), behavior via frames.

## Approaches considered (data for part 3)

1. **Reuse ChangesView/ServicesView data, add numstat to ChangesView refresh** — chosen: always
   fresh, no extra watcher, numbers match the Changes panel; cost: one extra git process per refresh.
2. Compute on demand when shown — rejected: a live widget would need its own polling/watch.

Manager placement: title bar popover (chosen) vs a Settings page (rejected: can't drag straight
into the layout).

## Non-goals

- Several instances of one widget; user-defined widgets; free-floating widgets outside containers.
- Converting existing panels into widgets beyond usage/system.

## Constraints

- All new UI through the template engine (templates.json + style.rs elements, behavior via
  frame/slot). New slot names must be listed in template/mod.rs SLOTS.
- Checks in the repo's own target/; Windows clippy (cargo xwin) before any push.
- Don't install/restart Tern unless asked.

## Decisions after review (calls made by Claude, user can override)

- Data: `Workspace` always holds a `ChangesView` and `ServicesView` (workspace.rs:534/548, inert
  for non-projects), even when their panels are hidden, so the widget reads them directly.
- A widget never stacks as a tab: dropped on a part it only takes an edge (its own row/column
  inside that group). Panels dropped on a widget likewise only split beside it.
- Moving the last part out of a group outside edit mode leaves the empty group (as today: an
  emptied group stays until the user closes it in edit mode).
- A widget whose last group was closed comes back in the footer row; if that is gone too, at the
  end of the main dock.
- `layout.locked`: no drags from the manager or the layout; click-to-show/hide and ✕ still work.
- Existing saved layouts are not changed: `workspace_status` starts put away there and is added
  from the manager; only the default layout places it in the footer.
- numstat covers the repos ChangesView already lists (same set as the Changes panel); binary files
  add 0 lines; renames count as their numstat line.
- If dragging out of the popover proves unreliable in gpui (popover hiding mid-drag), the popover
  is hidden at drag start but kept mounted until the drop; click-to-show stays as the fallback.

## Left to the builder

- Exact mechanism of the widget flag/kind in part definitions and in `accepts`.
- How the manager's drag hands a `DraggedPart` to the existing drop machinery.
- Persisting a widget's last place when put away (reuse what hiding a panel already keeps).
