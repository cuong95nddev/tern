# Root worktrees: one worktree across the repositories of a folder

Date: 2026-12-05. Status: design, approved approach (T3 Code's "task folder").

## Why

The user works in a folder that is not a repository but holds several
(`~/ws/talo6-ws/{talo6-dct-backend,talo6-dct-frontend,ir-automation-playwright}`),
with one agent running in that folder. A ticket usually touches several of
them. Tern's worktrees are per repository (`REPO/.worktrees/NAME`), so an
agent made one worktree per repository by `cd`-ing into each
(`t6ir-15374` in backend and in frontend), each opened as its own folder
in Tern: the agent loses the whole-folder view it had, and the sidebar shows
same-named, unrelated rows at its bottom.

A **root worktree** is the answer: one folder that mirrors the root, with a
git worktree of each chosen repository at the same relative place, all on
one branch. The agent works in it exactly as it works in the root.

## Prior art (reviewed 2026-12-05)

- **T3 Code** (pingdotgg/t3code, `apps/server/src/workspace/TaskFolders.ts`):
  does this. Scans the non-repo root for repositories, makes a "task folder"
  mirroring it, symlinks the root's other entries, one branch name free in
  every repo (`-2`..`-50`), removes all together. No `.env` copying.
- **Orca**: groups the repositories of a folder; worktrees are still made one
  repository at a time, cards labeled by repository. Batch create/remove is
  its open issue #34002.
- **Herdr / herdr-gpui**: one repository only; a non-repo folder is refused.

## Goals

1. `tern --worktree create [NAME] [--repos A,B] [--branch B] [--base REF]`
   run in a root (a folder in no repository, with repositories below it)
   makes a root worktree. Today it fails there ("not in a git repository").
2. `tern --task start AGENT --worktree[=NAME] TASK` from a root does the same.
3. In Tern's UI: the root's group in the agents sidebar has a card per root
   worktree (open or not); "New Worktree…" on the root's group header makes
   one (name + which repositories); the card's × removes it.
4. `tern --worktree ls | rm NAME [--force] | prune` from a root (or from
   inside one of its root worktrees) cover root worktrees.
5. Add a repository to an existing root worktree:
   `tern --worktree add REPO...` run inside it (or `--worktree add NAME REPO...`
   from the root).
6. Each repository's `.worktreeinclude` files are copied into its worktree,
   and its `.tern/worktree.json` setup/archive scripts run there, as for a
   per-repository worktree (same approval).

## Non-goals

- A root that is itself a repository with repositories nested in it: that
  stays per-repository (the cwd's repository wins, as today).
- Git submodules; repositories more than two levels below the root.
- Converting existing per-repository worktrees into root worktrees.
- Scripts of the root itself (a root-level `.tern/worktree.json`).
- A list kept by Tern: as today, git and the disk are the list.

## Anti-goals (a failure even if it works)

- Losing work: removing a root worktree with uncommitted changes in any of
  its repositories, or with files of its own outside them, unless `--force`.
- An agent in a root worktree editing a repository's main checkout through
  it: repositories not chosen are **not** linked into it.
- A half-made root worktree left behind when one repository fails.

## Approaches

1. **Mirror folder (chosen, T3 Code's)**: `ROOT/.worktrees/NAME/` mirrors the
   root; each chosen repository is a git worktree at its relative path; the
   root's other entries are symlinked. One folder, one agent, whole view.
2. **Group of per-repository worktrees (Orca's)**: make `REPO/.worktrees/NAME`
   in each repository and show them as one group. Rejected: the agent still
   has no single folder holding them.
3. **Sidebar-only grouping** (labels, chips): done as part 0 below for
   per-repository worktrees, but it does not give the agent the root view.

## Design

### Part 0: per-repository worktrees under their root (already written)

A worktree whose repository is not open but sits in an open folder shows in
that folder's group, its card naming the repository before the branch
(`main_window::group_for`, template `agents.card`). Uncommitted on main;
it is the first commit of this work.

### Words

- **Root**: a folder that is in no git repository and has at least one
  repository below it (see discovery).
- **Root worktree**: `ROOT/.worktrees/NAME`, a folder (not a checkout) whose
  repositories are linked worktrees of the root's repositories.

### Discovery (which repositories a root has)

Direct children of the root holding a `.git` **directory** (a main checkout:
not a linked worktree, not a submodule's `.git` file), and the children of
plain (non-repository) child folders, one level more. Skipped: dot-folders,
`tern_fs::git::SKIP_DIRS` (holds `.worktrees`), symlinks. Named by their
path relative to the root (`talo6-dct-backend`, `services/api`). Sorted.

Whether a folder **is** a root worktree, from the disk alone: its parent is
named `.worktrees`, its grandparent is a root, and at least one folder
inside it (by the same discovery, with a `.git` **file**) is a linked
worktree (`worktree::linked`) of a repository inside the grandparent. Its
repositories are those.

Not a root, ever: the home folder and the filesystem root (the floating
workspace's `~` gets no root affordances). A root with more than 8
repositories needs `--repos` (the error lists them); in the UI dialog none
is checked then.

### Finding the root from the caller's folder

1. In a git checkout (main or linked): per-repository, as today.
2. Else, inside some `X/.worktrees/NAME` that is a root worktree: root `X`,
   that worktree is "the current one" (for `add`, `rm` without a name).
3. Else the folder itself, if it is a root. Else the error of today.

### Making one

Inputs: root, name (slug; generated as today when none, or from the task),
repositories (default: all the root has; `--repos` takes relative paths or
last path segments, an unknown one is an error), branch (default
`tern/NAME`), base (default each repository's HEAD).

1. Name: `NAME`, else `NAME-2`, `-3`, … : the first with no
   `ROOT/.worktrees/NAME` and no branch `tern/NAME` in **any** chosen
   repository (a given `--branch` is used as is: existing → checked out, as
   `worktree::create` does). `--base REF` must resolve in every chosen
   repository before anything is made.
2. Make `ROOT/.worktrees/NAME/`. For each chosen repository at `P`:
   `worktree::create(repo, NAME_DIR/P, branch, base)`, then
   `worktree::copy_included(repo, NAME_DIR/P)`.
3. Mirror the rest of the root: every entry of the root except `.worktrees`
   becomes a symlink to it, except: repositories (chosen or not) are never
   linked — chosen ones are their worktrees, others are left out (anti-goal);
   and a plain folder that holds any repository is made for real and mirrored
   the same way one level down (so an unchosen `services/api` is never
   reachable through a linked `services/`).
   On Windows (symlinks may need rights): files are copied, folders left out,
   and the result says so.
4. If any step fails: remove the worktrees made so far (`--force`; nothing
   is in them yet), delete the branches this run made, remove the folder;
   report the error. Nothing is left.
5. Open it in Tern (`worktree_open`, as today) under the root's group, and
   offer the setups (below).

### Setup and archive scripts

Per repository, as today: `worktrees::scripts_of(repo)`, approval by digest.
One prompt lists every chosen repository whose file is not approved yet.
Each setup runs as a service in its repository's worktree folder (the service
name `setup` is per folder, so they don't clash; the builder confirms this in
`Services`). Archive scripts run before removal, per repository; one that
fails keeps the whole root worktree.

### Adding a repository

`tern --worktree add REPO...` inside a root worktree (or
`--worktree add NAME REPO...` from the root): step 2 for each new one on the
root worktree's branch (the branch of its first repository). A repository
not chosen was never linked into the mirror, and the plain folders holding it
are real, so its place is free. If the new repository already has that
branch, `add` refuses and names it (it would check out old, unrelated work).
Same rollback per call.

### Removing one

`rm NAME [--force]` / UI ×:
1. Changes: `worktree::changes` in each repository's worktree, plus
   **own files**: anything in the mirror that is neither a symlink, nor a
   repository's worktree, nor a folder on the way to one (an agent wrote a
   file at the top level). Any → refuse without `--force`, listing them per
   repository.
2. Close it in Tern (`worktree_close`, refused while programs run, as today).
3. Archive scripts; then `worktree::remove` each; delete each branch that is
   merged (`delete_merged_branch`), keep others (said, per repository).
4. Remove the folder (symlinks are removed as links, never followed).

### Pruning

A root worktree is pruned when at least one of its repositories' branches was
worked on, every branch that was worked on is merged (an untouched one has
nothing to lose), nothing is uncommitted, it has no own files, and nothing
runs in it.

### Listing

`ls` from a root: one line per root worktree — folder, branch, its
repositories each with its count of uncommitted changes — then, if any, the
per-repository worktrees of its repositories as today.

### Agents sidebar

- `Workspace` learns that its folder is a root worktree (root + repositories)
  the way it learns `worktree()` today (read once at open, refreshed on
  `worktrees_changed`), and a root lists its root worktrees not open
  (as `tern_worktrees`).
- The root's group: header (count includes root worktrees), its own card
  (as part 0: no `main` badge, it is no repository), then one card per root
  worktree and per per-repository worktree, by name. A root worktree card:
  its name; second line its branch and its repositories by short name
  (`dct-backend · dct-frontend`), in the template.
- "New Worktree…" on the root's header (shown now that a root can make one):
  the dialog asks the name and, in a list of checkboxes (all checked), the
  repositories. Template-built (`dialog.worktree` gains the list).
- The card's ×: "Remove worktree NAME?" with what removal loses (per
  repository), as `ask_remove_worktree` does.

### Elsewhere

- Changes panel: a root worktree's repositories are found by
  `git::find_repos` already (a `.git` file counts); the root's own panel
  skips `.worktrees` already.
- `agent_tasks` (the task's workspace, "exact" match): a root worktree is a
  worktree of the asker's root.
- `tern --skill` text (agent_cli usage): say that from a folder of
  repositories `--worktree create` makes one worktree across them, and that
  agents should not `cd` into each repository to make one each.

## Decisions taken without the user (check these)

- Default repositories: all the root has, up to 8; above 8, `--repos` is
  required (T3 picks none above 8). Home and `/` are never roots.
- Plain folders that hold repositories are real folders in the mirror, never
  links (an unchosen repository stays unreachable).
- Prune ignores repositories whose branch nobody touched.
- `add` refuses a repository that already has the root worktree's branch.
- Root entries are **symlinked** (always in sync with the root; an edit to
  `CLAUDE.md` in the worktree edits the root's).
- Repositories not chosen are left out, not linked.
- One branch name for all; `-2`, `-3` when taken anywhere.

## Left to the builder

Module layout (a `tern_fs` module for the disk/git part beside
`worktree.rs`, the Tern side in `worktrees.rs`), names, the exact CLI
error texts, test fixtures (temp roots with two or three repositories, as
`worktree.rs` tests do).
