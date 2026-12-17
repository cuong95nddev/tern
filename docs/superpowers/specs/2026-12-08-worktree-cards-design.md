# Worktree cards in the agents sidebar (2026-12-08)

## Intent
Work like Orca: make a worktree from the UI, open sessions in it, and see each worktree as a
group of its own in the agents sidebar, at the same level as workspaces.

## Design (approved in conversation)
- Sidebar: every worktree below a folder (`tern_fs::root_worktree::below`: open in Tern or only on
  disk) is a card of its own, right after its repository's card.
  Its title is the workspace name plus a worktree tag (`⎇ name`, the existing tag look; with the
  repository's name too when the folder holds several, as the tag does today).
- A card holds the agents that work in that worktree: tabs opened in the worktree, and tabs of the
  main folder bound to it (`works_in`, explicit or guessed). Agents no longer carry their own tag.
- An empty worktree card shows only its header (user: no description line).
- A worktree card has a `+` button: a new tab in that worktree (same as New Tab in its workspace).
- A repository card always has `⎇+` (New Worktree…) when it is a git repository or a folder of
  repositories, not only once it has worktrees.
- New Worktree dialog: unchanged, a name only (plus the repository checklist for a folder of
  repositories). Creating opens the worktree's card; sessions are opened with its `+`.

- The Changes panel's worktree list and its `Worktrees ›` breadcrumb are gone (user, 2026-12-08):
  the agents panel lists them. Changes shows the folder's, or the worktree the active tab works in
  (title `Changes · name`); picking a worktree card that is not open shows its changes there.
- `+` on a card of a worktree not open: opens it as a folder, shows it, opens the default tab.
- Folder headers have no hover background (user: redundant); their buttons show on hover.

## Not changed
CLI `--worktree create/use`, worktree removal.

## Approaches
- A: worktree as a group nested inside its folder's card (tree). Rejected by the user: too deep.
- B (chosen): a card per worktree at the workspace level, titled workspace + worktree tag.
This reverses aafc416 (worktree rows dropped for per-agent tags), as cards, not the old tree.

## Left to the builder
- Order of worktree cards under their repository: by tag (name).
