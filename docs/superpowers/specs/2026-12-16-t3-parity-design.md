# Tern as T3 Code (design, 2026-12-16)

The user asked (2026-12-16): Tern looks and works like T3 Code (refs/t3code), keeping
every Tern feature (terminals, explorer, changes, worktrees, services, panels, usage…).
Built-in look only: the old built-in theme (Codex) is gone and the user's own themes were
moved to ~/.config/tern/backup-2026-12-16/themes. Agent cards keep Tern's latest-reply
lines. "Not just the look": new chat, projects, search, settle… work as in T3.
All UI through the template engine (CLAUDE.md).

## Phases (each built and checked in the debug app)
1. DONE: one built-in theme pair "Dark"/"Light" (src/themes/default.json) in the Codex app's
   colors (user: "màu giống codex", names just Dark/Light); T3's own colors not used.
2. IN PROGRESS (2026-12-16): done — threads view is the default (window_state, "folders"
   only when picked); thread card as T3 (agents.thread: monogram chip workspace::monogram +
   project_color, project name muted, time; title medium; reply lines kept; meta row laptop +
   workspace::machine_name + branch, agent icon .6 right); header row "Tern" + panel-left-close;
   search row template `agents.search` (Search pill → CommandPalette for now, Projects = old
   workspace picker "pick", New thread = ask_new_session). Icons added to file_icons.rs.
   Then (2026-12-16, later): sections Pinned/Active/Settled (template `agents.section`,
   Entry::Section, MainWindow.closed_sections; headed only when more than one section or a
   Settled one; settled cards dimmed, `agents.thread.settled_opacity`); settle = per-tab
   flag kept in the session like pinned (Workspace.settled, saved "settled" line, ✓ on hover,
   undo-2 to bring back; a settled tab at work again shows under Active); footer
   `agents.footer` (Settings, Usage, Services, Changes, update pill; slot "footer" added to
   template SLOTS); Toggle Right Panel action ⌘⌥B (hides/restores the dock named "right";
   PanelRight button in pane.buttons' corner, selected while it shows).
   Left in phase 2: breadcrumb "project / title ⌄" in the tab bar, back/forward ⌘[ ⌘],
   52px title bar.
   Also already done before this design: hover-only header buttons, tab × on hover.
   Shell: sidebar (top row, Search row, cards, sections, footer icons), thread header
   (breadcrumb + 3 toggles), title bar 52px.
3. Chat timeline + composer as T3.
4. New thread flow: draft hero, project picker, workspace (checkout / new worktree),
   created on first send, ⌘N / ⌘⇧N.
5. Thread details card (⌘⇧B): environment, Open in editor, scripts (= Tern services),
   repositories/worktrees with git actions.
6. Settings as a modal with grouped left nav, cards of rows.
7. Settle / pin / snooze, inline thread search, project filter, ⌘K palette items.
Tern extras stay: tab strip/panes inside the main area, side panels (explorer, changes,
services…) as right-panel tabs, status bar data → Usage / footer.

## T3 tokens (dark / light) — see refs/t3code/apps/web/src/index.css
background #000 / #fcfcfc; foreground #f5f5f5 / #18181b; card,popover #111 / #fff;
muted-fg #a1a1a1 / #71717b; border white 8% (#141414) / #e4e4e7; input white 11% / #d4d4d8;
primary #346bf1 / #1b4ed8; user bubble #1e1e1e / #ebebed; radius 8 (sm4 md6 lg8 xl12 2xl16).
Sidebar: bg #000 / #fafafa, row hover fg8% (#131313) / #fcfcfc, active fg11% (#1a1b1b) / #fff,
selected fg7% (#111) / #fff, border #141414 / #e4e4e7, icon = muted 85%.
Fonts: system sans; UI 16px root, prompt 14px, code 13px; lucide stroke 1.75.
Layout: topbar 52px, sidebar 256 (min 208), chat max 46rem (736), details card 280.
Menus/popovers: "dropdown-glass" (popover ~80% + blur), radius 8, p-1, items min-h 28.

## Shell spec (refs: components/sidebar/*, AppSidebarLayout, chat/ChatHeader)
- Sidebar top row 52px: collapse toggle (panel-left-close), wordmark "T3"+"Code"(muted)
  → Tern: "Tern", back/forward arrows (⌘[ ⌘]).
- Search row (p-2): pill h32 r6 px8 gap8 search icon "Search", muted; right: Folder
  (project filter + Add project) and SquarePen (New thread ⌘N; Shift+click current project),
  28px buttons r8, 16px icons.
- Card: r6, px10 py8; top h20: project monogram 16px (r25%, bold mono, bg color14%,
  18 tailwind colors by name hash, initials rule in packages/shared/src/projectMonogram.ts),
  project name text-xs muted, spacer, age "6d" xs tabular; title mt4 h20 text-sm medium;
  meta mt2 text-xs muted: laptop icon + machine name … provider icon right (opacity .6).
  Tern: reply lines kept under the title. Hover: time → actions (pin, settle ✓, snooze).
  States: hover #131313, active #1a1b1b, selected #111.
- Sections: Drafts, Pinned, Active, (Working), Snoozed, Settled (collapsible header h32 px8
  text-xs medium muted, count, chevron-down 12 rotated when closed; settled rows dimmed).
- Footer px8 pt4 pb8: 32px icon buttons r8: Settings, Pull requests, Issues, Usage; update
  pill right (round 32).
- Thread header 52px, no border: breadcrumb "[favicon] project / title ⌄" text-sm medium
  (project muted, click = new thread there; title opens thread menu, dblclick rename);
  right toggles 28px r8: SquareMenu (details ⌘⇧B), PanelBottom (terminal drawer ⌘J),
  PanelRight (right panel ⌘⌥B), Maximize when right panel open.
## Chat/composer
User bubble r16 bg message p12 max 80%; "Worked for 7.7s ›" text-sm muted with border-b;
assistant text-sm leading 1.625 fg90%; composer r16 bg #111@80% border white5%, px16 pt14 pb8,
placeholder "Ask anything. @ files, $ skills, / commands", footer: paperclip attach, controls
h28 px8 r8 text-sm medium fg80% (model label "Opus 4.8 High"), mic, send 32 round primary.
## Settings
Modal over app (max 80rem×60rem, r16, border, shadow); left nav 240 bg sidebar with Search
pill; groups: (Preferences) General, Appearance, Chat, Diffs, Keybindings…; Agents: Providers,
Threads…; Code: Projects, Source control, Worktrees; Connections: Environments…; (More)
Maintenance, About, Archive. Page header h48 border-b, body max 4xl px24 pt24 gap32; section
title text-base semibold + desc xs muted; card r12 border/60 bg card/40, rows px16 py12
grid [1fr auto] gap32, title text-sm medium, desc text-xs muted; switch 30×18 primary.
## Behaviors (refs: hooks/useHandleNewThread.ts, chat/useComposerSend.ts, Sidebar.logic.ts)
New thread: one draft per project (reused), listed at top while it has text; hero "What
should we build in <project>?" with project combobox (+ Add project), "or start without a
project"; workspace selector Current checkout / New worktree / Previous worktree; branch
picker; thread made on first send (worktree prepared then, setup script run). Project
chosen: filter's single project, else current/last-used, else palette "New thread in…".
Settled: manual (✓ on hover, ⌘⇧S, drag) or auto after N days idle (default 7) / PR merged.
Search row filters threads by title/project then message content. Archive/delete via menu.
