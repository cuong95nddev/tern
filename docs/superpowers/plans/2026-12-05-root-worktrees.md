# Root worktrees Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One worktree across the repositories of a non-repository folder (`ROOT/.worktrees/NAME` mirroring ROOT), from the CLI and Tern's UI.

**Architecture:** The disk/git part is a new `tern_fs::root_worktree` module beside `worktree.rs` (discovery, recognition, make with mirror and rollback, add, own files, remove). Tern's side extends `worktrees.rs` (names, setups, removal in words), `agent_cli.rs` (routing by caller folder), and the UI treats a root worktree as a worktree whose "main" is its root: `Workspace::worktree()` answers `(root, branch)` for it, so grouping, placing, closing and task matching follow.

**Tech Stack:** Rust, gpui, git CLI.

**Spec:** `docs/superpowers/specs/2026-12-05-root-worktrees-design.md`

## Global Constraints

- Root: in no git repository, at least one repository below it; never `$HOME` or `/`. More than 8 repositories → `--repos` required.
- Layout `ROOT/.worktrees/NAME/<rel>`; one branch, default `tern/NAME`; `NAME-2`.. when folder or branch taken in any chosen repository.
- Repositories (chosen or not) are never symlinked; plain folders holding a repository are real folders.
- A failure while making leaves nothing behind.
- UI through templates (`templates.json`), never hand-built `div()`.
- Code and comments in English, the codebase's prose style.

## Review Focus

- Root with a repository nested two levels (`services/api`) and an unchosen sibling: sibling unreachable from the mirror. (Task 1 test.)
- Second repository fails (`--base` missing there): nothing left, branches made by the run deleted. (Task 1 test.)
- Agent wrote `notes.md` at the mirror's top level: `rm` refuses without `--force`. (Task 1 test of `own_files`.)
- `tern --worktree create` inside a repository below a root stays per-repository. (Task 2 test of `find_root`.)
- Caller inside `ROOT/.worktrees/NAME` (not in a repository): `add`, `ls`, `rm` find ROOT and the current one. (Task 1 test.)

---

### Task 1: `tern_fs::root_worktree`

**Files:** Create `crates/tern-fs/src/root_worktree.rs`; modify `crates/tern-fs/src/lib.rs`.

**Produces:**
- `pub const MAX_DEFAULT_REPOS: usize = 8`
- `pub fn repos_of(root: &Path) -> Vec<PathBuf>` (relative, sorted; main checkouts only)
- `pub fn is_root(dir: &Path) -> bool`
- `pub struct RootWorktree { pub root: PathBuf, pub path: PathBuf, pub repos: Vec<(PathBuf, Option<String>)> }` + `fn branch(&self) -> Option<&str>` (first repo's)
- `pub fn of(dir: &Path) -> Option<RootWorktree>`
- `pub fn find_root(cwd: &Path) -> Option<(PathBuf, Option<RootWorktree>)>` (None when cwd is in a checkout)
- `pub fn list(root: &Path) -> Vec<RootWorktree>`
- `pub fn create(root: &Path, name: &str, repos: &[PathBuf], branch: &str, base: Option<&str>) -> Result<RootWorktree, String>`
- `pub fn add(rw: &RootWorktree, repos: &[PathBuf]) -> Result<RootWorktree, String>`
- `pub fn own_files(rw: &RootWorktree) -> Vec<PathBuf>`
- `pub fn remove_folder(rw: &RootWorktree) -> Result<(), String>` (after its worktrees are gone)

- [ ] Tests (temp root with `a/`, `b/`, `services/api`, `services/web`, `notes.txt`): `repos_of` → `[a, b, services/api, services/web]`; create with `[a, services/api]` → `a`, `services/api` linked worktrees on `tern/x`, `notes.txt` a symlink, `services` real, `services/web` and `b` absent; `of`/`find_root` from inside; base missing in one repo → error and nothing left (no folder, no branch); `own_files` finds a file written at the top level; `add` of `b` works, of a repo with `tern/x` already refuses; remove each worktree then `remove_folder` leaves nothing and root's `notes.txt` intact.
- [ ] Implement; `cargo test -p tern-fs root_worktree` passes. Commit.

### Task 2: Tern's side and the CLI

**Files:** `crates/tern-app/src/worktrees.rs`, `crates/tern-app/src/agent_cli.rs`.

**Consumes:** Task 1. **Produces:** `worktrees::make_root(root, name, repos: Option<&[String]>, branch, base) -> Result<MadeRoot, String>` (`MadeRoot { rw, copied: Vec<(PathBuf, Vec<PathBuf>)> }`), `worktrees::free_root_name(root, repos, wanted) -> String`, `worktrees::remove_root(rw, force) -> Result<String, String>`, `worktrees::root_changes(rw) -> Vec<String>` (per repo + own files, in words), `Command::WorktreeCreate { .., repos }`, `Command::WorktreeAdd { name: Option<String>, repos: Vec<String> }`.

- [ ] Tests: `--repos` and `add` parse; picking repos by rel path or last segment, unknown one errors, >8 without `--repos` errors listing them.
- [ ] Route create/ls/rm/prune/task `--worktree` through `find_root` when the caller is in no checkout; usage/skill text. Commit.

### Task 3: UI

**Files:** `workspace.rs`, `main_window.rs`, `agent_ui.rs`, `agent_tasks.rs`, `templates.json`.

- [ ] `Workspace::worktree()` answers `(root, branch)` for a root worktree; `root_repos()` its repos; a root's `tern_worktrees` also holds its root worktrees not open.
- [ ] Card line 2: branch · repos (template); "New Worktree…" on a root opens the dialog with repo checkboxes; × asks with per-repo losses; `offer_setup` per repo.
- [ ] `closable`, `home(exact)`, `asker_repo`, `open_worktree` accept root worktrees (owner = root).
- [ ] Debug-app check with a temp root; full `cargo test -p tern-app`, clippy, fmt. Commit.
