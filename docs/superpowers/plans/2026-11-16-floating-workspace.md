# Floating Workspace Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One app-wide workspace not tied to a folder (cwd `floating.cwd`, default `~`), toggled with `⌘⌥A` as a panel over the focused window's content.

**Architecture:** A global `Floating` (new `floating.rs`) owns one `Workspace` built in a new floating mode (no watcher, git, LSP, symbols, side panels). `MainWindow` draws it through a new `floating` slot of the `window` template when it is shown in that window, moving it between windows with `Workspace::rehost`. The session file gets a `floating` block before the windows; app-wide iterators and the agents sidebar include it.

**Tech Stack:** Rust, GPUI (`gpui_kit`), Tern template engine (`templates.json`), `serde`/`schemars` settings.

**Spec:** `docs/superpowers/specs/2026-11-16-floating-workspace-design.md`

## Global Constraints

- UI goes through the template engine (`crates/tern-app/src/template/`, `templates.json`): structure and look in a template, behavior via `frame`/`slot`. No new hand-built `div()` UI.
- Code and comments in English, in the codebase's comment style (plain sentences saying what/why).
- Key binding `cmd-alt-a` (translated to `ctrl-alt-a` off macOS by `platform.rs`), context `None`.
- Setting key: `floating.cwd`; empty or missing means home; a folder that doesn't exist falls back to home.
- Never scan, watch, index or start language servers on the floating root.
- Builds, fmt, clippy and tests run in the repo's own `target/` (no `CARGO_TARGET_DIR`); no `cargo clean`. Check `rustc --version` against CI's first.
- Never install or restart the user's installed Tern; verify with the dev app (`scripts/dev-app-macos.sh`, `TERN_CONTROL=target/dev.sock`, `XDG_CONFIG_HOME` in the scratchpad).
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. Saved session written by this build, read by an older build: the `floating` block must be ignored, not merged into the first window. Test in Task 1 (`older_builds_ignore_floating_block`).
2. Closing the window that shows the panel, then toggling in another window: the floating terminals must still render and take keys (rehost after its window is gone). Live check in Task 6.
3. `floating.cwd` set to a missing folder or `~/x`: home, or the expanded path. Test in Task 2 (`floating_root_resolves`).
4. A daemon session from a floating agent tab at startup must not be adopted as an orphan into the first window. Covered by `known` mux ids including floating ones (Task 5, test `known_mux_ids_include_floating`).
5. Toggling while a palette/dialog of the workspace underneath is open: the panel takes focus; hiding it gives focus back to the window's active workspace. Live check in Task 6.

---

### Task 1: Session file keeps the floating workspace

**Files:**
- Modify: `crates/tern-app/src/window_state.rs` (`encode_session` ~432, `decode_session` ~637, `save_session`/`load_session` ~743-775, tests)
- Modify: `crates/tern-app/src/main_window.rs:139-184` (callers of `save_session`/`load_session` only, passing `None`/ignoring floating for now)

**Interfaces:**
- Produces:
  - `pub struct SavedSession { pub windows: Vec<SavedWindow>, pub panels: SavedPanels, pub floating: Option<SavedWorkspace> }` (derive `Debug, Clone, Default, PartialEq`)
  - `pub fn save_session(session: &SavedSession)` (was `(windows, panels)`)
  - `pub fn load_session() -> SavedSession`: windows filtered as today; `floating` kept even if its folder is gone (Task 2/4 resolve the root).
  - private `fn encode_session(s: &SavedSession) -> String`, `fn decode_session(text: &str) -> SavedSession`.

Format: after the panel lines and **before** any `window` line, when `floating` is `Some`: a line `floating`, then the workspace exactly as a window's workspace is written (`\t<folder>` line, `\t\t` lines). Older builds read `\t`/`\t\t` lines only into the last window, and none exists yet there, so they skip it. In `decode_session`, a `floating` line switches the target of following `\t` / `\t\t` lines to the floating workspace until a `window ` line. Factor the `\t\t` line handling into `fn decode_ws_line(ws: &mut SavedWorkspace, m: &mut Merged, rest: &str)` so both targets share it (the floating one ignores `Merged` results).

- [ ] **Step 1: Write the failing tests** in `window_state.rs` tests:

```rust
#[test]
fn floating_round_trips() {
    let floating = SavedWorkspace {
        tabs: vec![SavedTab::Shell { name: Some("zsh".into()), mux: Some(4) }],
        ..SavedWorkspace::fresh(PathBuf::from("/home/u"))
    };
    let s = SavedSession {
        windows: vec![SavedWindow { placement: None, workspaces: vec![SavedWorkspace::fresh(PathBuf::from("/p"))], active: 0 }],
        panels: SavedPanels::default(),
        floating: Some(floating),
    };
    assert_eq!(decode_session(&encode_session(&s)), s);
}

#[test]
fn older_builds_ignore_floating_block() {
    // The floating block comes before any window line.
    let text = encode_session(&SavedSession {
        windows: vec![SavedWindow { placement: None, workspaces: vec![SavedWorkspace::fresh(PathBuf::from("/p"))], active: 0 }],
        floating: Some(SavedWorkspace::fresh(PathBuf::from("/home/u"))),
        ..Default::default()
    });
    let at_floating = text.find("floating\n").unwrap();
    assert!(at_floating < text.find("window ").unwrap());
}

#[test]
fn no_floating_writes_no_block() {
    let text = encode_session(&SavedSession::default());
    assert!(!text.contains("floating"));
    assert_eq!(decode_session(&text).floating, None);
}
```

Update the existing round-trip tests to the new `SavedSession` signatures.

- [ ] **Step 2: Run** `cargo test -p tern-app window_state` — expect compile failure (no `SavedSession`).
- [ ] **Step 3: Implement** `SavedSession`, the new signatures and the `floating` block as described; update `main_window::save_session`/`restore_session` to build/read a `SavedSession` (`floating: None` for now).
- [ ] **Step 4: Run** `cargo test -p tern-app window_state` — expect PASS.
- [ ] **Step 5: Commit** `git commit -m "Session file keeps a floating workspace"`.

---

### Task 2: `floating.cwd` setting

**Files:**
- Modify: `crates/tern-app/src/settings.rs` (`SettingsFile` ~40, apply at ~699, tests)

**Interfaces:**
- Produces:
  - `pub struct FloatingSettings { pub cwd: Option<String> }` (serde default, `deny_unknown_fields`, doc comment: "The folder the floating workspace's new terminals start in (default: your home folder; `~/…` works).") added as `pub floating: FloatingSettings` to `SettingsFile`.
  - `#[derive(Clone, Debug, PartialEq)] pub struct FloatingConfig { pub cwd: PathBuf }` + `impl Global`, set next to `agents_config` at ~699.
  - `pub fn floating_root(setting: Option<&str>, home: &Path) -> PathBuf`: trimmed empty/None → `home`; leading `~` or `~/` expanded with `home`; result not a directory → `home`.

- [ ] **Step 1: Write the failing test** in `settings.rs` tests:

```rust
#[test]
fn floating_root_resolves() {
    let home = std::env::temp_dir();
    let sub = home.join(format!("tern-floating-{}", std::process::id()));
    std::fs::create_dir_all(&sub).unwrap();
    let name = sub.file_name().unwrap().to_str().unwrap().to_owned();
    assert_eq!(floating_root(None, &home), home);
    assert_eq!(floating_root(Some("  "), &home), home);
    assert_eq!(floating_root(Some(&format!("~/{name}")), &home), sub);
    assert_eq!(floating_root(Some(sub.to_str().unwrap()), &home), sub);
    assert_eq!(floating_root(Some("/no/such/dir/tern"), &home), home);
    let _ = std::fs::remove_dir_all(&sub);
}
```

- [ ] **Step 2: Run** `cargo test -p tern-app floating_root` — expect compile failure.
- [ ] **Step 3: Implement** as in Interfaces; `FloatingConfig` is set on every settings apply.
- [ ] **Step 4: Run** `cargo test -p tern-app settings` — expect PASS (the schema test, if any, accepts the new key).
- [ ] **Step 5: Commit** `git commit -m "floating.cwd setting"`.

---

### Task 3: Workspace floating mode

**Files:**
- Modify: `crates/tern-app/src/workspace.rs` (`struct Workspace` ~454, `new` ~739, `Render` ~5966, palette openers, `control_query` ~5467)
- Modify: `crates/tern-app/src/file_tree_view.rs:159` (inert constructor)
- Modify: `crates/tern-app/src/changes_view.rs:163` (inert constructor)

**Interfaces:**
- Consumes: `FloatingConfig` (Task 2) is not read here; the caller passes the root in `saved.folder`.
- Produces:
  - `pub fn new_floating(saved: SavedWorkspace, services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self` — `new` and `new_floating` both call a private `fn build(saved, services, floating: bool, window, cx) -> Self`.
  - `pub fn is_floating(&self) -> bool`
  - `pub fn set_root(&mut self, root: PathBuf, cx: &mut Context<Self>)` — floating only (debug-assert); updates `root` for new tabs and notifies.
  - `FileTreeView::inert(root: PathBuf, cx: &mut Context<Self>) -> Self` — no `FsWatcher`, no `load`.
  - `ChangesView::inert(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self` — no `refresh`.

Floating mode, in `build`: use the inert views; `worktree: None`, `tern_worktrees: vec![]`; the LSP manager gets no servers (empty config) and does not follow `LspConfig`; the explorer's events never fire. Elsewhere: `symbols.warm` is never called for it (guard in `open_file`/viewer creation by passing a flag, or skip warming when floating); `GoToFile`, `SearchInFiles` and `CommandPalette`'s file modes do nothing when floating; `Render` draws only the center (the `center` element from `render_layout`/zoomed pane), no strips, docks or floats, and never publishes panel changes (`panels_changed` is a no-op when floating). `control_query "state"` adds `floating=true` when floating. Dragging a tab out of the floating workspace (tear-off into a window or another workspace) does nothing in this version.

- [ ] **Step 1: Write the failing test** in `workspace.rs` tests (pure helper the render and palette use):

```rust
#[test]
fn floating_has_no_project_features() {
    assert!(!super::project_features(true));
    assert!(super::project_features(false));
}
```

with `fn project_features(floating: bool) -> bool` the single gate every guard above calls.

- [ ] **Step 2: Run** `cargo test -p tern-app floating_has_no_project_features` — expect compile failure.
- [ ] **Step 3: Implement** the constructors, `build`, guards and center-only render as described.
- [ ] **Step 4: Run** `cargo test -p tern-app` and `cargo clippy -p tern-app --all-targets -- -D warnings` — expect PASS, no warnings.
- [ ] **Step 5: Commit** `git commit -m "Workspace floating mode: no project features, center only"`.

---

### Task 4: The floating panel in the window

**Files:**
- Create: `crates/tern-app/src/floating.rs`
- Modify: `crates/tern-app/src/main.rs` (mod, `bind_keys` call, action registration)
- Modify: `crates/tern-app/src/main_window.rs` (`Render` ~1787, `on_release` ~711, `focus_active` ~860, window actions, `control_query`)
- Modify: `crates/tern-app/src/templates.json` (`window` template, new `floating` template)
- Modify: `crates/tern-app/src/menus.rs` (View menu)

**Interfaces:**
- Consumes: `Workspace::new_floating`, `is_floating`, `set_root` (Task 3); `FloatingConfig`, `floating_root` (Task 2); `SavedWorkspace` (Task 1).
- Produces (in `floating.rs`):
  - `actions!(floating, [ToggleFloating])`; `pub fn bind_keys(cx: &mut App)` binding `cmd-alt-a` → `ToggleFloating`, context `None`.
  - `#[derive(Default)] pub struct Floating { pub ws: Option<Entity<Workspace>>, pub shown_in: Option<AnyWindowHandle>, pub host: Option<AnyWindowHandle>, pub saved: Option<SavedWorkspace> }` + `impl Global`. `host` = the window its views were last made in.
  - `#[derive(Debug, PartialEq, Eq)] pub enum Toggle { Show, Hide, Move }` and `pub fn toggle_kind(shown_in: Option<AnyWindowHandle>, here: AnyWindowHandle) -> Toggle` (None → Show, Some(here) → Hide, Some(other) → Move).
  - `pub fn ensure(window: &mut Window, cx: &mut App) -> Entity<Workspace>` — creates from `saved` (or `SavedWorkspace::fresh(floating_root(..))`) with `new_floating` in `window`; sets `host`.
  - `pub fn show(window: &mut Window, cx: &mut App)` — `ensure`; when `host` is not this window, `rehost` and set `host`; `shown_in = Some(this)`; focus its active tab; refresh the window it left.
  - `pub fn hide(cx: &mut App)` — `shown_in = None`; refresh that window (whose `MainWindow` refocuses its active workspace).
  - `pub fn shown_here(handle: AnyWindowHandle, cx: &App) -> Option<Entity<Workspace>>`.
  - `pub fn window_closed(handle: AnyWindowHandle, cx: &mut App)` — clears `shown_in`/`host` when they are `handle`; the workspace stays.
  - It observes `FloatingConfig` and calls `set_root` when it changes.

`MainWindow::render`: scope gets `.var("floating", shown)` and `.slot("floating", ws)` when `shown_here`. The `window` template adds, after the content children, an overlay node (`"when": "floating"`, `position` absolute filling the content area, `overlay: true`) with a backdrop (frame `floating_backdrop`, click → `floating::hide`) and a centered `floating` panel (~80% width/height via tokens `floating.width`/`floating.height`, shadow, radius) holding a `floating.header` row (folder name `{floating_name}`, close button frame `floating_close`) and `{"slot": "floating"}`. All sizes/colors as tokens in `templates.json`. Window actions on `MainWindow` (`OpenFolder`, `NewWindow`, `NextWorkspace`, `PrevWorkspace`, `CloseWorkspace`, sidebar folder clicks) call `floating::hide` first when shown here. `ToggleFloating` handled on `MainWindow` via `toggle_kind`. `on_release` calls `floating::window_closed`. `focus_active` focuses the floating workspace when shown here. `control_query`: `"floating"` toggles; `"state"` prefixes `floating=shown|hidden|none`; other commands go to the floating workspace while it is shown. View menu: "Floating Workspace" → `ToggleFloating`.

- [ ] **Step 1: Write the failing test** in `floating.rs`:

```rust
#[test]
fn toggle_kind_shows_hides_moves() {
    // AnyWindowHandle can't be built in a unit test: test over window ids.
    assert_eq!(toggle_kind_ids(None, 1), Toggle::Show);
    assert_eq!(toggle_kind_ids(Some(1), 1), Toggle::Hide);
    assert_eq!(toggle_kind_ids(Some(2), 1), Toggle::Move);
}
```

(`toggle_kind` delegates to `fn toggle_kind_ids(shown: Option<u64>, here: u64) -> Toggle` over `window_id().as_u64()`.)

- [ ] **Step 2: Run** `cargo test -p tern-app toggle_kind` — expect compile failure.
- [ ] **Step 3: Implement** `floating.rs`, the template nodes and the `MainWindow` wiring as described.
- [ ] **Step 4: Run** `cargo test -p tern-app` and clippy — expect PASS. Template check: launch the dev app; `templates` problems reported by `tern --theme` (dev) must be empty.
- [ ] **Step 5: Commit** `git commit -m "Floating workspace panel, toggled with Cmd-Alt-A"`.

---

### Task 5: App-wide: session, iterators, sidebar

**Files:**
- Modify: `crates/tern-app/src/main_window.rs` (`workspaces` ~47, `all_workspaces` ~76, `reveal` ~85, `save_session` ~139, `restore_session` ~160, `reveal_session` ~300, `open_window` ~392, `render_agents` ~979)
- Modify: `crates/tern-app/src/floating.rs`
- Modify: `crates/tern-app/src/templates.json` (`agents.folder` scope var)

**Interfaces:**
- Consumes: Task 1 `SavedSession.floating`; Task 4 `Floating`, `show`, `ensure`.
- Produces:
  - `floating::entry(cx: &App) -> Option<(AnyWindowHandle, Entity<Workspace>)>` — the workspace with `shown_in` or else `host`.
  - `workspaces()` and `all_workspaces()` append `floating::entry` (last); `shown_workspaces()` unchanged (it is per window's folder). Task/agent lookups, the monitor, caffeine and resources then see it.
  - `reveal(handle, ws)` for the floating workspace calls `floating::show` in `handle` instead of `activate`.
  - `pub fn known_mux_ids(s: &SavedSession) -> HashSet<u64>` used by `restore_session` (windows' and floating's tabs).
  - `save_session` writes `floating: floating ws .saved(cx)` (or the still-unbuilt `saved`).
  - `restore_session` stores `saved.floating` in `Floating.saved`; the first `open_window` builds it with `floating::ensure` in that window (hidden), so restored agents run and show in the sidebar.
  - `reveal_session`'s tab lookup includes the floating workspace: when the session is there, `floating::show` in the active window and `show_tab_at`.

Sidebar: `render_agents` puts, before the folders and only when the floating workspace has `sidebar_tabs`, a folder-style row with `.var("folder", true).var("floating", true).var("name", "Floating")` (no close button: `buttons` false) and its agent rows; new `Entry::Floating` and `Entry::FloatingTab(EntityId)`. Clicking either calls `floating::show` in this window (and `show_tab` for a tab). The `agents.folder` template shows a distinct icon when `floating` is set (template change only).

- [ ] **Step 1: Write the failing test** in `main_window.rs` tests:

```rust
#[test]
fn known_mux_ids_include_floating() {
    use crate::window_state::{SavedSession, SavedWindow, SavedWorkspace};
    let shell = |m| SavedTab::Shell { name: None, mux: Some(m) };
    let s = SavedSession {
        windows: vec![SavedWindow { placement: None, workspaces: vec![SavedWorkspace { tabs: vec![shell(1)], ..SavedWorkspace::fresh("/p".into()) }], active: 0 }],
        floating: Some(SavedWorkspace { tabs: vec![shell(2)], ..SavedWorkspace::fresh("/h".into()) }),
        ..Default::default()
    };
    assert_eq!(super::known_mux_ids(&s), [1, 2].into_iter().collect());
}
```

- [ ] **Step 2: Run** `cargo test -p tern-app known_mux_ids` — expect compile failure.
- [ ] **Step 3: Implement** as described.
- [ ] **Step 4: Run** `cargo test -p tern-app` and clippy — expect PASS.
- [ ] **Step 5: Commit** `git commit -m "Floating workspace in the session, agents sidebar and app-wide lookups"`.

---

### Task 6: Live verification and pre-push checks

**Files:** none (fixes found go in the task that owns the code, as a new commit).

- [ ] **Step 1:** Launch `scripts/dev-app-macos.sh` with `XDG_CONFIG_HOME` in the scratchpad; open a folder via `TERN_CONTROL=target/dev.sock` `ws-open`.
- [ ] **Step 2:** `floating` → `state` shows `floating=shown`; screenshot the window (`screencapture -x -o -l <id>`): panel centered over the folder, header shows the home folder name.
- [ ] **Step 3:** In the panel: type `pwd` + Enter in its shell tab → output is the home folder. New Claude tab (`⌘⇧T`/menu path via control) → it shows in the sidebar's "Floating" row.
- [ ] **Step 4:** `floating` again → `floating=hidden`, folder workspace focused (`state`). Toggle with a second window (`new-window`, `@1 floating`) → panel moves; type in it → terminal answers (Review Focus 2: also close the window showing it, then toggle in the other).
- [ ] **Step 5:** Quit the dev app, relaunch → `state` lists `floating=hidden`; toggle → the same tabs come back with their shells.
- [ ] **Step 6:** Settings: `floating.cwd` = a scratch dir → new shell tab `pwd` prints it; missing dir → home.
- [ ] **Step 7:** Pre-push checks per the repo (CI's fmt, grep checks, clippy, tests; Windows clippy via `cargo xwin`) — all pass.
- [ ] **Step 8:** Commit any fixes; report to the user with screenshots.
