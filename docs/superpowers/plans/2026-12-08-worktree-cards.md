# Worktree Cards Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each worktree is a card of its own in the agents sidebar, titled `workspace ⎇ worktree`, holding its agents.
**Architecture:** `MainWindow::render_agents` builds one card per main folder (its unbound tabs) then one card per worktree
(member slots opened on it + main-folder tabs whose `works_in` is it). Template `agents.folder` gains the worktree tag;
the per-agent tag goes.
**Tech Stack:** Rust, gpui, Tern template engine (templates.json).
**Spec:** docs/superpowers/specs/2026-12-08-worktree-cards-design.md

## Global Constraints
- UI through templates (CLAUDE.md); code attaches behavior by frame/slot.
- Checks in the repo's own target/: cargo fmt, clippy -D warnings, tests.

## Review Focus
- A main-folder tab bound to a worktree that is ALSO open as a slot: one card, both tabs in it.
- A tab bound to a worktree not open in Tern: its card still shows; `+` opens the worktree.
- Filter (needs/working/...) hides worktree cards with no matching agent, like folders.
- Worktree slot whose repository is not open: still a card, titled `repo ⎇ name`.
- Collapsing a folder no longer hides its worktrees' cards; a worktree card folds on its own.

---

### Task 1: Workspace exposes tab bindings
**Files:** Modify `crates/tern-app/src/workspace.rs`
- [ ] `pub fn tab_worktree(&self, id: EntityId) -> Option<&Path>`: the Term tab's `works_in`.
- [ ] `worktree_tag` becomes `pub(crate)`; `sidebar_tabs` stops setting `wt_name`.
- [ ] Unit test: `worktree_tag` names (`demo`; `demo · api` for a repo below the folder).

### Task 2: Sidebar cards
**Files:** Modify `crates/tern-app/src/main_window.rs` (render_agents, new field `collapsed_wt: HashSet<PathBuf>`)
- [ ] `Entry::Worktree { main: usize, slot: Option<usize>, path: usize }` (path = index into a local `Vec<PathBuf>`), `Entry::Note`.
- [ ] Group: main's tabs split by `tab_worktree`; members keyed by root; merged by path; sorted by tag.
- [ ] Worktree card vars: folder, wt_card, name (main's name), wt_name (tag), open, active, buttons, status vars; empty card → a `note` item.
- [ ] Frames: folder click activates slot (else main); toggle folds `collapsed_wt`; new_tab → slot's new-tab menu, else `open_worktree(path)`; close → `ask_remove_worktree(path)`; menu → slot's tab_menu.
- [ ] Repo card `new_worktree` whenever git repo / folder of repos and not a worktree.
- [ ] Orphan worktree slot: name = repository, wt_name = worktree.

### Task 3: Templates
**Files:** `crates/tern-app/src/templates.json`, `crates/tern-app/src/style.rs`
- [ ] `agents.folder`: caption then tag (element `agents.folder.worktree`, git-branch icon + `{wt_name}`, max_width); close tooltip "Remove Worktree…" when wt_card.
- [ ] `agents.tab.body`: drop the wt_name tag; element `agents.tab.worktree` renamed `agents.folder.worktree`.
- [ ] Item `note` → `agents.note` text "No sessions · + to open".

### Task 4: Verify
- [ ] fmt, clippy -D warnings, tests; debug app screenshots: repo + worktree card, bound tab moves into card, empty card note.
