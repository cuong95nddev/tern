# Chat tab: Orca parity (handoff, 2026-12-15)

The user asked for the chat tab to look and work exactly like Orca's native chat
(`../refs/orca/src/renderer/src/components/native-chat/`, MIT; refs pulled to
b53a596 on 2026-12-14). Ported in phases, each built and checked in the debug app.
Uncommitted, not installed.

## Done

Phase 1, timeline (`chat_view.rs` build/render_row, templates `chat.user`,
`chat.bar`, `chat.text`, `chat.run`, `chat.line`, `chat.reasoning`,
`chat.activity`, `chat.notice`, `chat.raw`, `chat.empty`; elements in `style.rs`):
- user bubble right (fg 7%, border fg 6%, radius 14, max 588) with hover Copy;
- turn bar under it: "Working for 5s" / "Worked for 42s ›" (folds the turn to its
  replies) / "Interrupted after" / "Failed after";
- work runs: consecutive tool calls + finished thoughts as one line with Orca's
  sentence (`summary::run_sentence`, "Read 2 files and ran 1 command"; a single
  finished command shows the command), category icon, "· N failed", check; live:
  present tense + the latest call; opened: members along a guide line, each a
  tool line (`summary::line`: verb + target, +N/-N for edits, command/output/diff);
- reasoning rows "Thought"/"Reasoning", live tail "Thinking"/"Awaiting user input";
- Copy under each turn's last reply (always on the latest, hover on others);
- row gaps as Orca (16 / 8 / 6 / 0 in runs) via `row_gaps`;
- `task_started`/`task_notification` of a tool call no longer show as notices.

Phase 2, composer (`chat.composer`, `chat.commands`, `menu.chat_mode`):
card fg 4% / border fg 9% / radius 14; "+" attach, permission icon button with a
menu (Ask for approval / Accept edits / Approve for me / Plan / Full access when
started in it), Plan chip, model pill, context ring, round send (stop when working
with an empty box); Esc stops; ↑/↓ in an empty box recall sent prompts; the
slash menu floats over the box (COMMANDS heading, mono name over description).
Debug control `chat-type TEXT` fills the box without sending.

Phase 3, cards (done 2026-12-15, checked live in the debug app):
- The open request (`ChatView::prompt`, first unanswered Ask while live) takes the
  composer's place: template `chat.approval` (quiet; a plan is the "full" look via
  style vars `ask_pad_*`), `chat.question`, `chat.question.strip` (folded).
- Approval: shield + title ("Run a command?", "Apply file changes?", "Review proposed
  plan"…, `ask_look`), description + mono detail (3-line clamp, Details toggle shows all
  and an edit's diff), scrolling content (frame `ask_content`), reply box
  "Or tell Claude what to do instead…"; typed → Cancel + "Deny and send" / "Send and keep
  planning"; Enter sends, Esc clears then cancels (deny + stop turn), X cancels.
  New `Answer::DenyWith(words)` (tern-chat): Claude gets "… The user said: words";
  replay reads it back (`launch::denial_words`), allow+updatedPermissions → AllowSession.
- Question: band (icon, question, ✓, "i of n", ‹ › fold ×), option tiles (digit badge /
  check, "(Recommended)" → green pill, description), "Type your answer" box (TYPED pick),
  footer Back + Next/Submit/Skip/"Skip and submit"; single-select auto-advances 200ms;
  keys 1-9, ←/→, Enter, Esc folds to a strip (Enter/click opens).
- Receipts (`Row::Receipt`, `chat.receipt`): "You allowed [Bash]", "…for this session",
  "You denied [Bash]" + said words, "Request for [x] cancelled", "You approved the plan" /
  "You kept planning" (opens to the plan as Markdown), "Asked: …" (opens to Q → A).
- Gotchas: a template slot name must be listed in `template/mod.rs` SLOTS (added reply,
  answer, plan), else it silently draws nothing. A `use` with an `element` drops frames.
- Debug: `chat-type` fills the reply/answer box when a card shows; `chat-answer words TEXT`.
  Live test recipe: chat-new, send "Reply with just: ok", then `chat-mode default`
  (Claude starts in the user's bypass mode), then ask for a Bash command. Screenshots are
  ~1.69x the window's logical size (2552/1512): divide by that for `click`.

Phase 4, part 1 (done 2026-12-15, checked live in the debug app unless said):
- Plan exit: an approved plan while in Plan sends `set_permission_mode` to the mode it
  built in (`build_mode`: last non-Plan mode picked or reported; Default if none) before
  the allow, as Orca's `leaveClaudePlanModeOnApproval`. Builds; not checked live.
- Queued messages (`ChatView::queue`, template in `chat.composer` → `chat.queue*`,
  composer now wrapped in `chat.composer.base` so the tray tucks behind it): a message
  sent while a turn runs waits in a tray over the box ("Queued" ⌃ / "N queued" folded);
  rows: list-end icon, first line, Edit (back into the box) + Delete on hover, Steer
  (sends now into the turn) / Send when idle. The next goes by itself as a turn ends
  (`update_status`), one per turn; a turn the user stopped pauses it ("Paused" + Clear
  all / Resume) — paused path not seen live.
- Code blocks: language + Copy in the corner (`chat.code` via TextView
  `code_block_actions`); vendored gpui-base `node.rs` keeps 28px top padding when
  actions are set. Highlighting was already there. No wrap toggle yet.
- @ file mentions: the `@word` before the cursor opens a FILES list over the box
  (`chat.mentions`, same elements as the slash list): file name + folder, ↑/↓, Tab/Enter
  put `@path ` (quoted with spaces), Esc dismisses, click picks. Files read once
  (`tern_fs::search::files`, 50k) when the first `@` is typed. Placeholder now
  "Ask anything, @ to mention files, / for commands". `chat-type` now types (insert),
  so the cursor ends after the text.
- Jump-to-latest: MessageScroller's own button (on by default), left as is.

Phase 4, part 2 (done 2026-12-15, checked live unless said):
- Find in chat (⌘F, action `chat::FindInChat`, key context `ChatView`, bound in
  `chat_view::bind_keys` from main): bar `chat.find` over the top right (search icon,
  box, "i/n" / "No results", ‹ › , ×). Finds in replies' rendered text (ASCII either case,
  `find_in`) and in the user's messages; starts on the latest match; Enter / Shift+Enter
  step round, Esc closes. Replies now each keep a `TextViewState` (`ChatView::texts`,
  kept by `update_texts` in `refresh`, push_str while streaming) so matches are marked
  with `set_range_highlights` (`chat.find` match_background / current_background) and
  scrolled to with `reveal_range`; a matched message gets `chat.user` found_border.
  Slot `find_input` added to SLOTS. Enter also fires Change: `Find::query` guards it.
- Context card: hovering the ring (frame `context`, `chat.context.anchor`) shows
  `chat.context.card`: "Context  40.9k/1M (4.1%)" and a bar (fill px = track width ×
  percent, the engine has no % widths); ring and fill turn danger at 90%. No breakdown
  rows (Orca's come from /context).
- Effort: `Model::efforts` from `supportedEffortLevels`; `ChatDriver::effort_line`
  (Claude: control `apply_flag_settings {effortLevel}`, checked against the CLI: success);
  the model menu (`menu.chat_model`) gets an Effort section (Low … Extra high, Max) for
  the model in use; the pick is sent again when Claude starts anew. Menu itself not seen
  (popup menus can't be clicked through control); `chat-effort LEVEL` debug command and
  `effort=` in chat-state checked. No way back to "default" once picked.

Phase 4, part 3 (done 2026-12-15, checked live):
- Turn diff rollup (Orca `NativeChatTurnDiffRollup`): `Row::Diff(body)` after a finished
  turn's rows when its done, unfailed Edit/MultiEdit/Write calls changed files
  (`turn_files`, summed per file_path with `summary::patch_counts`). Template
  `chat.diffs`: card "N changed files +A -R", a row per file (icon, name, folder — relative
  to the root when inside it — +/-), first 20 then "Show N more" (`Open::DiffAll`); the
  row opens the file (new `ChatEvent::OpenFile` → workspace `open_file`), the chevron
  (`Open::DiffFile(body, n)`) shows each edit's diff (`update_diffs` wants them,
  `diff_view` slots). Seen: the last diff line is cut a little (diff height calc, maybe
  the same in opened tool lines) — check.

Phase 4, part 4 (done 2026-12-15, checked live in the debug app):
- Task list (Orca `NativeChatTaskList` / `NativeChatDockedTaskList`): new
  `tern-chat/src/tasks.rs` reads TodoWrite / update_plan inputs (`from_call`, `diff`,
  `previous`, `docked`; tests). Docked: a "Tasks c/n ›" row in the composer tray
  (`chat.queue` now shows for `queued || tasks_docked`, tasks above the queue with
  `chat.queue.divider`), opens to a 160px scrolling checklist (frame `tasks_scroll`); gone
  once emptied, or finished and a later turn started. Inline: a task call in an opened run
  is `Row::Tasks` (`chat.tasks`): "Tasks c/n", the changes ("Completed X", "Started Y"…)
  or "Tasks unchanged", "Full task list ›" (Open::Tool) for the whole list; a first list
  shows whole. Done tasks are struck: new template style property `line_through`
  (CSS text-decoration) in style.rs/markup/unmarkup.
  NOTE: Claude Code 2.1.347 in SDK mode has no TodoWrite nor TaskCreate tool, so this
  was checked with hand-written session JSONL opened by `chat-open SESSION`.
- Code blocks (Orca `NativeChatCodeBlock`): lines stay whole and scroll sideways until
  "Wrap lines" (text-wrap icon, `chat.control.on` when on); per reply + block span start in
  `ChatView::wraps`. gpui-base: `TextView::code_block_wrap` (also on the gpui-component
  compat TextView) → `NodeContext::code_block_wrap`; an unwrapped block puts the text in
  `horizontal_scroll_area` (vertical wheel still scrolls the chat). Copy buttons (code,
  user message, reply) turn into a green check for 1.5s (`ChatView::copied`,
  `chat.control.copied`). Plain `markdown()` views keep a Copy without wrap.
- Opening/closing a row keeps it in place (`ChatView::refresh_held`, used by `toggle` and
  wrap): `MessageScrollerState::visible_top` / `hold` (new), on vendored gpui-pre
  `ListState::visible_top` (the real top also while following the tail, padding included).
  The list stops following until scrolled back to the end.

Phase 4, part 5 (done 2026-12-16, checked live in the debug app):
- Diff height: `diff_view` now sizes as the Diff draws (code font = mono × rem/16, rem =
  theme font size; separator rem/4), so the last line isn't cut.
- Edit cards in an opened run (Orca `NativeChatDiffCard`): `chat.line` has an `edit`
  variant: chevron right after the counts (always), file name opens the file (frame
  `open_file`, stops the toggle), "Copy diff" at the right (copies the patch, check when
  copied; Line sig hashes `copied`).
- Queued message edited in place (Orca `NativeChatQueuedMessageComposer`): Edit turns the
  row into "✎ Editing message" + a box (slot `queue_editor`, in SLOTS) + Cancel/Save;
  Enter saves (emptied → removed), Esc cancels (root Escape capture checks it first, so
  the turn isn't stopped). `Queued::editor` holds the box; an edited one is held when the
  turn ends (the next unedited one goes); saved while idle and first, it goes then.
  `chat-type` types into it; `chat-state` now starts with `queue=[…]` (* = editing).

Phase 4, part 6 (done 2026-12-16, checked live in the debug app):
- Timestamps (Orca `NativeChatMessageTimestamp`): `Entry::User` / `Entry::Text` have
  `at: Option<u64>` (ms since epoch). Claude fold stamps each frame's entries with its
  `timestamp` / `written_at` (whole `assistant` frames and saved JSONL lines carry one,
  so a reattach replay gets real times) else now (`tern_chat::now_ms`); Codex rollout
  uses the line time, live Codex/opencode stamp now. `chat_view::message_time`
  (chrono, local): "10:04 AM" / "Yesterday 10:04 AM" / "Mar 2, 9:00 AM" / "Dec 31, 2025,
  11:59 PM"; tooltip "Wednesday, December 16, 2026 at 12:06:27 PM" (frame `time`,
  element `chat.time`). Shown after Copy on the user meta (hover) and in reply controls.
- Reply controls: Copy, ↑ "Scroll this message to top" (button `to_top`: the reply's
  row to the top), time.

Phase 4, part 7 (done 2026-12-16, checked live in the debug app):
- Rewind (Orca `NativeChatRewindAction`/dialog, "File changes on disk are kept" variant): a
  rotate-ccw-clock button after the time on the user meta ("Rewind to here"; disabled
  "Available when chat is idle" while a turn runs), only when `ChatCaps::rewind` (Claude),
  the message has an id and no images. Dialog `dialog.rewind` + `.footer` (Cancel /
  Rewind). `ChatView::rewind`: finds the cut in the saved JSONL
  (`ChatDriver::rewind_point` → `claude::launch::rewind_point`: the prompt's parentUuid,
  past a slash command's caveat row; `Some(None)` for the first message), ends the agent,
  truncates entries, puts the words back in the box, sets `ChatView::fork`. The next
  `start` (only on send: `warm` skips while a fork waits, so a quit before sending keeps
  the old conversation whole) uses a new session id and
  `--resume OLD --resume-session-at CUT --fork-session --session-id NEW` (hidden but
  working CLI flag; checked: APPLE kept, BANANA gone). No cut → a fresh conversation.
- `Entry::User` has `id` (Claude's uuid: from frames, or the one `user_line` made, which
  Claude saves under). `ChatDriver::command` now takes `&Start` (session, resume, model,
  mode, fork). Debug: `chat-rewind N` (Nth user message, opens the dialog);
  chat-state starts with `fork=`.
- Engine oddity (not root-caused): a hover-revealed row hidden by a base
  `"style": {"opacity": 0}` took no control-socket clicks on its buttons; the same look as
  a state (`"!copied": {"opacity": 0}`, as `chat.controls` does) clicks fine. User meta
  now uses the state form.

Phase 4, part 8 (done 2026-12-16, checked live in the debug app):
- Model picker is now Orca's popover (`NativeChatModelCombobox` + option rows), not a
  PopupMenu (`menu.chat_model` removed): template `chat.models` over the model button
  (`chat.models.anchor`, bottom/right from the element), 384 wide: search row (slot
  `model_search`, "Search models…", name/description substring), flat list (frame
  `models_scroll`, max 233, rows `model_row` 32px: name, muted description, check at the
  right), "No models match your search.", footer with the effort slider (slot
  `model_effort`) or "No effort levels". `ChatView::picker` (`Picker`: input, at, query);
  ↑/↓/Enter in the search, a pick keeps it open (Orca), Esc / press outside closes
  (`picker_shut` stops the button's own click reopening it). Opening warms the agent so
  the models load. Button label "Model · Effort" once an effort is picked.
- Effort slider (Orca `NativeChatEffortSlider`): template `chat.effort` + `chat.effort.stop`,
  elements `chat.effort.*`: label column (level, "Default" with no thumb while none
  picked), rail with equal segments between stops (half a thumb at each end), fill up to the
  thumb, dots, 22px thumb. Frame `effort_track`: press/drag/release snaps to the nearest
  stop (`effort_at` from bounds a canvas records), committed on release (`set_effort`).
  No keyboard on it, no continuous glide, no Ultracode/Fast chips (Claude reports none).
- Setting `agents.open_as_chat` (Settings ▸ Agents "Open as chat"): `Workspace::add_tab`
  opens an agent that has a chat driver as a chat. Builds; not clicked live (the debug app
  shares the real settings file).
- Cleaner chrome (user ask): panel headers (`panel_header`, group `pheader`) show their
  buttons on hover only; Agents header keeps New Session (and the filter count), ⚙/× on
  hover (own template, group `aheader`); tab × on hover only (group `ptab`); the tab bar's
  Split Right button removed (it is in the Pane Layout menu).

## Left (Orca specs in the session's agent reports; re-derive from refs)
- 12h clock always (Orca follows locale).
- Rewind of files (Orca's git checkpoint "restore files" checkbox) not ported.
- Claude Code's newer task tools (TaskCreate/TaskUpdate) aren't read; add when a CLI
  version exposes them.
- Popup menus can't be opened through the control socket's `click`; check them by hand.

## Decisions taken
- Port Orca's look and behavior through the template engine (CLAUDE.md rule); colors as
  theme tokens with alpha (`$foreground/7` ≈ Orca's fg 7% mix), not Orca's hex values.
- Lane: max_width 746, padding_x 36 (Orca column 736 + 5px, inset 36). Text sizes stay
  Tern's `$text_sm`/`$text_xs` (Orca uses 13/12px).
- Folding a finished turn keeps the replies after its last work, notices and forms
  (`ChatView::kept`); bar is foldable only when that hides something.
- Every tool group is a run line, even one call (Orca does the same for a tool row).
- Full access shows in the permission menu only when Claude started in it.
- Removed templates/elements: chat.tool, chat.group, chat.thinking, chat.worked,
  chat.working, chat.work, chat.fold. Old `summary::label`/`group` stay (recent.rs uses them).
- Icons added to `file_icons.rs` ExtraIcons (plug, hand, x, reply, shield-*, …); `history`,
  `trash-2`, `wrap-text`, `file-plus-2` don't exist in the bundled Lucide (use
  file-plus-corner etc.).

## Files
- `crates/tern-app/src/chat_view.rs`: Row/Bar/Holder, row_gaps, build/kept/body_rows,
  render_row, mode_look, recall_step, debug_type; composer handlers in `render`.
- `crates/tern-chat/src/summary.rs`: Category, run_sentence, run_icon, line, patch_counts.
- `crates/tern-chat/src/claude/fold.rs`: task_* of a tool call skipped.
- `crates/tern-app/src/templates.json`, `style.rs` (chat.* elements), `file_icons.rs`,
  `workspace.rs`/`control.rs` (`chat-type`).

## Phase 3 spec (from Orca, condensed)
- Approval card replaces the composer (`NativeChatApprovalCard.tsx`). Quiet mode for
  ordinary tool permissions: rounded-lg border bg-card (dark lift fg 4.5% over card),
  px-10 pt-6 pb-8, header row ShieldQuestion 14px faint + title "font-medium"; detail
  mono line-clamp-3 with a "Details ⌄" toggle; buttons h-24 px-10 text-xs: first option
  primary (bg-primary), others `bg-fg/5`. Full mode (plan, URL): px-16 py-12, title
  semibold, plan as Markdown. Reply footer under a hairline: textarea "Or tell Claude
  what to do instead…" (plan: "…what to change…"); typing turns the buttons into one
  primary "Deny and send" ("Send and keep planning") + "Cancel Esc"; words go as the
  deny message. Esc collapses to a strip (title + ChevronUp).
- Question card: rounded-xl border primary/28, header band bg-primary/9 with
  MessageCircleQuestionMark + question (+ "i of n", ‹ ›, X); options as tiles
  rounded-10 px-12 py-10: badge 22px with digit 1–9 (selected: primary bg + check),
  label medium, description muted; "(Recommended)" suffix → green pill; typed answer
  field "Type your answer" with pencil; footer Back / Next|Submit|Skip (h-32 rounded-lg);
  single-select auto-advances after 200ms; digits pick, ←/→ step, Enter confirms.
- Receipts after answering: one quiet line "You allowed <tool chip>" / "You allowed
  <tool> for this session" / "You denied <tool>" with ShieldCheck/ShieldX 14px faint;
  questions → "Asked: …" row (MessageSquareMore) expandable to the answers.
