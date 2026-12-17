# Handoff: web chat drawn like the app's, and the tern --web fixes (2026-12-17)

Talk to the user in Vietnamese; code and comments in English. Never install
(`scripts/install-macos.sh`) unless the user says so ("cài đi"). Other sessions
edit the same tree: touch only what this task needs.

## The task now

The user wants the phone page's chat (`tern --web`, a Tern chat tab drawn as
a chat) to look 100% like the desktop chat, and to stay so. Approach picked by
the user, written in `docs/superpowers/specs/2026-12-17-web-chat-templates-design.md`:

1. **Move the timeline out of the app** (no behavior change): from
   `crates/tern-app/src/chat_view.rs` to a new `crates/tern-chat/src/timeline.rs`:
   - `enum Open` (~line 223), `struct TurnFile`, `fn edited` (~247-264),
     `enum Bar` (~280), `enum Holder` (~298), `enum Row` and its `impl`
     (`activity`, `member`) (~306-358).
   - Methods `build` (~3687), `turn_files`, `turn_range`, `live_thought`,
     `kept`, `drawn`, `body_rows` (~3768-3880), as free functions taking
     `&Transcript` and `&HashSet<Open>`.
   - `build` also pushes `Row::Activity` (uses `t.busy`, `t.waiting()`, `live_thought`).
     The queue rows (`Row::Queued`, `Row::QueueMore`, from `self.queue`) are
     the app's: keep those variants in the shared `Row`, and have the app
     append them after `timeline::build`.
   - `DIFF_FILES` and `render_diff` stay in the app.
   - The app then `use tern_chat::timeline::{...}`. Run tern-app's clippy and
     tests, and look at the app (`tern --shot`, see memory debug-app-screenshots).
2. **Draw the rows in the page with the app's templates.** The server
   (`crates/tern-web/src/chat.rs`, `ChatView`) sends rows, not raw entries,
   plus the compiled `chat.*` templates and the theme's element styles. The page
   (`crates/tern-web/assets/chat.js`) gets a template interpreter. Look at
   `crates/tern-app/src/template/` (mod.rs compiler, draw.rs, `unmarkup.rs`, which
   writes templates as HTML/CSS) and `templates.json` (`chat`, `chat.user`,
   `chat.run`, `chat.bar`, `chat.text`, `chat.line`, `chat.reasoning`,
   `chat.receipt`, `chat.approval`, `chat.question`, `chat.composer`, `chat.diffs`, ...).
   Which variables each template takes: see how chat_view.rs renders each `Row`.
3. Composer, approval and question cards come from their templates too.

## Progress (2026-12-17, second session)

- **Step 1 done** (uncommitted): `crates/tern-chat/src/timeline.rs` holds `Open`, `Row`,
  `Bar`, `Holder`, `TurnFile`, `edited`, `build`, `turn_files`, `turn_range`,
  `live_thought`, `kept`, `drawn`, `body_rows`, `row_gaps`, with 3 tests. The app's
  `ChatView::build` is `timeline::build` + its queue rows.
- **Step 2a done** (uncommitted): the values each row's template reads, from the
  transcript, are shared too: `timeline::Look { t, open, root, working_ms }.row(&row)`
  gives `(template name, Vars)` for every row but Elicit, Diff and the queue ones;
  `Var` = Bool/Num/Text/List. Also moved: `ask_look`, `AskLook`, `receipt_vars`,
  `task_vars`, `message_time`, `time_label`, `turn_time` (tern-chat now depends on
  chrono). The app adds its own values (copied, found, rewind, mono, term colors,
  output, diff, images) and slots over them: `template::Scope::vars(Vars)`.
  Checked: clippy, tern-app 417 + tern-chat 189 tests, and the dev app on a copied
  real session (bar fold, runs, lines, nested thoughts, an opened command).
- **Step 2b done**: `crates/tern-app/src/web_look.rs` builds the look, written by
  `settings.rs` (after `cx.set_global(templates)`) to `tern_mux::paths::web_look_path()`
  (`mux/web-look.json`; the dev build's is `mux-dev`): `templates` (the `chat*` ones and
  what they use, `style`/`states`/`position` resolved: sizes in px, colors `rgba()`,
  holes `{x}` kept), `elements` (each named element's resolved props), `colors` (theme,
  by field name), `buttons` (per variant: normal/hover/active/selected/disabled
  bg/fg/border, from `gpui_kit::component::button::variant_colors`, a helper added to
  the vendored gpui-component), `fonts` (ui, size = rem, mono, mono_size, radius),
  `dark`. ~75 KB. Theme templates are kept as written in `TernTheme::templates_json`.
- **Step 2c done**: `Look::row` also covers `Row::Diff`; `Look::toggle(row)` says what a
  row's `toggle` frame opens (the app uses it too); `Open::key()`/`Open::parse()`
  (`Run:12`). `tern-web/src/chat.rs` keeps the page's `open` set and sends, with the
  entries, `rows_from` + `rows` (from the first changed): `{key, t: template | null,
  vars (+gap, top), slots: {markdown: {markdown, streaming}, output: {text},
  diff: {patch}}, toggle}`; Diff files carry `patches`. Page message
  `{"t":"toggle","what":"Run:12"}` (any role). Routes `/chat/look` and
  `/icon/NAME.svg` (paired devices only; icons through `Hooks::icon` =
  `file_icons::bundled_icon`). Not done: Elicit rows (`t: null`), images, the
  "Working for" label doesn't tick (only sent on changes).
- **Step 2b revised**: the look's `templates` are the app's *compiled* nodes, serialized
  by `crates/tern-app/src/template/web.rs` (`Templates::web_json`): `use` inlined,
  `$element` bound, state `element` expanded, styles resolved (px, `rgba()`), holes
  `[[prop, var]]`, conditions `[[{is|text|cmp}]]`, text/icon parts `["lit", {"v": name}]`.
  Written at the end of `settings::apply` (after `TerminalLook`), with `terminal`
  colors. ~130 KB.
- **Step 2d done**: `crates/tern-web/assets/template.js` (`Tpl.render(name, {vars,
  slots}, {frame, button, slot})`) draws box/text/icon/each/slot/button/ring as
  `draw.rs` + `style::El::apply` do (rems = the app's UI font size; gpui-kit button
  sizes and per-state colors; icons as CSS masks of `/icon/NAME.svg`; hover states
  by group; text under `truncate` gets an ellipsis; `white-space: pre-wrap` like
  gpui). `chat.js` draws the rows with it (`drawRow`), the open requests in
  `#chat-prompt` above the message box (still v1 cards), Elicit rows with the v1
  card. Diff patches drawn without the git header, adds/dels tinted.
  Checked in a harness (scratch `/private/tmp/claude-501/wh`: the page's files linked,
  `chat/look` copied from the dev app's `mux-dev/web-look.json`, icons from
  gpui-kit-assets, `python3 -m http.server 8765`; rows dumped by a temporary ignored
  test in chat.rs, since removed): folded turn, opened run with commands, nested
  thoughts, Markdown, diff card with an opened file, a 390 px phone viewport
  (chrome-devtools MCP `emulate` works; plain headless Chrome can't go under ~600 px).
  NOT tried against a live `tern --web`, nor on the iPhone. Nothing installed.
- **Step 3 in progress** (user said "làm hết đi" = do all that is left, then install):
  - Done, Rust side: `crates/tern-chat/src/prompt.rs` (shared with the app, which now
    uses it): `approval_vars`, `Question` (step, picks, typed, folded: `pick`,
    `set_typed`, `go`, `advance`, `answers`, `vars` incl. `q_multi`, `option`),
    `form_pick`, `form_content`, `elicit_vars` (+ `FormItem`), `web_url`,
    `option_about`. App's `q_step/q_typed/q_folded/picks/question_answers/option_about/
    web_url` and form code replaced by these (clippy + 418 tests pass, NOT looked at
    in the dev app yet: check a question card, an approval, a form).
  - Done, server: `tern-web/src/chat.rs` keeps `q`, `prompt_for`, `forms`,
    `form_texts`; state message has `foot: {vars, slots}` (composer vars: empty,
    busy, can_stop, can_model, model, plan; plus `approval_vars` or `q.vars`,
    `request_id`, `ask_ix`; slots `diff {patch}`, `plan {markdown}`); Elicit rows
    now `t: chat.elicit | chat.receipt` with each field item's `field`, `pick`
    (JSON text), `value`, and the row's `entry`. Page messages
    `{"t":"question", pick|typed|go|fold|advance|confirm}` and
    `{"t":"form", entry, pick:[field, value], text:[field, words], submit: bool}`
    (bridge.rs). Approval answers keep `{"t":"answer", request_id, choice, text}`;
    cancel = deny + `{"t":"stop"}`; details = toggle `Prompt:<ask_ix>`.
  - **Next (page)**: in `template.js` add rendering one node of a template by its
    `frame` (`chat`'s `foot`); in `chat.js` draw `#chat-foot` from `m.foot` with
    page vars (`typed` / `stops` = busy && !typed && can_stop, `ask_words` from the
    reply box), slots `input` (the existing `#chat-text`, moved in; hide the old
    `#chat-compose` form), `reply`, `answer` (persistent textareas, keep focus across
    redraws), `plan`, `diff`, `agent_icon` (`/agent/<id>.svg`); buttons send/stop,
    ask_* , q_* (q_option frame: pick, then `advance` after 200 ms when `!q_multi`
    and newly on), q_strip unfolds; Elicit row: `option` button → form pick (field,
    JSON.parse(pick)), `submit`/`decline`, `open_url` (http(s) only), `input` slot →
    `<input>` sending `text` (debounced). Drop `#chat-prompt` and the v1 cards
    (askCard, questionCard, elicitCard) once done. Then: images in user rows, the
    "Working for" tick, diff file icons. Then harness check (recipe above), then
    `scripts/install-macos.sh` (the user asked for it).

## Done today (all in `crates/tern-web`, `crates/tern-mux`)

- PWA (sw.js, manifest, icons), Web Push (`push.rs`: VAPID and RFC 8291 with
  ring, subscriptions in `mux/web-push.json`, a "Notifications are on" push on
  subscribe), native chat v1 (`chat.rs` and `assets/chat.js`, hand-built: to be
  replaced by step 2), TLS on the same port (`conn.rs`, cert from
  `tailscale cert`), daemon MINOR 22 (ViewChat/UnviewChat, WatchNotices → Notice,
  answers forwarded to the other viewers). Released in v0.13.0.
- Root cause of "No Tailscale address": the Mac Tailscale app binary acts as the
  CLI only when `TERM` is set. Tern started from the Dock has none, so it opened a
  second GUI copy that hung. Fix in `tailscale.rs`: `TERM=dumb` when unset, plus T3's
  fallback (the address read off the interface that has `fd7a:115c:a1e0::`), and
  CapMap `https`. `keep_cert` asks Tailscale again every 30 s. Test flake in
  `service.rs` (flock copy held by a forked child) fixed.
  **These last fixes are uncommitted.** Installed ~11:57; whether the server came
  up on Tailscale with HTTPS was not checked: look at `~/Library/Caches/dev.tern/mux/web.json`.
  Expected: `https://vncphamt6l.tailef3aa.ts.net:7317/` as the first link.
- The user turned on Tailscale HTTPS certificates. Paired devices were emptied
  (only Revoke / Revoke All do that); the phones need pairing again.
- T3 (refs/t3code) does not use Web Push (native apps plus an APNs/FCM relay) and
  uses `tailscale serve` for HTTPS. We kept `tailscale cert` plus our own TLS.

## Not tested live

Push on a real iPhone (home-screen PWA over HTTPS), and the chat v1 against a
running chat. Only headless Chrome on mock data was tried. The browser
tools (claude-in-chrome, chrome-devtools) didn't connect. Headless Chrome
needs a width of at least ~600 px, or the screenshot is cut.

## Progress (2026-12-17, third session)

- **Step 3 page side done**: `template.js` `Tpl.renderFrame(name, frame, ...)`; `chat.js`
  draws `#chat-foot` from the `chat` template's `foot` frame (composer, approval, question,
  strip) with persistent textareas (input/reply/answer, focus kept across redraws), all
  ask_*/q_* buttons wired, Elicit rows via `chat.elicit` (option/submit/decline/open_url,
  text fields debounced). v1 cards, `#chat-prompt`, `#chat-compose` removed. Rows too wide
  for a phone wrap (`fit`). "Working for" ticks (server sends `working_ms` on that bar).
  A form field starts with its default (`ChatView::form_text`).
- Checked in the harness (fixtures from a temporary test, since removed) at 390 px:
  approval, edit, plan, question (pick → advance), form, composer. clippy clean, tests pass.
  Installed 2026-12-17 ~13:41.
- **Left**: images in user rows (need a route serving them), diff file icons (need the
  app's file_icon by name + color for the page), a live check on the iPhone, and the app's
  own question/approval/form cards after the prompt.rs move were never looked at live.
