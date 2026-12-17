# Agents workspace filter Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A funnel button on the agents panel header opens a checklist popover that picks which workspaces (folders, worktree cards) the sidebar shows.

**Architecture:** `MainWindow.hidden: HashSet<PathBuf>` filters `render_agents`; the popover is template `agents.pick` drawn like `window_menu` (Popover + template::render), with an `InputState` search slot. Saved per window in the session file.

**Tech Stack:** Rust, gpui / gpui-kit, Tern template engine (templates.json + style.rs elements).

**Spec:** docs/superpowers/specs/2026-12-09-agents-workspace-filter-design.md

## Global Constraints
- UI through the template engine only (CLAUDE.md); new elements declared in style.rs ELEMENTS.
- Session file stays readable by older builds: new data only in top-level `hide\t<path>` lines after a `window` line.
- Build/test in the repo's own target/.

## Review Focus
- Active workspace hidden: still drawn, box locked (test via pure helper `shows`).
- Hidden item with a Blocked agent: drawn with the "hidden" tag (pure helper `shows`).
- Hiding a folder also hides its worktree cards; a worktree path inside the set hides only its card.
- A folder closed then reopened keeps its hidden state only by path (expected: yes, same path).
- Session round-trip with paths containing spaces and tabs (field() sanitizes).

---

### Task 1: Session lines
**Files:** Modify `crates/tern-app/src/window_state.rs` (SavedWindow, encode_session, decode_session, tests)
**Produces:** `SavedWindow.hidden: Vec<PathBuf>`
- [ ] Test `session_keeps_hidden_workspaces`: encode a window with hidden ["/a b", "/c"], decode → equal; an old build's text without hide lines decodes to empty hidden.
- [ ] Add field, write `hide\t<path>` lines after the window line (before its workspaces), read them into `out.last_mut()`.
- [ ] cargo test -p tern-app window_state → pass.

### Task 2: Filter in the sidebar
**Files:** Modify `crates/tern-app/src/main_window.rs`
**Produces:** `MainWindow.hidden`, `Content::Workspaces(Vec<SavedWorkspace>, usize, Vec<PathBuf>)`, `fn shows(hidden: bool, active: bool, blocked: bool) -> (bool /*draw*/, bool /*tag*/)`
- [ ] Test `shows_keeps_active_and_blocked`: (false,_,_)→(true,false); (true,false,false)→(false,_); (true,true,false)→(true,true); (true,false,true)→(true,true).
- [ ] Folder group skipped when hidden (cards too, unless their own path is shown? no: folder hidden hides its cards); worktree card skipped when its path hidden; var `hidden_tag` on heads drawn by exception. save_session writes `m.hidden`; restore passes it.
- [ ] Template: `agents.folder` gets `{ "when": "hidden_tag", "element": "agents.folder.hidden", "text": "hidden" }`; style element `agents.folder.hidden`.

### Task 3: Header button + popover
**Files:** Modify main_window.rs, templates.json (`agents.header.buttons`, new `agents.pick`), style.rs (`agents.pick`, `agents.pick.row`, `agents.pick.check`, `agents.pick.footer`)
- [ ] Button `pick` (icon funnel, label `{pick_count}` when filtering, selected when filtering, red dot var `pick_alert`), Popover anchored TopRight, content = `MainWindow::pick_menu`.
- [ ] Rows from the same walk as render_agents (main folders, then their worktree cards indented), filtered by the search text; click toggles (folder: path; worktree: path); "Only folders with activity", "Show all"; footer "n / total shown".
- [ ] Build, fmt, clippy -D warnings, tests; check in the debug app via screenshot.
