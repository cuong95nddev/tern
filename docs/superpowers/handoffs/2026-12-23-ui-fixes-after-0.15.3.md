# UI fixes after v0.15.3

Reply to the user in Vietnamese; code and comments in English.

## Where it stands

v0.15.3 (`c4a4c6f`) is released: CI and Release passed on macOS, Windows and
Linux. The user then sent UI faults one by one, with screenshots. All those
below are fixed, **installed** 2026-12-23 14:08 at the user's request and
committed for v0.15.4 (CI does the checks; none were run locally again).

The last full state (2026-12-23): fmt and the hidden-PowerShell grep clean,
workspace clippy clean for macOS and Windows (xwin), `cargo test --workspace`
1343 passed. The Linux checks in Docker were not run on this batch.

## Done

| What | Where |
|---|---|
| Update button opens the release page itself and sits on the footer's icon row. The dialog (Check for Updates…) is deferred: `window.update` inside that window's own click fails with "window not found" | `update.rs`, `template/shared.rs`, `agents.footer` |
| Resources: a chat counts under its workspace (`ChatInfo.pid`, mux MINOR 23); workspaces that run nothing are hidden; chats without a tab are in Background Sessions (`Owner::Chat`) | `resources.rs`, `resources_view.rs`, tern-mux `proto.rs`, `server.rs` |
| Details card: CPU/Memory/Disk are one click target (frame `load`) | `details_card.rs`, `details` |
| Context card redesigned in the Resources card's frame, left of the details card; one of the two open at a time | `usage_view.rs`, `style.rs`, `chat.context.card` |
| "Running · …" over the message box: a command of many lines on one line | tern-chat `timeline.rs` |
| A file of a chat's "N changed files" card opens the Changes panel with the file picked, and its diff in a preview tab. A file with nothing uncommitted opens itself | `Workspace::open_change`, `ChangesView::select`, `ChatEvent::OpenChange` |
| A cited passage in a sent message is cut by lines (`line_clamp` 2), not by a 40px height | `style.rs`, `chat.cite.quote` |
| Message rail: no tooltip; hovering a tick marks its row in the list and scrolls to it; at the end the last tick is current; a message with no words reads "Image", "N images", or its citation | `chat_view.rs`: `rail_label`, `rail_at`, `rail_panel_scope` |
| A rail tick clicked near the end, where the chat can't scroll far enough, stays lit until the transcript is scrolled (as Orca's `clickedRef`). Cleared in `render`: observers of the scroller don't hear of every scroll. Seen live | `chat_view.rs`: `RailWent`, `rail_go` |

Templates named are in `crates/tern-app/src/templates.json`; other files are
under `crates/tern-app/src` unless said.

## Not done

- Not seen live: a click on Update (the dev app has no newer release to
  offer), and the Context card while a handoff is written or ready.

## What the user decided

- Look at how Orca (then T3) does it, in `../refs`, and do it that way. The
  changed-files click is the user's own wish: Orca opens the file.
- Scripts keep opening a terminal tab, as Orca's do.
- For the v0.15.3 release they said no local tests or builds: commit and
  release, CI checks. That was said about that release.
- `install-macos.sh` restarts Tern; it was run when the user asked for it.

## Seeing the dev app

`scripts/dev-app-macos.sh` with `XDG_CONFIG_HOME`, `XDG_DATA_HOME`,
`XDG_STATE_HOME`, `XDG_CACHE_HOME` and `TERN_CONTROL` in a scratch folder;
drive it through the socket (`control.rs` lists the commands) and capture its
window with `screencapture -x -o -l ID`.

- A covered window stops drawing: `open "target/debug/Tern Dev.app"` first,
  or the picture is an old one.
- Its `--server` ignores a plain kill and keeps the test chats running; end it
  with `kill -9` once its environment shows the scratch folder.
- To see a given transcript, write a `.jsonl` in
  `~/.claude/projects/-Users-cuongpham-ws-tern-ws-tern/`, `chat-open ID`, then
  delete it.
