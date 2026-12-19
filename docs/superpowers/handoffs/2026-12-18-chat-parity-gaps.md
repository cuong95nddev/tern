# Handoff: native chat gaps vs T3 Code and Orca (2026-12-18)

The user asked to compare Tern's native chat with T3 Code
(`../refs/t3code/apps/web/src`) and Orca
(`../refs/orca/src/renderer/src/components/native-chat`) and then do
everything missing. This file is the list and where each item stands. Tick an
item when it is built, tested and noted below. Other sessions edit the same
tree (Session History: `history_view.rs`, `tern-chat/src/history.rs`):
don't touch their files; run `cargo fmt` only on your own files.

Rules that hold here (CLAUDE.md, memory): UI through templates
(`templates.json`, `chat.*`), frames in code; no workarounds, copy the refs'
behavior; replies to the user in Vietnamese, code and comments in English;
never install or restart Tern unless asked; check fmt/clippy/tests in the
repo's own `target/`.

## Start here (fresh conversation)

Task: bring Tern's native chat to parity with T3 Code and Orca; the user
said "làm hết" (do all). FOURTH SESSION (2026-12-18) did 10 (verified),
33, 24, 19, 23, 35 (notes below). Fifth session (2026-12-19) did 20 + 36
(user chose: agents read a chat with a `tern` command). 12 done the same day
(rail panel + New marker). 2's account switch + hand off done too
(2026-12-19, see its note). 17, 18, 22 done 2026-12-19 + rail bug fix (12 fix note). 27 done 2026-12-19 (PR card, hide + settings, link hover peeks: see the "27" notes); all 36 items done. NOW (2026-12-19, user said "làm hết đi"): the "LEFTOVERS round" note in Progress notes; most is DONE (stash, Add to chat on sent images, list renumber, code colors in box, Stash on checkout row, T3 Cite, editor Add to chat, table PNG). Left: (OpenCode earlier part + Orca goal replace DONE 2026-12-19) rustls CI blocker DONE (aws-lc-rs) 2026-12-19; all CI checks pass locally. Untested live: editor Add to chat (native menu), ⌘S in a queued edit, cite card click scroll. Installed build = 12:50 (leftovers not installed; ask before installing). Dev-app test: TERN_CONTROL=/tmp/ternt/pr.sock XDG_CONFIG_HOME=/tmp/ternt/xdg scripts/dev-app-macos.sh /tmp/ternt/repo; gh needs `ln -s ~/.config/gh /tmp/ternt/xdg/gh` (remove after); a relaunch loses the chat, resend a tiny prompt; then the big ones (17 dictation, 18 rich composer, 22 image
annotation, 27 PR card + link previews).
Second session (2026-12-18) did 11, 4 and 9,
the third 16 (notes below). Go on, in this order unless the user says
otherwise (15 Mermaid done too): FIRST finish 10 (tool rows by kind: the
Read view draws nothing yet, see the 10 progress note), then the small ones (19,
20, 23, 24, 33, 35, 36, 12 filter + "New", 2 account switch), then
dictation / rich composer / image annotation / PR card. Ask the user
before installing. Codex live checks need the user to trust
/tmp/ternt/repo in Codex (writes ~/.codex/config.toml): ask first.
Other sessions edit chat_view.rs / claude/mod.rs at the same time: a
build broken by their half-done edits clears in a minute; wait, retry.
After a template change, `cargo build -p tern-app` before relaunching the
dev app (an old binary with a bad template aborts at launch; `open
--stderr FILE` shows the panic).

Files that matter:
- `crates/tern-app/src/chat_view.rs` — the chat view; most new code
  (snapshots `snap_files`/`snap_turn_end`, rewind dialog, limit card
  `limit_scope`, quotes `quote`/`QuoteInChat`, `RunInTerminal`, fork
  `fork_from`, Retry/`force_stop`, keys in `bind_keys`, drafts
  `save_draft`/`draft_path`, `paste_long`/`unpaste`/`strip_hidden`, rail,
  `read_aloud`, `cmd_enter`).
- `crates/tern-app/src/templates.json` — `chat.*` templates (chat.limit,
  chat.stuck, chat.approval.strip, menu.chat.selection, menu.terminal,
  dialog.rewind*, rail in `chat`, buttons in chat.text / chat.code /
  chat.user / chat.notice).
- `crates/tern-app/src/link_text.rs` (selectable text + ⌘-click links),
  `links.rs` (`link_code_paths`, `resolve_here`), `template/draw.rs`
  (`"select"` attr), `terminal_view.rs` (right-click menu, `run_line`),
  `workspace.rs` (`open_path`, `quote_in_chat`, RunInTerminal handler).
- `crates/tern-fs/src/checkpoint.rs` — git snapshots (capture/restore/changes).
- Added 2026-12-18/19: `crates/tern-app/src/chat_read.rs` (`tern --chat
  read`, wired in `agent_cli.rs` + its guide), `crates/tern-chat/src/attached.rs`
  (attached-chat envelope), `chat_stash.rs` (⌘S stash), `table_copy.rs`
  (table Copy menu), `link_text.rs::right_clicked` + vendored gpui-base
  `right_clicked_link`; in chat_view.rs: `ReadingPlaces`, `track_reading` /
  `new_row_of` (New marker), `rail_panel_scope` / `rail_filter` (rail panel),
  `Mention` / `chat_hits`, `side_of` / `AddToChat`. A new template slot
  must be listed in template/mod.rs's known slots (~line 988).
- Added 2026-12-19 (sixth session): `composer_md.rs` (18), `image_draw.rs`
  + drawing in `image_viewer.rs` (22), `accounts::all` + limit card account
  menu / More menu in chat_view.rs (2), dictation via vendored
  gpui-component `speech` (17, `voice_scope`/`toggle_dictation`),
  `assets/macos/Tern.entitlements`, Info.plist keys in bundle/dev scripts.
  Dev controls added: `chat-limit MIN`, `chat-account ID`. Dev `key enter`
  types a "\n" a real key doesn't (see 18 note).
- `crates/tern-chat/src/model.rs` (`LimitHit`, `limit_line`, `DiskFile`,
  `Transcript::limit/disk`), `timeline.rs` (`Open::Message`, `folded`,
  `is_divider`, `turn_files` disk merge, `set_hour24`), `tasks.rs`,
  `codex/app_server.rs` (`codex_policy`, `turn_line`, CODEX_COMMANDS),
  `driver.rs` (`choose_mode`, `modes`).

Decisions: copy the refs' behavior (T3 checkpoint design, Orca quote
format, Orca limit card words, T3 "Edit from here?" dialog); checkpoints
keyed by the user message id Tern generates; drafts in
`data/chats/<session>.draft`; ⌘⇧Enter not bound (global zoom key); Esc on
approvals folds (no deny). Other sessions edit the same tree (Session
History: `history_view.rs`, `tern-chat/src/history.rs`, `Control::ContextUsage`
in fold.rs): don't touch their parts; rustfmt only your files.

Live test recipe: `cargo build -p tern-app`, then
`XDG_CONFIG_HOME=/tmp/ternt/xdg scripts/dev-app-macos.sh /tmp/ternt/repo`
(scratch git repo), drive with `printf 'chat-send …\n' | nc -U -w 5
target/dev.sock` (`chat-state`, `chat-rewind N`, `click X Y` in window
points, `key …`), window id via `/tmp/ternt/bin/winid "Tern Dev"`
(swift helper, source in the theming handoff), `screencapture -x -o -l ID`.
A chat-send spends the user's Claude usage: keep prompts tiny.

## Done in this session (uncommitted)

- Selectable chat text: template text attribute `"select": true` (HTML
  `user-select: text`) draws `crate::link_text::LinkText` (gpui-base
  `SelectableText`, vendored with `with_highlights` + `layout`, noted in
  `vendor/README.md`). On: user message, command + output (ANSI colors kept),
  reasoning, notice, raw, receipt, approval, elicit, question title, tasks,
  tray error, trust path.
- ⌘-hover / ⌘-click links in that text, as the terminal's (URL → browser tab,
  Shift = system browser; path → `workspace::OpenPath` action, shared with
  the terminal's `TerminalEvent::OpenPath` via `Workspace::open_path`).
  Relative paths resolve against the scope var `link_root` (chat root).
- Markdown replies: a code span naming an existing file becomes a
  `file://…#L<line>` link (`links::link_code_paths`, `resolve_here`), opened
  by `markdown_extras`' link handler.
- Not yet seen live in the app.

## The gaps, in the order to do them

High
1. [x] Rewind restores files too (T3 `useTimelineRewind.ts`, "Revert files
   too" / "keep changes"; Orca git checkpoints). Tern rewinds the
   conversation only.
2. [x] Usage-limit card: Retry after reset, auto-continue at reset (setting +
   cancel), switch account, hand off (Orca `usage/NativeChatUsageLimitCard.tsx`,
   T3 `UsageLimitRecoveryBanner.tsx`). Tern: a notice (`tern-chat/src/claude/fold.rs` rate_limit).
3. [x] Quote selected text into the composer: from a reply (T3
   `AssistantSelectionToolbar.tsx` + citation chip), from a terminal
   selection ("Add to chat", T3 `TerminalContextInlineChip.tsx`, Orca
   `TerminalContextMenu.tsx`), reply-to-message button (Orca
   `NativeChatReplyAction.tsx`).
4. [x] Codex: images, approval/sandbox modes + plan mode, fork/compact, slash
   commands, `$` skills (Orca `src/main/codex/structured/*`). Tern caps in
   `tern-chat/src/codex/app_server.rs` (~641) turn these off.

Medium
5. [x] Draft text survives a restart (`window_state.rs` `SavedTab::Chat` has
   no draft; T3 `composerDraftStore.ts`, Orca `drafts/*`).
6. [x] Fork from any reply (button on each reply) + "Forked from" row that
   opens the source chat.
7. [x] Failed turn: Retry / Continue; Force stop when Stop is ignored (T3
   `ThreadActivityBanners.tsx`, Orca `NativeChatInterruptedContinue.tsx`).
8. [x] Composer keys: ⌘⇧M model, ⌘⇧E effort, ⌘⇧A mode, ⌥↑ edit queued,
   ⌘⇧Enter steer queued (T3 `packages/shared/src/keybindings.ts`).
9. [x] Turn diffs from git (files changed by Bash too), diff line comments
   sent with the next message (T3 `DiffPanel.tsx`, `AnnotatableCodeView.tsx`).
10. [x] Tool rows by kind: Read with line numbers + highlighting, Grep
    matches marked, web search as links, `exit N` (T3 `V2ItemInspector.tsx`,
    `FileReadResult.tsx`, `FileSearchResults.tsx`, `ShellCommandBlock.tsx`).
11. [x] User messages as Markdown; long ones fold with "Show more".
12. [x] Message rail (ticks per user message, hover preview, jump) + "New"
    marker (Orca `viewport/rail/*`, `viewport/new-rows/*`, T3 `TimelineMinimap.tsx`).
13. [x] Long paste becomes an attachment (Orca `paste/*`, T3 `useComposerAttachmentIntake.ts`).
14. [x] Claude TaskCreate/TaskUpdate in the task list (T3 `ClaudeAdapterV2.ts`).
15. [x] Mermaid in Markdown; "Run in terminal" on code blocks (T3
    `MarkdownCodeBlock.tsx`).
16. [x] Switch agent mid-conversation with a "switched" divider (Orca
    `NativeChatHarnessSwitcherPopover.tsx`).

Low
17. [x] Dictation (mic). 18. [x] Rich composer (fences, list continuation).
19. [x] Stash ⌘S. 20. [x] @-mention chats; pills for mentions.
21. [x] Typing anywhere goes to the composer. 22. [x] Image annotation.
23. [x] Link right-click menu (copy path, reveal). 24. [x] Table copy MD/CSV.
25. [x] Compaction / new session / fork as dividers. 26. [x] Read aloud.
27. [x] PR card + link previews. 28. [x] Plan card Copy/Download.
29. [x] PageUp/PageDown/Home/End scroll the transcript. 30. [x] Clock by
locale. 31. [x] Esc on an approval folds it (Orca) instead of deny+stop.
32. [x] Send-key setting (Enter / ⌘Enter). 33. [x] Over-length warning.
34. [x] Hidden characters stripped from pastes. 35. [x] Scroll position kept
across restarts. 36. [x] Side chat "Add to chat" back to the main thread.

## Progress notes

(Add a line per item as it lands: what, where, how verified.)

- 1: `tern-fs/src/checkpoint.rs` (T3's design: temp index copied from the
  repo's, `add -A`, `commit-tree`, `refs/tern/checkpoints/<message id>`;
  restore = `restore --source --worktree --staged`, `clean -fd`, `reset`;
  nested repos excluded; repos with their own filter programs skipped; 30-day
  prune). `ChatView::dispatch` → `snap_files` holds the lines written to the
  agent until the snapshot is done. Rewind dialog = T3's "Edit from here?"
  (Cancel / Revert files too / Revert and keep changes). Unit test in
  tern-fs. Not seen live.
- 2: `Transcript::limit` (`LimitHit`) from `rate_limit_event` rejected
  (`resetsAt`) or a failed result's limit line (`model::limit_line`, Orca's
  `claude-limit-line.ts`); cleared on send / allowed. Card `chat.limit` in
  the composer dock: Back at / Continue automatically (timer at reset) /
  Continue / Copy / Close. Not done: Codex limits. Not seen live.
  2026-12-19: Orca's account switcher (`limit_account` button, menu
  `menu.chat.accounts`, Claude only, shown with 2+ accounts):
  `ChatView::switch_account` ends the agent and starts it again as the
  other account on the same session (accounts share `projects`);
  `limit_moved` marks the hit moved away from, so the card says "X can
  continue now" with Continue. Orca's More menu (`limit_more`,
  `menu.chat.limit`): "Hand off to agent" opens the model picker (Tern's
  harness switch, item 16; with another agent picked the card says it can
  continue), "Copy error". Dev controls `chat-limit MIN`, `chat-account ID`.
  Seen live: card, account menu (3 accounts, check on current), switch →
  "tempcuong@… can continue now" + usage bar of the new account, More menu,
  picker opens. Not seen: a real Continue after a switch. Orca offers only
  signed-in accounts; Tern lists all (a not-signed-in one fails at start).
- 3: Orca's quote format (`> ` lines). Reply button on replies
  (`chat.text`), right-click Copy / Add to chat on selected chat text
  (`menu.chat.selection`), terminal right-click menu Copy / Paste / Add to
  chat (`menu.terminal`, none while the program takes the mouse) →
  `workspace::QuoteInChat` → shown chat or last chat tab. Vendored
  gpui-component: an empty context menu opens nothing. Not done: T3's
  floating "Cite selection" toolbar and citation chip, editor "Add to chat".
- 4 (partial): Codex driver says the permission mode per turn
  (`codex_policy`: Default = on-request + readOnly, Accept Edits =
  workspaceWrite, Bypass = never + dangerFullAccess), Plan =
  `collaborationMode` plan (default once left), images as `image` data URLs,
  `plan` items shown as a reply, `/compact` → `thread/compact/start`,
  `/review` → `review/start` (uncommittedChanges). Test
  `a_turn_says_the_mode_images_and_plan_as_orca_does`. Second session:
  usage limits (`account/rateLimits/updated` windows + `usageLimitExceeded`
  on `error` / failed turn → `Transcript::limit`, reset by the spent window
  else `model::codex_limit_reset` of "try again at …", Orca's
  `CodexUsageLimits`), Fast tier (`model/list` `serviceTiers` /
  `additionalSpeedTiers` → `Model::fast`; new `ChatDriver::choose_fast`;
  `serviceTier` per turn, "default" when off or the model has none),
  `$` skills (`skills/list` {cwds} at start, again on `skills/changed`
  with forceReload → `Transcript::skills`; composer `$word` reuses the
  slash list, `skill_query`/`word_at`, template `chat.commands` vars
  `skills`/`sigil`; a message naming `$skill` adds `{type: skill, name,
  path}` input, `model::named_skills`). Tests for each. Not seen live
  (opening Codex here asks to trust the folder in ~/.codex: not done).
  Then rewind + fork: `caps.rewind` true for Codex; a user message is
  known by its Codex turn (rollout `item_completed.turn_id` on load, a live
  one by its `turn/start` answer, `turn_of`; a steered one has none);
  `rewind_point` = the turn before (`rollout::user_turns`), `fork_point` =
  the last turn; new `ChatDriver::fork_lines` → `thread/fork {threadId,
  lastTurnId, excludeTurns}` (none kept: `thread/start`) in place of
  `start_lines`, called by `ChatView::start` with a fork. Goal: `/goal X`
  → `thread/goal/set` (active; starts work), `/goal` → get,
  `thread/goal/updated|cleared` → `Transcript::goal` (`model::Goal`,
  `label`, `elapsed_s`, `goal_time`), read back on resume (`goal-read`,
  quiet); banner `chat.goal` in the composer dock (Orca's
  `NativeChatThreadGoalBanner`: label, objective, time, Clear / Pause /
  Resume / expand) via new `Control::GoalClear` / `GoalStatus` (Claude:
  none). Not done: Orca's clear-before-replace (resets usage; Tern sends
  one line per request). All tested by unit tests; none seen live.
- 5: drafts in `data/chats/<session>.draft`, written 0.5s after typing
  stops, removed when empty, read back when the chat opens.
- 6: Fork button on each reply (`chat.text` `fork`, `fork_from`: cut =
  `rewind_point` of the next user message, `at` = its time − 1; latest
  reply = `/fork`). Forked chats get a "Forked from the conversation above"
  notice after the copy. Not done: clicking it to open the source chat.
- 7: Retry on the last failed turn's notice (sends its message again);
  Force stop card (`chat.stuck`) 8s after Stop if the turn goes on
  (`force_stop`: closes the agent, `driver.ended`).
- 8: ⌘⇧M model picker, ⌘⇧E next effort, ⌘⇧A next mode, ⌥↑ edit last
  queued. ⌘⇧Enter left: it is the global zoom-pane key.
- 11 (partial): long user messages fold (`timeline::folded`, 12 lines /
  1200 chars, `Open::Message`, Show more / Show less). Markdown (second
  session): `chat.user` holds a `markdown` slot; `timeline::user_markdown`
  keeps each typed line break (hard breaks outside fences, Orca's
  remark-breaks; test). Web: `slots.markdown` with `breaks: true`
  (chat.js `markdown(src, {breaks})`). Vendored gpui-base markdown.rs:
  unknown HTML tags (`<Button>`) show as text, known ones beside them
  still render (Orca's `remarkUnknownHtmlAsText`, `unknown_html`; also for
  replies; its test can't run, the crate isn't a workspace member). Seen
  live: bold, code, `<Button>` as text, `<b>` bold.
- 14: `tasks.rs` reads TaskCreate / TaskUpdate / TaskList incrementally
  (T3's `applyClaudeTaskTool`), test added.
- 15 (partial): shell code blocks get "Run in terminal" (new shell tab,
  `TerminalView::run_line`, held until the terminal is reached). Not done:
  Mermaid.
- 9 (partial): a snapshot `<id>-end` as a turn ends (`snap_turn_end`),
  `checkpoint::changes` (numstat + per-file patch) → `Transcript::disk` →
  `timeline::turn_files` adds files no edit call changed, with their patch
  (shown under the diff card, keyed by `disk_key`). Seen live: a `sed` +
  `printf` turn shows both files and the diff. Second session: turns read back from
  history get theirs (`history_turn_diffs`, from `load_history`, which now
  takes `cx`): seen live. Diff line comments (T3's review comments): the
  turn card's diffs take `on_add_annotation` (the + beside a line, vendored
  `DiffState::range_text` quotes the lines), a box under them
  (`chat.diff.comment`, Enter / Comment saves), saved ones under their line
  with Delete, chips over the message box (`review_comments`, ×); sent
  after the message's words as T3's `<review_comment filePath rangeLabel>`
  block with a fenced excerpt (`review_comment`, `range_label`, test). Seen
  live up to the chip; the send itself not run. Also fixed: the typing
  redirect (21) took keys from any box not on its list (diff comment, queued
  edit): now only when the transcript itself is focused.
- 12 (partial): message rail (`chat.rail`, from 3 messages): a tick per
  user message, its words as tooltip, click scrolls to it. Not done: the
  current one marked, filter box, "New" marker.
- 13: pastes over 30 lines / 3000 chars go in as `[Pasted text #N +L
  lines]`, put back on send (`unpaste`). Drafts keep the token only.
- 21: a printable key with the transcript focused (`reading_focus`) goes
  into the message box. Seen live.
- 25: compaction / fork notices draw as a divider (`timeline::is_divider`).
- 28: plan card (ExitPlanMode approval) gets Copy and Save (writes
  `plan-<time>.md` in the folder and opens it).
- 29: PageUp/PageDown page the transcript (also from a short message box),
  ⌘Home/⌘End; vendored `MessageScrollerState::scroll_pages`/`scroll_to_start`.
- 31: Esc on an approval folds it to a strip (`chat.approval.strip`), Deny
  stays on the card.
- 34: `strip_hidden` on paste (tags but flags', bidi, zero-width, controls)
  with a notification; test added.
- 12: the rail marks the message at the top (`rail_top`, observed from the
  scroller).
- 26: Read aloud on replies (macOS `say`, code blocks left out; click again
  stops). `Volume2` added to the bundled icons.
- 30: `timeline::set_hour24` from `platform::hour24` (macOS Force24/12Hour,
  else the region: CLDR 12-hour regions).
- 10 (third session, IN PROGRESS): T3's inspector looks. Parsing in new
  `tern-chat/src/tool_view.rs` (tests, 10): `view(tool)` → `ToolView::Read`
  (Claude's `N\t…` lines, numbered when part of the file, `range_label`
  L12-40, note), `Search` (Grep files / content `path:N:text` / count /
  one-file `N:text`; Glob), `Web` (WebSearch `Links: [...]`, http(s)
  only); `exit_code` (`Exit code N` first line of a failed Bash);
  `matcher`/`marks` (regex, case-insensitive when a line only matches so,
  T3's rule; new dep `regex` in tern-chat). App: `ChatView::result_view`
  (cache `results` by entry + result len + highlight theme),
  `result_scope` (vars read/search/web, lists `search_groups`,
  `web_links`, slots `read_lines`/`hit_lines` = template
  `chat.result.lines`: padded numbers column + nowrap LinkText with
  tree-sitter colors via `highlight()` / match marks in warning/25%),
  `result_frame` (open_read / open_hit → `OpenPath` at the line, web_link
  → browser), `ResultView`/`Lines`. Templates in `chat.line` (`open &&
  read|search|web` nodes, `exit` in the command row), elements
  `chat.result*`, `chat.tool.exit` in style.rs; chat_output strips the
  `Exit code N` line. Seen live: Bash `exit 1` on the right of the command
  with the line stripped; WebSearch links list (click not tried). BUG LEFT:
  an opened Read line (`chat-state` open has Tool(10)) shows nothing under
  it, though `view()` parses its result (test
  `a_read_ending_in_an_empty_line_is_read`): look at why the `open &&
  read` node doesn't draw (is `diff_view` Some for Read? does the row's
  `open` var hold? is `result_view` reached?). Live chat to retry:
  `chat-open 0a82aa4c-2d40-4d50-9026-953aa43ca6ea` in /tmp/ternt/repo
  (open "Worked for 2s", "Read 1 file", the Read line). Grep/Glob weren't
  in that Claude session's tools: only unit-tested. Then fmt (my files
  only), clippy, tests, tick 10.
  FOURTH SESSION: no bug after all (an old binary): rebuilt, the Read
  card shows (head path + L1-2, numbered lines), its name opens the file;
  Grep seen live from a made-up session (groups per file, "2 matches",
  case-insensitive marks). Ticked.
- 15 Mermaid (third session): T3's `MermaidDiagram` behavior.
  `crates/tern-app/src/mermaid.rs` lays out with the `mermaid-rs-renderer`
  crate (MIT, pure Rust, 23 diagram kinds; `default-features = false`: no
  clap, no resvg) as SVG in the app theme's colors (Mermaid dark/modern
  base, boxes = background with a muted border, the theme's chart colors
  for pies, the UI font unless it is `.SystemUIFont`, then Helvetica Neue),
  root width/height scaled by the window's scale factor so gpui's SVG image
  is sharp; cached (64) by source + colors + scale. Vendored
  `TextView::code_block_body` (gpui-base, passed on by gpui-component's
  compat) puts it in the code block's place (`chat_view::mermaid_body`,
  in `markdown_extras` for all chat Markdown; in a reply only once it
  stopped streaming). Template `chat.mermaid` (frame `diagram_box`, slot
  `diagram`): a click opens it in `image_viewer` on the theme background
  (`Diagram::backed`), whose Open writes it out and opens it in a tab.
  `chat.mermaid.error`: "Unable to render diagram: …" over the source; a
  one-line source the crate reads as an empty diagram says "The diagram is
  empty". No Wrap button on a mermaid block; Copy copies the source. Tests
  in mermaid.rs. Seen live: flowchart, sequence diagram, error, expanded
  view. Not done: the web chat (tern-web) shows mermaid blocks as code.
- 16 (third session): Orca's harness switch. The model picker of a begun
  chat is no longer locked to its agent (still locked viewing a subagent,
  and for a draft that can't move); picking another agent sets
  `ChatView::switch_to` (pill shows its icon + model, strip `chat.switch`
  "Switches to X for your next message" + Cancel; picking the chat's own
  agent again cancels). The next new turn (`send_message`, not a steer)
  runs `commit_switch`: the running agent closes, a "Switched from A to B"
  divider (`timeline::is_divider`), new driver + session id, the agent's
  news reset (models, mode unless the new one has it, usage view), and the
  message goes out after `tern_chat::carry::context` (Orca's preamble /
  closer and budgets: 36k total, 8k a message, 8k tools, first request +
  latest exchange first, docked task list as state) — shown without it
  (`carry::without_context` in the Claude fold, Codex rollout, OpenCode
  replay). Earlier parts kept in `data/chats/<session>.before` (`agent\t
  session` lines, `read_chain`/`write_chain`), read back before the
  current conversation by `prior_entries` in `load_history`, the driver's
  indices moved by new `ChatDriver::shift`; a fork copies the chain.
  Rewind only after `self.prior`. Dev command `chat-switch AGENT`; state
  shows `agent= prior= switch=`; `chat-open ID [AGENT]` reopens one as
  restored. An agent that names its own id (OpenCode `ses_…`, Codex) takes
  the chain file along (`chain_follows`); ids with `_` now name files
  (`file_id`, also fixes OpenCode drafts). OpenCode's chunked user replay
  is stripped too. Tests: carry (4), Claude shift, OpenCode chunks. Seen
  live: Claude "ping" → switch strip + pill → OpenCode answered "ping"
  (context carried), divider, message shown as typed; after a restart
  both parts show again. Not done: an OpenCode part as an *earlier* agent
  doesn't show again after a restart (its history comes only from a
  running `session/load`); Codex not run live.
- 33 (fourth session): T3's prompt length check. `send` builds the
  outgoing text (`outgoing`: pastes back + diff comments) and stops when it
  is over `MAX_MESSAGE_CHARS` (120,000 UTF-16 units, T3's
  PROVIDER_SEND_TURN_MAX_INPUT_CHARS); `too_long` holds T3's words ("Prompt
  is N characters over the 120,000-character limit. Shorten or split it
  before sending."), shown under the box (`chat.composer.error`), checked
  again on each change until under. Unit test. Not run live (a miss would
  send 120k characters).
- 24 (fourth session): T3's table Copy menu. Vendored gpui-base already had
  `TextView::table_actions`; `markdown_extras` draws `chat.table` (copy
  button, right) with `menu.chat.table`: Copy as Markdown / CSV / HTML / for
  chat apps (`table_copy.rs`: T3's csvCell quoting, aligned columns in a
  fence with wide characters as two, alignments from the delimiter row).
  Not done: Copy as PNG; HTML goes as plain text (gpui's clipboard has no
  text/html). Unit tests; seen live (CSV and chat text checked with pbpaste).
- 19 (fourth session): T3's composer stash. `chat_stash.rs`: one list for
  all chats, newest first, max 100 ("Stash is full…"), in
  `data/chat-stash.json` + images in `data/chat-stash/`; an entry keeps the
  words with their `[Pasted text #N]` references and the pastes. ⌘S
  (`StashPrompt`, ChatView context): words/images → stashed, box cleared;
  empty box → the only entry back, else the list toggles. Badge
  `chat.stash.badge` ("Stash N", right, over the box) toggles the list
  `chat.stash` (snippet 90 chars, images, age, ×; empty-state words);
  ↑/↓ mark, Enter restores, ⌘⌫ deletes, Esc / click outside / typing closes.
  Restore appends after a blank line (`merged`, pastes renumbered) and
  removes the entry. Unit tests; seen live: two stashes, badge, list, ↓ +
  Enter restore, badge + ⌘⌫ delete. Not done: T3's pulse on the count,
  stashing a queued message being edited.
- 23 (fourth session): Orca's link rows in the chat's right-click menu
  (`menu.chat.selection`): a URL → Tern Browser / System Browser / Copy
  link; a file → Open file / Open with default app / Reveal in Finder /
  Copy Path; a folder → Open folder / Reveal / Copy Path; the selection rows
  under them when text is selected. The link under the press:
  `link_text::right_clicked` (LinkText notes it on a right press; Markdown
  through vendored gpui-base `right_clicked_link`, which also stops a right
  press from opening the link). Seen live: URL menu + Copy link, folder
  menu + Copy Path.
- 35 (fourth session): as the refs do it, not across app restarts: T3
  (`timelineScrollAnchoring.ts` rememberTimelinePosition) and Orca
  (`use-native-chat-reading-position.ts`) keep the reading place in memory
  per thread. `ReadingPlaces` (gpui global, latest 100 sessions): the tab's
  `on_release` notes the entry at the top + offset (None at the end);
  `load_history` takes it as `restore`, `refresh` holds it once rows exist.
  Seen live: top kept over two close/reopen, end opens at the end.
- 20 + 36 (2026-12-19): T3's thread contexts, read with a Tern command
  (the user's choice) in place of T3's `t3_thread_read` MCP tool.
  `tern --chat read ID [--activity] [--before P | --after P] [--limit N]
  [--item P --offset O]` (`chat_read.rs`, in the guide): finds the session
  file itself (Claude under the default account's `projects/*/ID.jsonl`,
  Codex `rollout_path`), loads it with the agent's driver (earlier agents'
  chain first), prints the newest 20 messages (T3's paging and cut items).
  `tern_chat::attached`: `entry` (T3's thread entry words, pointing at the
  command by the exe's path), `append` (`<tern_context version="1">`
  envelope after the words), `strip` (timeline + chat view + web show the
  words; the chat view shows the titles as chips over the bubble).
  ChatView `chats` (chips in the composer, × removes, sent and cleared in
  `send`/`outgoing`, `attach_chat`). 20: the `@` list (`Mention` enum)
  takes the folder's saved chats (`sessions::saved`, Claude + Codex) after
  the best 3 files, by title (`chat_hits`); picking one drops the `@word`
  and attaches it. 36: a side chat (Ask in side chat, `/side`, `/btw`)
  keeps its main chat in `data/chats/<session>.side` (`side_of`), shows a
  `chat.side` strip with "Add to chat" (T3's tooltips; off until its first
  message) → `ChatEvent::AddToChat` → workspace attaches it to the main
  chat's tab (opened again if closed) as "Side chat: TITLE". Tests: paging,
  cuts, items, envelope, parse, chat hits. Seen live: @ list with chats,
  chip, a sent message showing the chip (envelope hidden), Claude ran
  `tern --chat read` and answered from the attached chat; /btw side chat
  strip + Add to chat → chip in the main tab. Not done: stash keeps no
  attached chats; web shows no chips (envelope hidden there).
- 12 (2026-12-19): Orca's "New" marker (`native-chat-new-rows-marker.ts`):
  `track_reading` in render: with the window active, a change drawn after
  the window was behind, or not drawn for over 1s after it came (a hidden
  tab doesn't render), marks the first entry after `seen` (entries, size of
  the last, which may grow; never a user message) as `new_from`;
  `new_row_of` puts it over that row, or the bar of the turn it is in; its
  sig changes so the row is measured again. `chat.new` (NEW + line,
  `chat.new.label/line`, info color). Typing in the box clears it; history
  read back is seen. Window activation is observed. Orca's rail panel
  (`NativeChatRailMessagePanel.tsx`, `native-chat-rail-filter.ts`): hover
  over the rail (`rail_box`) opens `chat.rail.panel` (300 wide, beside the
  ticks): "Filter your messages" box (slot `rail_filter`, added to the
  template's known slots in template/mod.rs), "N of M", "No messages
  match", rows (words from the match after "…", time), ↑/↓ mark, Enter /
  click goes and closes, Esc clears then closes. Dev control `hover X Y`.
  Seen live: New over a reply that came with the window behind, gone on
  typing; panel, filter "read" → 2 of 4, Enter jumps. Not done: Orca's
  setting to turn the marker off; its compact time format.
- 17 (2026-12-19): T3's voice input on the vendored gpui-component
  `speech` module (`SpeechState`, SFSpeechRecognizer on the device only,
  cpal microphone, `SpeechWaveform`), its `speech` feature on for macOS only
  (tern-app Cargo.toml; Windows' recognizer is Microsoft's online service,
  Linux has none, and cpal would need ALSA there). Mic button in the
  composer bar before send (`dictate`, ⌘⇧D, Stop while recording, spinner
  while transcribing), waveform pill over it (`chat.voice`, slot
  `voice_wave`), note pill (`chat.voice.note`: "No speech heard" 2.5 s, or
  the failure with Retry / ✕), Esc discards. Text goes in at the cursor, a
  space after a word. Info.plist usage strings in bundle-macos.sh +
  dev-app-macos.sh; release signing gets `assets/macos/Tern.entitlements`
  (audio-input, needed under the hardened runtime). Vendor fix: kLSRErrorDomain
  201 (Dictation off) → `SpeechError::Unsupported` (vendor/README.md). Seen
  live: mic, the system's microphone prompt with Tern's words, the "Dictation
  is off" note (Dictation is off on this Mac). NOT seen: a real recording
  (needs Dictation on + mic allowed for Tern Dev), the release build's
  entitlement. Windows clippy not run.
- 12 fix (2026-12-19, user bug): the rail lay under the details card (its
  clicks went to the card: no jump, or the card's rows scrolled). Now
  `rail_right` = the card's room + 4 when the card fits beside; a tick's
  click closes the hover panel (`rail_close`), which lay over the message
  it went to. Seen live with the card open.
- 18 (2026-12-19): T3's rich-composer keys on the plain message box,
  `composer_md.rs` (pure, tested): Enter in a list item adds the next
  (number + 1, `[ ] ` for tasks, split at the cursor), on an empty item
  moves out a level / drops the marker; Enter in a ``` / ~~~ block keeps the
  line's indent, on the closing fence leaves it; ```lang + Enter closes the
  block around the cursor; `> ` quotes go on, an empty one ends; Tab /
  Shift-Tab move an item or a code line a level. Enter there doesn't send
  (as T3), ⌘↩ does. Hooked in `capture_action(Enter)` (`markdown_key`), not
  in `PressEnter`: the textarea's submit-on-Enter propagates the key, and
  the dev `key` control (`dispatch_keystroke`) then types its "\n" before
  the event comes (a real key on macOS doesn't: `handle_key_event` types
  only held keys). Not done: T3's code-block highlighting in the box,
  ordered-list renumbering. Seen live with the dev `key` control.
- 22 (2026-12-19): T3's `ImageAnnotationOverlay` for images going with the
  next message: their thumbnail's viewer has a pencil (`draw`) →
  toolbar `chat.image.tools` (Draw D / Arrow A / Text T / Erase E, theme +
  5 swatches, Undo ⌘Z, Cancel Esc, Done Enter, "could not be saved" note).
  `image_draw.rs` (pure, tested): marks in image pixels, T3's arrow head,
  erase hit-test, SVG of the marks, `flatten` = image → tiny-skia pixmap,
  marks via resvg 0.45 (already in the tree; system fonts only with a
  label) → PNG, name `<stem>.png`. `image_viewer.rs`: `Drawing`, live
  strokes on a canvas (lyon round caps), labels as text divs (no outline
  live; the PNG has T3's outline), `SaveDrawn` puts it in the attachment.
  The dialog's Enter/Esc come as `Confirm`/`Cancel` (a label's Enter falls
  through to Confirm): captured while drawing. Icons MoveUpRight, Type,
  Eraser added to `ExtraIcons`. Seen live: draw, arrow, label, red, erase,
  undo, Esc, Done → the thumbnail drawn on. Not done: T3's draw on sent
  images / browser previews.
- 27 PLAN (2026-12-19, not started in code). Refs read: Orca
  `tools/pull-requests/NativeChatOpenedPullRequestCard.tsx` +
  `shared/native-chat/tools/native-chat-opened-pull-requests.ts`
  (detection), `links/previews/*` (hover peeks: GitHub via its lookup, web
  pages via `linkPreview.get`, og: meta, 10 min cache, no private hosts).
  Plan: (1) `tern-chat/src/pull_requests.rs`, pure + tests: a Bash tool
  whose command runs `gh pr create` / `glab mr create` at a command start
  (quoted text removed; not with `gh pr list|status|api`), URLs alone on
  lines of its result (`github…/OWNER/REPO/pull/N`, gitlab
  `/-/merge_requests/N`), no more URLs than create commands, dedup by
  host/owner/repo#N. (2) `Row::PullRequests(body)` in `timeline::build`
  before `Row::Diff` once the turn ended; `Look::row` returns None for it
  (front end draws it, as `Row::Queued`). (3) chat_view `render_prs` with a
  new `chat.prs` template: one PR "Opened repo#12 · title" + state icon
  colored (open green, draft faint, merged purple, closed red) + `+a −d`;
  several: "Opened N pull requests" foldable list. Info from `gh pr view
  URL --json title,state,isDraft,additions,deletions` run in the chat root
  in the background, cached by URL, reread every 60 s while open (back off
  on failure), merged/closed stop; include its state in `sig()` so the row
  remeasures. Click opens the URL (`cx.open_url` / Tern browser as links).
  (4) Link hover peek for GitHub PR/issue links in replies (same gh read),
  then web link peeks (needs an HTTP fetch + og: parse; ask the user
  before adding a fetcher dependency, privacy: Orca fetches on hover).
- 27 (2026-12-19): parts 1-3 of the plan above. `tern-chat/src/pull_requests.rs`
  (pure, tested): Orca's detection with a char scanner (quotes, comments,
  escapes, heredoc bodies incl. inside `"$(cat <<EOF`, arithmetic), create
  per command segment past `env`/`timeout N`/assignments, list commands and
  numbers the other commands name disqualify, URLs alone on a line, more
  URLs than creates → none, Codex JSON output unwrapped; `changes()` counts
  push / pr merge|edit|close... commands. `Row::PullRequests(body)` before
  `Row::Diff` once the turn ended, `Open::PullRequests` folds the list.
  `pr_card.rs`: `gh pr view URL --json title,state,isDraft,additions,deletions`
  in the chat root, `Look::wait` (60 s, doubling on failure up to 15 min,
  merged/closed stop, a change command rereads), due rereads wait for the
  chat's next render (`pr_due`) so hidden tabs ask nothing. chat_view
  `update_prs` (in `refresh`) / `render_prs`, template `chat.prs` +
  elements `chat.prs.*` (state colors: success / muted / base.magenta /
  danger), icons GitMerge, GitPullRequestClosed/Draft added. Click opens
  the URL (`browser::open`). Web: `prs_row` (names only) + chat.js frames.
  GitLab: name only (no `glab` read, as Orca). Seen live: a faked
  `gh() {...}; gh pr create` → "Opened cli#9999 · Sigstore verifier logic
  updates +81 −82" with the merged icon. Gotcha: the dev app under
  XDG_CONFIG_HOME=/tmp/ternt/xdg has gh signed out (gh reads
  $XDG_CONFIG_HOME/gh); a symlink to ~/.config/gh was used for the test and
  removed. Not done: Orca's "hide" button + setting; the several-PR list
  not seen live (unit-tested); part 4 link peeks.
- 27 part 4 (2026-12-19, user said do all, fetcher OK): Orca's hide
  button (eye-off on row hover, `prs_hide`) + settings `agents.show_opened_prs`
  and `agents.link_previews` (Settings ▸ Agents ▸ Chat; ChatView observes
  AgentsConfig and rebuilds). Link hover peeks (Orca `NativeChatLinkPeek`):
  vendored gpui-base `hovered_link` / `observe_hovered_link` (inline.rs sets a
  global as the mouse enters/leaves a Markdown link, vendor/README.md);
  `link_peek.rs` (pure parts tested): GitHub pull/issue links via `gh pr|issue
  view --json` (state, draft, author, updated, counts, checks rollup,
  comments, labels), else web pages fetched with ureq 3 (rustls + ring, system
  roots, 5 s, 1 MB, 5 redirects, no cookies) through `PublicResolver` (only
  public IPs, at every redirect; names .local/.internal/... and IP literals
  never), og:/twitter:/meta/title from the head, og:image (1 MB) + favicon
  (64 KB), 10 min cache (1 min for none). ChatView `link_hovered` (350 ms
  wait, 150 ms close unless the card is hovered, a press/scroll closes),
  `render_peek` with template `chat.peek` + `chat.peek.*` elements, above
  the link or below when no room, click opens the link, Retry. Link previews
  off: GitHub cards still (gh), no web fetch (Orca). Fixed on the way: the
  transcript's bounds canvas lacked top_0/left_0 (bounds were under the
  list: the selection bar's check was wrong too). Seen live: GitHub card
  (cli/cli #9999 Merged, title, author, updated, +81 −82), rust-lang.org card
  with og image + favicon, below the link when no room, closes on leave; hide
  button → setting false + note. Not done: peeks in tool rows' LinkText and
  the web chat; Windows clippy.
- LEFTOVERS round (2026-12-19, user: "làm hết mấy phần thiếu đi"), built,
  tests pass, NOT installed, not seen live: (a) `agents.mark_new_messages`
  setting (Settings ▸ Agents ▸ Chat, track_reading); (b) web chat: thẻ PR
  hidden when `show_opened_prs` off (look JSON `show_opened_prs`, chat.js
  drawRow), Mermaid drawn server-side (`tern-web/src/mermaid.rs`, theme from
  the look's `mermaid` = `mermaid::web_theme`, slot `mermaid` list, chat.js
  img data: URL, CSS `.md .mermaid`), attached-chat chips (`has_chats` /
  `chats` vars on user rows); (c) "Forked from the conversation above"
  notice clickable (frame `notice_open`) → `ChatEvent::OpenSession` →
  `open_saved_session`. DONE 2026-12-19 (seen live in the dev app): stash keeps
  attached chats (`Stashed.chats`, snippet "(1 chat)", restored as chips);
  T3's pulse on the stash tab (template engine got a `key` attribute,
  React's key: a changed key is a new box, its `appear` runs again,
  `Registry::rekey` drops the old one; tab is now a frame box
  `stash_toggle`, animations `stash-pulse-row/-count`, `stash-count-in`,
  element `chat.stash.badge.pulse`, count blue = $info.foreground since
  Tern's primary is white); clicking the tab keeps the message box's
  focus (T3); ⌘S in a queued message's editor moves it to the stash and
  drops it from the queue (`stash_queued`, attached chats split back out
  of the envelope with `tern_chat::attached::split`) — not seen live:
  Claude steers on Enter so nothing queues; needs an agent without steer.
  CI BLOCKER found: Cargo.lock's rustls 0.23.49 (pulled by ureq 3.6 for
  link peeks) deprecates `rustls::crypto::ring::default_provider`, so
  `clippy -D warnings` fails in tern-web conn.rs/push.rs (and link_peek.rs):
  ask the user (switch to aws-lc-rs, or allow the deprecation for ring).
  Peeks in tool rows' LinkText DROPPED: Orca peeks only Markdown links
  (NativeChatMarkdown) and the PR card, not tool output. "Draw on sent
  images" is not T3's either: T3 draws only on draft images ("only they
  have bytes to replace"); a sent (timeline) image's viewer has "Add to
  chat" (MessageSquarePlus) instead, putting it with the next message,
  viewer left open. DONE 2026-12-19, seen live: `image_viewer::Offer`
  (Draw for drafts / Attach for sent and queued images), button
  `add_to_chat` (`can_attach`), `ChatView::attach_image`.
  DONE 2026-12-19, seen live: ordered-list renumbering
  (composer_md.rs ports T3 composer-list-continuation.ts: `marker`
  parser, `renumber` = renumberFollowingItems, Enter on an empty nested
  item takes the parent's next marker, Tab nests under the sibling's
  content column numbered after its children, Shift-Tab outdents after
  the parent and re-nests the later siblings from 1; no multi-line
  selection Tab yet) and code-block colors in the box (vendored gpui-base
  `TextareaExtras` + `TextareaState::set_decorations`, slides with edits,
  vendor/README.md notes it; `ChatView::color_code`/`paint_code`,
  `composer_md::code_blocks`, T3's 20k max, >2k waits 300 ms; a theme
  change recolors only on the next edit; the box's code is not mono).
  User asked mid-way: the Stash tab now sits on the "Current checkout"
  row when that row shows (template `chat.stash.badge`, used in
  `chat.place`, else in the composer's own row), seen live.
  DONE 2026-12-19 (user: "làm hết đi"): T3 Cite — `tern_chat::citations`
  (Citation {chatId,text,comment,start,end,prefix,suffix}, `cite` with T3's
  32-char context on folded words, `label` 64, `append` = marks
  `[assistant-quote-N]` before the words + T3's `<assistant_citations>`
  block with its two descriptions, `split`; `attached::shown` = strip +
  split, used by timeline/rail/user row/chat_read); selection bar "Cite"
  (8000 UTF-16 max → "Shorten selection" disabled), composer chips (quote
  icon, pencil → comment box `cite_editor` slot, Enter saves, ×), cards in
  the sent bubble (`chat.cite.card`, click scrolls to the reply holding the
  words, `cited_row`), stash keeps them; seen live end to end. Editor "Add
  to chat" (Orca's Monaco action): viewer `Editor::context_menu` rebuilds
  the built-in items + "Add to chat" after Paste → `path:lines` + fence
  (`selection_reference`, tested) → `QuoteInChat`; NOT seen live (native
  NSMenu blocks the control socket). Table "Copy as PNG": `table_png.rs`
  (SVG measured by usvg itself, TextView's colors with alpha laid over,
  resvg at the window scale ≤3, T3's canvas limits) → clipboard image;
  seen live (pasted PNG matches the chat table). Not done of T3's: Read
  from here in the bar, inline citation chips in the text (Tern's are
  chips over the box).
  DONE 2026-12-19: OpenCode as an earlier agent shows again after a
  restart: `ChatView::lines` mirrors what its replay is made of (lines
  read + lines written that the daemon keeps, `tern_chat::kept_written` =
  the follower's Keep/Settled; only for agents with
  `!sessions::saves_transcripts`), reset in `load_history`, written to
  `data/chats/<ses>.lines` by `commit_switch`; `prior_entries` replays it
  with a fresh driver. Test `an_opencode_part_kept_as_it_went_shows_again`;
  seen live (Claude → OpenCode → Claude, relaunch, "bravo" part back). Its
  "Worked for" reads 0s after a restart (replayed lines carry no times).
  DONE 2026-12-19: Orca's goal clear-before-replace for Codex: `/goal X`
  over a goal sends `thread/goal/clear` (id `goal-replace`), its answer
  sends the set (`goal_next`, not on a replay); a set failing after the
  clear says Orca's GOAL_LOST words. Test
  `a_new_objective_clears_the_goal_before_it`; not run live.
  DONE 2026-12-19 (user: "làm tiếp đi"): rustls CI blocker fixed at the
  root: rustls (tern-web, tern-app) now uses `aws_lc_rs` +
  `prefer-post-quantum` (ureq 3.6 needs rustls >= 0.23.48, which deprecates
  ring's provider); `#[allow(deprecated)]` in link_peek.rs gone; ring stays
  for push.rs's own crypto and rcgen (tests). All CI checks pass locally:
  fmt, PowerShell grep, clippy -D warnings (macOS + Windows via cargo xwin),
  cargo test --locked --workspace. Nothing left in the LEFTOVERS list.
- 32: `agents.send_with_cmd_enter` (Settings ▸ Agents ▸ "Send with ⌘Enter").

## Left (2026-12-18, end of the first session)

Big, each its own piece of work: 16 switch agent mid-conversation (Orca
converts the transcript between agents), 17 dictation, 18 rich composer,
22 image annotation, 27 PR card + link previews, 15 Mermaid, 11 Markdown in
user messages, 4 rest (Codex fork/rewind, `$` skills, goal, usage limits,
Fast tier), 9 rest (turns from history, diff line comments), 10 tool views
by kind.
(11 done in the second session; 4 done: limits, Fast, `$` skills, fork/rewind, goal; 9 done; 16 done in the third, seen live.) 15 done in the third, seen live; 10 in progress (see its note: one bug left). Next: finish 10, then the small ones.
Small: 19 stash, 20 @-mention chats / pills, 23 link right-click menu,
24 table copy, 33 over-length warning, 35 scroll position kept, 36 side
chat back to the main one, 12 filter box + "New" marker, 2 account switch /
hand off in the limit card.

Checked live in the dev app (scratch repo /tmp/ternt/repo): code-span
links, Reply/Fork/Run in terminal buttons, rewind with "Revert files too"
(files back, git status clean), Bash-changed files in the turn diff with
their patch, typing redirect. Not seen live: limit card, Force stop,
Retry, fold, rail, paste reference, hidden-character strip, approval strip,
Codex changes (no Codex turn run), terminal right-click menu, read aloud.
fmt/clippy/tests (tern-app 430, tern-chat 214, tern-fs 70) pass; Windows
clippy not run.
