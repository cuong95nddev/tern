# Handoff: agents sidebar cards + merged title bar (2026-12-07)

Discuss with the user in Vietnamese; code and comments in English. All of this is **uncommitted on main**, installed
(`TERN_KEEP_RUNNING=1 ./scripts/install-macos.sh`) for the user to try. Do not commit until the user says so. Never install
unless asked (memory: no-auto-install), but in this session the user asked to install after every change.

## What the user wanted (in order)
1. Agents panel UX iterations from HTML mockups (scratchpad, may be gone): round 3 (R0-R13), workspaces (W/C), link to editor (L), wrap (M).
2. Second line of an agent row (latest sentence / tool) flush with the icon: `agents.recent`/`agents.recent.tool` padding_left 0.
3. Bug: from Home ("~", floating workspace) clicking an agent of the folder that was active did nothing. Fixed in
   `main_window.rs` tab click: activate when `floating::shown_here` too.
4. Workspaces told apart: now **cards** (tint + thin border in the folder's color), title = plain white folder name.
   Tried and dropped by the user: M1 outline from the card around the panes (code removed), colored tag/avatar, per-row state tints.
5. Folder colors: 10-color palette `agents.card.c1..c10`, unique per workspace (`card_colors`, FNV hash then next free),
   picked by clicking the folder name (Popover template `agents.colors`), saved in `<data dir>/folder-colors.json` (`pick_color`).
6. macOS title bar merged (`title_bar.merged` = 1): no title bar row, traffic lights over the agents header (76px inset that
   moves the window), the tab bar's empty space moves the window (instead of dragging the pane), the bar's buttons are in a
   "window menu" popover (button `rows-3` on the top-right pane, Claude-desktop style: panel switches, Keep Awake, Settings,
   update, status notes). Tab bars at the window top get `title_bar.top_gap` (6).
7. Codex theme (repo `crates/tern-app/src/themes/codex.json` and the user's `~/.config/tern/themes/codex.json`): strip margin_x 20,
   legend padding_x 15, folder padding_left 10, so strip/legend/folder/agent rows line up. First card has no top margin.

## Files
- `crates/tern-app/src/main_window.rs`: render_agents (card_vars/close_card, colors, "mark" frame Popover), PALETTE, FolderColors,
  picked_colors/pick_color/card_colors/color_picker, title_merged, merged title bar in render, agents header traffic-light inset,
  tests `cards_take_different_colors_while_there_are_enough`.
- `crates/tern-app/src/workspace.rs`: pane_vars (window_menu, traffic_lights, window_top), window_menu(), tab_list_frame move_window.
- `crates/tern-app/src/panes.rs`: Layout::top_left.
- `crates/tern-app/src/templates.json`: agents list item = "card" frame with card_top/card_first/card_last states; agents.folder mark;
  agents.colors; window_menu; window template `title_bar_shown`; pane_tab_bar states traffic_lights/window_top; pane.buttons window_menu.
- `crates/tern-app/src/style.rs`: agents.card (space, pad, corner, wash 0.05, edge 0.45, home, c1..c10), agents.folder.mark,
  agents.colors(.swatch/.auto), window_menu(.caption/.note/.item/.switch/.separator), title_bar merged/traffic_inset/top_gap,
  agents.tab state backgrounds now empty.

## Left / to check
- User has not yet confirmed the last build (border 0.45, top gap). Look at a screenshot if they send one.
- Home agents have a grey card but no header row (the mockup had "Home"); ask if wanted.
- Window menu while Home is shown lists only the floating workspace's panels.
- Not done since the last edits: full `cargo test -p tern-app`, clippy, Windows clippy (memory: check-before-push) — run before any commit.
- Debug runs: `scripts/dev-app-macos.sh` with scratch XDG dirs + `TERN_CONTROL=target/dev.sock` (`nc -U`); note `dirs::data()` on macOS
  ignores XDG_DATA_HOME, so a color picked in a dev run lands in the real `~/Library/Application Support/dev.tern/folder-colors.json`.
- An element prop named like a style prop (padding, radius, gap) is applied as style automatically: that caused the gap bug; keep
  custom props named otherwise (pad, corner, space).
